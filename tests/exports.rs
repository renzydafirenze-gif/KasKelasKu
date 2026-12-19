use std::fs;
use std::sync::Arc;

use kaskelasku::exports::Exports;
use kaskelasku::models::{CashTransaction, Role};
use kaskelasku::repository::Repository;

fn entry(
    amount: i64,
    kind: &str,
    category: &str,
    contributor: Option<&str>,
    date: &str,
    description: &str,
) -> CashTransaction {
    CashTransaction {
        id: None,
        amount,
        kind: kind.into(),
        category: category.into(),
        contributor_id: contributor.map(str::to_owned),
        contributor_name: None,
        date: date.into(),
        description: description.into(),
    }
}

fn setup() -> (tempfile::TempDir, Arc<Repository>, Exports, String) {
    let dir = tempfile::tempdir().unwrap();
    let repo = Arc::new(Repository::new(dir.path().join("test.db")));
    let exports = Exports::with_temp_dir(repo.clone(), dir.path(), dir.path().join("tmp"));
    repo.create_owner("Budi").unwrap();
    repo.add_member("Siti", Role::Siswa).unwrap();
    let student = repo
        .members()
        .unwrap()
        .into_iter()
        .find(|m| m.name == "Siti")
        .unwrap();
    repo.add_transaction(&entry(5000, "IN", "Kas", None, "2026-09-20", "Awal"), false)
        .unwrap();
    repo.add_transaction(
        &entry(
            10000,
            "IN",
            "Iuran",
            Some(&student.id),
            "2026-10-15",
            "Iuran José",
        ),
        false,
    )
    .unwrap();
    repo.add_transaction(
        &entry(1000, "OUT", "Alat", None, "2026-10-16", "=formula"),
        false,
    )
    .unwrap();
    repo.set_total_monthly_target("2026-10", 20000).unwrap();
    (dir, repo, exports, student.id)
}

#[test]
fn report_writes_plain_pdf_and_csv_with_contributor_and_target() {
    let (_dir, _repo, exports, _) = setup();
    let report = exports.report("2026-10").unwrap();
    assert!(report
        .pdf
        .to_string_lossy()
        .ends_with("KasKelasKu-2026-10.pdf"));
    assert!(report
        .csv
        .to_string_lossy()
        .ends_with("KasKelasKu-2026-10.csv"));
    let pdf = fs::read(&report.pdf).unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
    let csv = fs::read_to_string(&report.csv).unwrap();
    assert!(csv.contains("Siti"));
    assert!(csv.contains("Iuran José"));
    assert!(csv.contains("'=formula"));
    assert!(csv.contains("Saldo akhir,14000"));
    assert!(csv.contains("Target kas,20000"));
    assert!(csv.contains("Terkumpul,10000"));
    assert!(csv.contains("Draf"));
    assert!(csv.contains("2026-10-16,Keluar,Alat,,1000,'=formula"));
    assert!(!csv.ends_with("\r\n"));
    let empty = exports.report("2026-11").unwrap();
    assert!(fs::read_to_string(&empty.csv)
        .unwrap()
        .contains("Saldo awal,14000"));
}

#[test]
fn backup_is_plain_json_and_restore_loads_into_empty_database() {
    let (dir, _repo, exports, _) = setup();
    let file = exports.backup().unwrap();
    assert!(file.to_string_lossy().ends_with(".json"));
    let raw = fs::read_to_string(&file).unwrap();
    let decoded: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(decoded["schema"], 1);
    assert_eq!(decoded["transactions"].as_array().unwrap().len(), 3);
    assert_eq!(
        decoded["monthly_total_targets"].as_array().unwrap().len(),
        1
    );
    assert!(!raw.contains("ciphertext"));

    let other_dir = tempfile::tempdir().unwrap();
    let other = Arc::new(Repository::new(other_dir.path().join("restore.db")));
    other.create_owner("Baru").unwrap();
    let restored = Exports::with_temp_dir(other.clone(), other_dir.path(), dir.path().join("tmp"))
        .restore_file(&file)
        .unwrap();
    assert_eq!(restored.name, "Budi");
    assert_eq!(other.history("", "", None, None, 100, 0).unwrap().len(), 3);
}

#[test]
fn restore_rejects_wrong_role_malformed_and_oversized_files() {
    let (dir, repo, exports, student) = setup();
    let file = exports.backup().unwrap();
    repo.switch_user(&student).unwrap();
    assert!(exports.restore_file(&file).is_err());
    let owner = repo
        .members()
        .unwrap()
        .into_iter()
        .find(|m| m.role == Role::Bendahara)
        .unwrap();
    repo.switch_user(&owner.id).unwrap();

    assert!(exports.restore(b"not-json").is_err());
    assert!(exports.restore(b"[]").is_err());
    assert!(exports.restore(br#"{"schema":2}"#).is_err());
    let huge = dir.path().join("huge.json");
    let handle = fs::File::create(&huge).unwrap();
    handle.set_len(64 * 1024 * 1024 + 1).unwrap();
    assert!(exports.restore_file(&huge).is_err());
}

#[test]
fn backup_requires_a_treasurer_session() {
    let (_dir, repo, exports, student) = setup();
    repo.switch_user(&student).unwrap();
    assert!(exports.backup().is_err());
}

#[test]
fn csv_safe_cell_prevents_formula_injection() {
    for value in ["=SUM(A1)", "+1", "-1", "@SUM(A1)", "  =1", "\t=1", "\r=1"] {
        assert!(Exports::safe_cell(value).starts_with('\''));
    }
    assert_eq!(Exports::safe_cell("Iuran"), "Iuran");
}
