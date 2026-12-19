use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use printpdf::*;
use serde_json::{Map, Value};

use crate::backup::{Backup, TABLES};
use crate::models::{AppError, Role};
use crate::repository::{new_id, ReportSnapshot, Repository};

const FONT: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");
pub const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ReportFiles {
    pub pdf: PathBuf,
    pub csv: PathBuf,
}

pub struct Exports {
    pub repository: Arc<Repository>,
    pub data_dir: PathBuf,
    pub temp_dir: PathBuf,
}

impl Exports {
    pub fn new(repository: Arc<Repository>, data_dir: impl Into<PathBuf>) -> Self {
        Exports {
            repository,
            data_dir: data_dir.into(),
            temp_dir: std::env::temp_dir(),
        }
    }

    pub fn with_temp_dir(
        repository: Arc<Repository>,
        data_dir: impl Into<PathBuf>,
        temp_dir: impl Into<PathBuf>,
    ) -> Self {
        Exports {
            repository,
            data_dir: data_dir.into(),
            temp_dir: temp_dir.into(),
        }
    }

    pub fn safe_cell(value: &str) -> String {
        let mut dangerous = false;
        for c in value.chars() {
            if "=+@-\t\r".contains(c) {
                dangerous = true;
                break;
            }
            if !c.is_whitespace() {
                break;
            }
        }
        if dangerous {
            format!("'{value}")
        } else {
            value.to_string()
        }
    }

    pub fn report(&self, period: &str) -> Result<ReportFiles, AppError> {
        let snapshot = self.repository.report_snapshot(period)?;
        let summary = self.repository.month_snapshot(period)?;
        let state = match &snapshot.status {
            Some(status) if status.verified_by.is_some() => "Diverifikasi Guru Wali",
            Some(status) if status.approved_by.is_some() => "Dikunci Ketua",
            _ => "Draf",
        };
        let data: Vec<Vec<String>> = snapshot
            .rows
            .iter()
            .map(|row| {
                [
                    row.date.clone(),
                    if row.is_income() { "Masuk" } else { "Keluar" }.to_string(),
                    row.category.clone(),
                    row.contributor_name.clone().unwrap_or_default(),
                    row.amount.to_string(),
                    row.description.clone(),
                ]
                .iter()
                .map(|cell| Self::safe_cell(cell))
                .collect()
            })
            .collect();

        let mut csv_rows: Vec<Vec<String>> = vec![
            vec!["KasKelasKu".into(), period.into(), state.into()],
            vec!["Saldo awal".into(), summary.opening.to_string()],
            vec!["Masuk".into(), summary.income.to_string()],
            vec!["Keluar".into(), summary.expense.to_string()],
            vec![
                "Saldo akhir".into(),
                (summary.opening + summary.income - summary.expense).to_string(),
            ],
            vec!["Target kas".into(), summary.target.to_string()],
            vec!["Terkumpul".into(), summary.paid.to_string()],
        ];
        csv_rows.extend(data.iter().cloned());
        let csv = encode_csv(&csv_rows);

        let pdf_bytes = build_pdf(period, state, &summary, &snapshot, &data)?;

        let directory = self.temp_dir.join(format!("kk-report-{}", new_id()));
        fs::create_dir_all(&directory).map_err(export_err)?;
        let pdf_file = directory.join(format!("KasKelasKu-{period}.pdf"));
        let csv_file = directory.join(format!("KasKelasKu-{period}.csv"));
        fs::write(&pdf_file, pdf_bytes).map_err(export_err)?;
        fs::write(&csv_file, csv).map_err(export_err)?;
        Ok(ReportFiles {
            pdf: pdf_file,
            csv: csv_file,
        })
    }

    pub fn backup(&self) -> Result<PathBuf, AppError> {
        let snapshot = self.repository.backup_snapshot()?;
        let mut out = Map::new();
        out.insert("schema".into(), Value::from(1));
        out.insert(
            "created_at".into(),
            Value::from(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        );
        for table in TABLES {
            let rows = snapshot.tables.get(table).cloned().unwrap_or_default();
            out.insert(
                table.into(),
                Value::Array(rows.into_iter().map(Value::Object).collect()),
            );
        }
        let json = serde_json::to_string_pretty(&Value::Object(out))
            .map_err(|e| AppError::new(e.to_string()))?;
        let stamp = Utc::now().timestamp_micros();
        self.atomic_write(&format!("KasKelasKu-{stamp}.json"), json.as_bytes())
    }

    pub fn restore(&self, bytes: &[u8]) -> Result<crate::models::Member, AppError> {
        if self.repository.current_member()?.role != Role::Bendahara {
            return Err(AppError::new("Hanya Bendahara boleh memulihkan cadangan."));
        }
        if bytes.len() as u64 > MAX_IMPORT_BYTES {
            return Err(AppError::new("Berkas melebihi 64 MB."));
        }
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|_| AppError::new("Operasi gagal. Data lama tetap tersimpan."))?;
        let Some(obj) = value.as_object() else {
            return Err(AppError::new("Cadangan tidak valid."));
        };
        let backup = Backup::from_value(obj)?;
        self.repository.restore(&backup)
    }

    pub fn restore_file(&self, path: &Path) -> Result<crate::models::Member, AppError> {
        let meta = fs::metadata(path)
            .map_err(|_| AppError::new("Operasi gagal. Data lama tetap tersimpan."))?;
        if meta.len() > MAX_IMPORT_BYTES {
            return Err(AppError::new("Berkas melebihi 64 MB."));
        }
        let bytes = fs::read(path)
            .map_err(|_| AppError::new("Operasi gagal. Data lama tetap tersimpan."))?;
        self.restore(&bytes)
    }

    pub fn export_dir(&self) -> PathBuf {
        self.data_dir.join("exports")
    }

    pub fn atomic_write(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, AppError> {
        let dir = self.export_dir();
        fs::create_dir_all(&dir).map_err(export_err)?;
        let file = dir.join(name);
        let temp = dir.join(format!("{name}.partial"));
        let result = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut handle = fs::File::create(&temp)?;
            handle.write_all(bytes)?;
            handle.sync_all()?;
            drop(handle);
            fs::rename(&temp, &file)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
            return Err(AppError::new(
                "Ekspor gagal. Periksa ruang penyimpanan. Data asli tetap utuh.",
            ));
        }
        Ok(file)
    }

    pub fn write_export(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, AppError> {
        self.atomic_write(name, bytes)
    }
}

fn export_err(err: std::io::Error) -> AppError {
    AppError::new(format!(
        "Ekspor gagal. Periksa ruang penyimpanan. Data asli tetap utuh. ({err})"
    ))
}

pub fn encode_csv(rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    for (r, row) in rows.iter().enumerate() {
        if r > 0 {
            out.push_str("\r\n");
        }
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let needs_quote = cell.contains([',', '"', '\r', '\n']);
            if needs_quote {
                out.push('"');
                out.push_str(&cell.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
    }
    out
}

fn build_pdf(
    period: &str,
    state: &str,
    summary: &crate::models::MonthSnapshot,
    snapshot: &ReportSnapshot,
    data: &[Vec<String>],
) -> Result<Vec<u8>, AppError> {
    let (doc, page, layer) = PdfDocument::new("KasKelasKu", Mm(210.0), Mm(297.0), "Laporan");
    let font = doc
        .add_external_font(Cursor::new(FONT))
        .map_err(|e| AppError::new(format!("PDF gagal dibuat: {e}")))?;

    let headers = [
        "Tanggal",
        "Jenis",
        "Kategori",
        "Penyetor",
        "Rupiah",
        "Keterangan",
    ];
    let widths = [20.0_f32, 14.0, 30.0, 32.0, 22.0, 52.0];
    let margin = 20.0_f32;
    let page_width = 210.0_f32;
    let page_height = 297.0_f32;
    let line_height = 5.2_f32;

    let mut pages = 1usize;
    let mut current_layer = doc.get_page(page).get_layer(layer);
    let mut y = page_height - 22.0;

    let text = |layer: &PdfLayerReference, value: &str, size: f32, x: f32, y: f32| {
        layer.use_text(value, size, Mm(x), Mm(y), &font);
    };

    text(
        &current_layer,
        &format!("KasKelasKu · {period}"),
        22.0,
        margin,
        y,
    );
    y -= 7.0;
    text(&current_layer, state, 11.0, margin, y);
    y -= 9.0;
    text(
        &current_layer,
        &format!(
            "Saldo awal: Rp {}    Masuk: Rp {}    Keluar: Rp {}",
            summary.opening, summary.income, summary.expense
        ),
        10.0,
        margin,
        y,
    );
    y -= 5.5;
    text(
        &current_layer,
        &format!(
            "Saldo akhir: Rp {}",
            summary.opening + summary.income - summary.expense
        ),
        10.0,
        margin,
        y,
    );
    y -= 5.5;
    text(
        &current_layer,
        &format!(
            "Target kas: Rp {} · Terkumpul: Rp {}",
            summary.target, summary.paid
        ),
        10.0,
        margin,
        y,
    );
    y -= 12.0;

    if data.is_empty() {
        text(
            &current_layer,
            "Tidak ada transaksi pada bulan ini.",
            10.0,
            margin,
            y,
        );
    } else {
        let draw_header = |layer: &PdfLayerReference, y: f32| {
            layer.set_fill_color(Color::Rgb(Rgb::new(0.85, 0.85, 0.85, None)));
            layer.add_rect(Rect::new(
                Mm(margin - 2.0),
                Mm(y - 2.5),
                Mm(page_width - margin + 2.0),
                Mm(y + 4.0),
            ));
            layer.set_fill_color(Color::Rgb(Rgb::new(0.0, 0.0, 0.0, None)));
            let mut x = margin;
            for (i, header) in headers.iter().enumerate() {
                text(layer, header, 9.0, x, y);
                x += widths[i];
            }
        };
        draw_header(&current_layer, y);
        y -= line_height + 2.0;
        for row in data {
            if y < 20.0 {
                let (new_page, new_layer) =
                    doc.add_page(Mm(page_width), Mm(page_height), "Laporan");
                pages += 1;
                if pages > 10_000 {
                    return Err(AppError::new("PDF terlalu banyak halaman."));
                }
                current_layer = doc.get_page(new_page).get_layer(new_layer);
                y = page_height - 22.0;
                draw_header(&current_layer, y);
                y -= line_height + 2.0;
            }
            let mut x = margin;
            for (i, cell) in row.iter().enumerate() {
                let max_chars = ((widths[i] - 1.5) / (9.0 * 0.3528 * 0.56)).floor() as usize;
                let rendered = truncate_chars(cell, max_chars.max(1));
                text(&current_layer, &rendered, 9.0, x, y);
                x += widths[i];
            }
            y -= line_height;
        }
    }

    let _ = snapshot;
    doc.save_to_bytes()
        .map_err(|e| AppError::new(format!("PDF gagal disimpan: {e}")))
}

fn truncate_chars(value: &str, max: usize) -> String {
    let count = value.chars().count();
    if count <= max {
        return value.to_string();
    }
    if max <= 3 {
        return value.chars().take(max).collect();
    }
    let mut out: String = value.chars().take(max - 3).collect();
    out.push_str("...");
    out
}
