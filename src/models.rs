use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_AMOUNT: i64 = 1_000_000_000_000;
pub const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;
pub const SCHEMA: &str = include_str!("../lib/data/schema.sql");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    #[serde(rename = "bendahara")]
    Bendahara,
    #[serde(rename = "ketua")]
    Ketua,
    #[serde(rename = "guruWali")]
    GuruWali,
    #[serde(rename = "siswa")]
    Siswa,
}

impl Role {
    pub fn parse(value: &str) -> Option<Role> {
        Some(match value {
            "bendahara" => Role::Bendahara,
            "ketua" => Role::Ketua,
            "guruWali" => Role::GuruWali,
            "siswa" => Role::Siswa,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Role::Bendahara => "bendahara",
            Role::Ketua => "ketua",
            Role::GuruWali => "guruWali",
            Role::Siswa => "siswa",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Role::Bendahara => "Bendahara",
            Role::Ketua => "Ketua",
            Role::GuruWali => "Guru Wali",
            Role::Siswa => "Siswa",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashTransaction {
    pub id: Option<i64>,
    pub amount: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub category: String,
    pub contributor_id: Option<String>,
    pub contributor_name: Option<String>,
    pub date: String,
    pub description: String,
}

impl CashTransaction {
    pub fn is_income(&self) -> bool {
        self.kind == "IN"
    }
    pub fn signed_amount(&self) -> i64 {
        if self.is_income() {
            self.amount
        } else {
            -self.amount
        }
    }
    pub fn validate(&self) -> Result<(), AppError> {
        let bad = self.amount <= 0
            || self.amount > MAX_AMOUNT
            || !(self.kind == "IN" || self.kind == "OUT")
            || self.category.trim().is_empty()
            || dart_len(&self.category) > 80
            || self.description.trim().is_empty()
            || dart_len(&self.description) > 1000
            || !valid_date(&self.date);
        if bad {
            return Err(AppError::new("Isian transaksi tidak valid."));
        }
        Ok(())
    }
    pub fn fingerprint(&self) -> String {
        let payload = serde_json::json!([
            self.amount,
            self.kind,
            self.category.trim().to_lowercase(),
            self.contributor_id.clone().unwrap_or_default(),
            self.date,
            self.description.trim().to_lowercase(),
        ]);
        let mut hasher = Sha256::new();
        hasher.update(payload.to_string().as_bytes());
        hex(&hasher.finalize())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudentPayment {
    pub member: Member,
    pub total: i64,
    pub count: i64,
    pub due: i64,
}

impl StudentPayment {
    pub fn paid(&self) -> bool {
        self.count > 0
    }
    pub fn settled(&self) -> bool {
        if self.due > 0 {
            self.total >= self.due
        } else {
            self.paid()
        }
    }
    pub fn remaining(&self) -> i64 {
        if self.due > self.total {
            self.due - self.total
        } else {
            0
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Overview {
    pub balance: i64,
    pub income: i64,
    pub expense: i64,
    pub target: i64,
    pub paid: i64,
    pub recent: Vec<CashTransaction>,
    pub trends: Vec<MonthNet>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthNet {
    pub period: String,
    pub net: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthSnapshot {
    pub opening: i64,
    pub income: i64,
    pub expense: i64,
    pub closing: i64,
    pub target: i64,
    pub paid: i64,
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Length in UTF-16 code units, matching Dart String.length for validation bounds.
pub(crate) fn dart_len(value: &str) -> usize {
    value.encode_utf16().count()
}

pub fn valid_date(value: &str) -> bool {
    let b = value.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    if !b
        .iter()
        .enumerate()
        .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") else {
        return false;
    };
    (2000..=9999).contains(&date.year())
}

pub fn month_of(date: NaiveDate) -> String {
    date.format("%Y-%m").to_string()
}

pub fn validate_month(period: &str) -> Result<(), AppError> {
    if !valid_date(&format!("{period}-01")) {
        return Err(AppError::new("Bulan tidak valid."));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppError {
    pub message: String,
    pub duplicate: bool,
}

impl AppError {
    pub fn new(message: impl Into<String>) -> Self {
        AppError {
            message: message.into(),
            duplicate: false,
        }
    }
    pub fn duplicate() -> Self {
        AppError {
            message: "Transaksi serupa sudah ada. Tetap simpan?".into(),
            duplicate: true,
        }
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for AppError {}

pub fn valid_month_range(from: &str, to: &str) -> bool {
    valid_date(from) && valid_date(to) && from <= to
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        amount: i64,
        date: &str,
        description: &str,
        contributor: Option<&str>,
    ) -> CashTransaction {
        CashTransaction {
            id: None,
            amount,
            kind: "IN".into(),
            category: "Kas".into(),
            contributor_id: contributor.map(str::to_owned),
            contributor_name: None,
            date: date.into(),
            description: description.into(),
        }
    }

    #[test]
    fn rupiah_whole_integer_amount_and_calendar_validation() {
        let e = entry(5000, "2026-10-15", "Iuran", None);
        e.validate().unwrap();
        assert_eq!(e.signed_amount(), 5000);
        assert!(entry(0, "2026-10-15", "Iuran", None).validate().is_err());
        assert!(entry(-1, "2026-10-15", "Iuran", None).validate().is_err());
        assert!(entry(1_000_000_000_001, "2026-10-15", "Iuran", None)
            .validate()
            .is_err());
        assert!(entry(5000, "2026-02-30", "Iuran", None).validate().is_err());
        assert!(entry(5000, "2026-10-15", " ", None).validate().is_err());
        assert!(valid_date("2024-02-29"));
        assert!(!valid_date("2025-02-29"));
        assert!(!valid_date("2026-1-01"));
        assert!(validate_month("2026-13").is_err());
        assert_eq!(
            month_of(NaiveDate::from_ymd_opt(2026, 10, 15).unwrap()),
            "2026-10"
        );
    }

    #[test]
    fn fingerprint_normalizes_case_and_whitespace() {
        assert_eq!(
            entry(5000, "2026-10-15", "Iuran", None).fingerprint(),
            entry(5000, "2026-10-15", " iuran ", None).fingerprint()
        );
        assert_ne!(
            entry(5000, "2026-10-15", "Iuran", None).fingerprint(),
            entry(10000, "2026-10-15", "Iuran", None).fingerprint()
        );
        assert_ne!(
            entry(5000, "2026-10-15", "Iuran", Some("a")).fingerprint(),
            entry(5000, "2026-10-15", "Iuran", Some("b")).fingerprint()
        );
        assert_eq!(
            entry(5000, "2026-10-15", "Iuran", Some("a")).fingerprint(),
            entry(5000, "2026-10-15", " iuran ", Some("a")).fingerprint()
        );
    }

    #[test]
    fn duplicate_error_text() {
        assert_eq!(AppError::new("Pesan").to_string(), "Pesan");
        assert_eq!(
            AppError::duplicate().to_string(),
            "Transaksi serupa sudah ada. Tetap simpan?"
        );
    }
}
