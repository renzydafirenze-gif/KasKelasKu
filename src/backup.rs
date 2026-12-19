use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, NaiveDateTime};
use serde_json::{Map, Value};

use crate::models::{dart_len, validate_month, AppError, CashTransaction, Role, MAX_AMOUNT};

pub const TABLES: [&str; 6] = [
    "users",
    "transactions",
    "monthly_reports",
    "monthly_total_targets",
    "monthly_dues",
    "audit_log",
];

pub fn columns(table: &str) -> &'static [&'static str] {
    match table {
        "users" => &["id", "name", "role", "active"],
        "transactions" => &[
            "id",
            "amount",
            "type",
            "category",
            "contributor_id",
            "tx_date",
            "description",
            "created_by",
            "created_at",
            "fingerprint",
            "submission_id",
        ],
        "monthly_reports" => &[
            "period",
            "approved_by",
            "approved_at",
            "verified_by",
            "verified_at",
        ],
        "monthly_total_targets" => &["period", "amount"],
        "monthly_dues" => &["period", "amount"],
        "audit_log" => &["id", "actor", "action", "target", "at"],
        _ => &[],
    }
}

/// Untrusted backup boundary, validated before touching a live database.
#[derive(Debug, Clone)]
pub struct Backup {
    pub tables: std::collections::HashMap<String, Vec<Map<String, Value>>>,
}

impl Backup {
    pub fn from_value(source: &Map<String, Value>) -> Result<Backup, AppError> {
        if source.get("schema").and_then(Value::as_i64) != Some(1) {
            return Err(AppError::new("Versi cadangan tidak didukung."));
        }
        let mut tables = std::collections::HashMap::new();
        for table in TABLES {
            let raw = source.get(table);
            let rows: Vec<Map<String, Value>> = match raw {
                None | Some(Value::Null) if table == "monthly_dues" => vec![],
                Some(Value::Array(items)) if items.len() <= 100_000 => {
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let Some(obj) = item.as_object() else {
                            return Err(AppError::new("Kolom cadangan tidak valid."));
                        };
                        let expected = columns(table);
                        if obj.len() != expected.len()
                            || !expected.iter().all(|c| obj.contains_key(*c))
                        {
                            return Err(AppError::new("Kolom cadangan tidak valid."));
                        }
                        out.push(obj.clone());
                    }
                    out
                }
                Some(Value::Array(_)) => {
                    return Err(AppError::new(
                        "Isi cadangan tidak valid atau terlalu besar.",
                    ));
                }
                _ => {
                    return Err(AppError::new(
                        "Isi cadangan tidak valid atau terlalu besar.",
                    ));
                }
            };
            tables.insert(table.to_string(), rows);
        }

        let mut ids = HashSet::new();
        for row in &tables["users"] {
            let id = row.get("id").and_then(Value::as_str);
            let name = row.get("name").and_then(Value::as_str);
            let role = row.get("role").and_then(Value::as_str);
            let active = row.get("active").and_then(Value::as_i64);
            let valid = match (id, name) {
                (Some(id), Some(name)) => {
                    !id.is_empty()
                        && dart_len(id) <= 100
                        && ids.insert(id.to_string())
                        && !name.trim().is_empty()
                        && dart_len(name) <= 80
                        && role.and_then(Role::parse).is_some()
                        && matches!(active, Some(0) | Some(1))
                }
                _ => false,
            };
            if !valid {
                return Err(AppError::new("Anggota cadangan tidak valid."));
            }
        }

        for row in &tables["transactions"] {
            check_transaction(row, &ids)?;
        }
        for row in &tables["monthly_reports"] {
            check_report(row, &ids)?;
        }
        for row in &tables["monthly_total_targets"] {
            check_amount(row, &ids, "Target cadangan tidak valid.")?;
        }
        for row in &tables["monthly_dues"] {
            check_amount(row, &ids, "Iuran cadangan tidak valid.")?;
        }
        for row in &tables["audit_log"] {
            check_audit(row, &ids)?;
        }
        Ok(Backup { tables })
    }

    pub fn from_json_slice(bytes: &[u8]) -> Result<Backup, AppError> {
        let value: Value =
            serde_json::from_slice(bytes).map_err(|_| AppError::new("Cadangan tidak valid."))?;
        let Some(obj) = value.as_object() else {
            return Err(AppError::new("Cadangan tidak valid."));
        };
        Backup::from_value(obj)
    }

    pub fn to_json(&self) -> serde_json::Result<Value> {
        let mut out = Map::new();
        out.insert("schema".into(), Value::from(1));
        for table in TABLES {
            let rows = self.tables.get(table).cloned().unwrap_or_default();
            out.insert(
                table.into(),
                Value::Array(rows.into_iter().map(Value::Object).collect()),
            );
        }
        Ok(Value::Object(out))
    }
}

fn is_datetime(value: &Value) -> bool {
    let Some(raw) = value.as_str() else {
        return false;
    };
    if DateTime::parse_from_rfc3339(raw).is_ok()
        || NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok()
        || [
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%d %H:%M:%S%.f",
            "%Y-%m-%dT%H:%M",
            "%Y-%m-%d %H:%M",
        ]
        .iter()
        .any(|format| NaiveDateTime::parse_from_str(raw, format).is_ok())
    {
        return true;
    }
    if raw.as_bytes().get(10) == Some(&b' ') {
        let normalized = format!("{}T{}", &raw[..10], &raw[11..]);
        if DateTime::parse_from_rfc3339(&normalized).is_ok()
            || ["%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%dT%H:%M:%S%.f%:z"]
                .iter()
                .any(|format| DateTime::parse_from_str(&normalized, format).is_ok())
        {
            return true;
        }
    }
    ["%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%dT%H:%M:%S%.f%:z"]
        .iter()
        .any(|format| DateTime::parse_from_str(raw, format).is_ok())
}

fn check_transaction(row: &Map<String, Value>, ids: &HashSet<String>) -> Result<(), AppError> {
    let bad = || AppError::new("Transaksi cadangan tidak valid.");
    let id = row
        .get("id")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .ok_or_else(bad)?;
    let amount = row.get("amount").and_then(Value::as_i64).ok_or_else(bad)?;
    let kind = row.get("type").and_then(Value::as_str).ok_or_else(bad)?;
    let category = row
        .get("category")
        .and_then(Value::as_str)
        .ok_or_else(bad)?;
    let date = row.get("tx_date").and_then(Value::as_str).ok_or_else(bad)?;
    let description = row
        .get("description")
        .and_then(Value::as_str)
        .ok_or_else(bad)?;
    let contributor = match row.get("contributor_id") {
        Some(Value::Null) => None,
        Some(Value::String(s)) if ids.contains(s) => Some(s.clone()),
        _ => return Err(bad()),
    };
    let _ = id;
    let entry = CashTransaction {
        id: None,
        amount,
        kind: kind.to_string(),
        category: category.to_string(),
        contributor_id: contributor,
        contributor_name: None,
        date: date.to_string(),
        description: description.to_string(),
    };
    entry.validate().map_err(|_| bad())?;
    let created_by = row
        .get("created_by")
        .and_then(Value::as_str)
        .ok_or_else(bad)?;
    if !ids.contains(created_by) {
        return Err(bad());
    }
    let submission = row
        .get("submission_id")
        .and_then(Value::as_str)
        .ok_or_else(bad)?;
    if submission.is_empty() || dart_len(submission) > 100 {
        return Err(bad());
    }
    if !row.get("fingerprint").is_some_and(Value::is_string) {
        return Err(bad());
    }
    if !row.get("created_at").is_some_and(is_datetime) {
        return Err(bad());
    }
    Ok(())
}

fn check_report(row: &Map<String, Value>, ids: &HashSet<String>) -> Result<(), AppError> {
    let Some(period) = row.get("period").and_then(Value::as_str) else {
        return Err(AppError::new("Periode cadangan tidak valid."));
    };
    validate_month(period).map_err(|_| AppError::new("Periode cadangan tidak valid."))?;
    if row.get("verified_by").is_some_and(|v| !v.is_null())
        && row.get("approved_by").is_some_and(Value::is_null)
    {
        return Err(AppError::new("Verifikasi tanpa persetujuan tidak valid."));
    }
    for prefix in ["approved", "verified"] {
        let id = row.get(&format!("{prefix}_by"));
        let at = row.get(&format!("{prefix}_at"));
        let id_null = id.is_none_or(Value::is_null);
        let at_null = at.is_none_or(Value::is_null);
        if id_null != at_null {
            return Err(AppError::new("Persetujuan cadangan tidak valid."));
        }
        if let Some(id) = id.filter(|v| !v.is_null()) {
            if !id.as_str().is_some_and(|s| ids.contains(s)) {
                return Err(AppError::new("Persetujuan cadangan tidak valid."));
            }
        }
        if let Some(at) = at.filter(|v| !v.is_null()) {
            if !is_datetime(at) {
                return Err(AppError::new("Persetujuan cadangan tidak valid."));
            }
        }
    }
    Ok(())
}

fn check_amount(
    row: &Map<String, Value>,
    _ids: &HashSet<String>,
    msg: &str,
) -> Result<(), AppError> {
    let period = row.get("period").and_then(Value::as_str);
    let amount = row.get("amount").and_then(Value::as_i64);
    let Some((period, amount)) = period.zip(amount) else {
        return Err(AppError::new(msg));
    };
    validate_month(period).map_err(|_| AppError::new(msg))?;
    if !(0..=MAX_AMOUNT).contains(&amount) {
        return Err(AppError::new(msg));
    }
    Ok(())
}

fn check_audit(row: &Map<String, Value>, ids: &HashSet<String>) -> Result<(), AppError> {
    let bad = || AppError::new("Audit cadangan tidak valid.");
    row.get("id").and_then(Value::as_i64).ok_or_else(bad)?;
    let actor = row.get("actor").and_then(Value::as_str).ok_or_else(bad)?;
    if !ids.contains(actor) {
        return Err(bad());
    }
    if !row.get("action").is_some_and(Value::is_string)
        || !row.get("target").is_some_and(Value::is_string)
        || !row.get("at").is_some_and(is_datetime)
    {
        return Err(bad());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn empty() -> Map<String, Value> {
        json!({
            "schema": 1,
            "users": [],
            "transactions": [],
            "monthly_reports": [],
            "monthly_total_targets": [],
            "audit_log": []
        })
        .as_object()
        .unwrap()
        .clone()
    }
    fn user(id: &str) -> Value {
        json!({"id": id, "name": "Siswa", "role": "siswa", "active": 1})
    }
    fn tx(actor: &str) -> Value {
        json!({
            "id": 1,
            "amount": 5000,
            "type": "IN",
            "category": "Kas",
            "contributor_id": null,
            "tx_date": "2026-10-15",
            "description": "Iuran",
            "created_by": actor,
            "created_at": "2026-10-15T00:00:00Z",
            "fingerprint": "hash",
            "submission_id": "sub"
        })
    }
    fn with(extra: Value) -> Map<String, Value> {
        let mut base = empty();
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                base.insert(k.clone(), v.clone());
            }
        }
        base
    }
    fn bad(source: Map<String, Value>) -> bool {
        Backup::from_value(&source).is_err()
    }

    #[test]
    fn backup_validates_table_shapes_and_required_columns() {
        assert!(Backup::from_value(&empty()).unwrap().tables["users"].is_empty());
        assert!(bad(json!({}).as_object().unwrap().clone()));
        assert!(bad(with(json!({"schema": 2}))));
        assert!(bad(with(json!({"users": "bad"}))));
        assert!(bad(with(json!({"users": [1]}))));
        let mut missing = tx("one");
        missing.as_object_mut().unwrap().remove("amount");
        assert!(bad(with(json!({"transactions": [missing]}))));
        assert!(bad(with(
            json!({"monthly_total_targets": [{"period": "2026-10"}]})
        )));
        let mut extra = user("one");
        extra
            .as_object_mut()
            .unwrap()
            .insert("extra".into(), json!(1));
        assert!(bad(with(json!({"users": [extra]}))));
    }

    #[test]
    fn monthly_dues_are_optional_but_validated_when_present() {
        assert!(Backup::from_value(&empty()).unwrap().tables["monthly_dues"].is_empty());
        let valid = Backup::from_value(&with(
            json!({"monthly_dues": [{"period": "2026-10", "amount": 5000}]}),
        ))
        .unwrap();
        assert_eq!(valid.tables["monthly_dues"].len(), 1);
        for broken in [
            json!([{"period": "2026-10"}]),
            json!([{"period": 202610, "amount": 5000}]),
            json!([{"period": "2026-10", "amount": "5000"}]),
            json!([{"period": "2026-10", "amount": -1}]),
            json!([{"period": "2026-10", "amount": 1000000000001i64}]),
            json!([{"period": "2026-13", "amount": 5000}]),
        ] {
            assert!(bad(with(json!({"monthly_dues": broken}))));
        }
    }

    #[test]
    fn backup_rejects_duplicate_identities_unknown_roles_and_invalid_periods() {
        let mut unknown_role = user("one");
        unknown_role["role"] = json!("tidakAda");
        let mut blank = user("one");
        blank["name"] = json!("  ");
        let mut active = user("one");
        active["active"] = json!(3);
        let mut empty_id = user("one");
        empty_id["id"] = json!("");
        for broken in [
            json!([user("one"), user("one")]),
            json!([unknown_role]),
            json!([blank]),
            json!([active]),
            json!([empty_id]),
        ] {
            assert!(bad(with(json!({"users": broken}))));
        }
        assert!(bad(with(
            json!({"users": [user("one")], "monthly_reports": [{"period": "2026-13"}]})
        )));
        assert!(bad(with(
            json!({"users": [user("one")], "monthly_reports": [{
            "period": "2026-10", "approved_by": null, "approved_at": null,
            "verified_by": "one", "verified_at": "now"}]})
        )));
        assert!(bad(with(
            json!({"users": [user("one")], "monthly_reports": [{
            "period": "2026-10", "approved_by": "one", "approved_at": null,
            "verified_by": null, "verified_at": null}]})
        )));
        assert!(bad(with(
            json!({"users": [user("one")], "monthly_total_targets": [{"period": "2026-10", "amount": -1}]})
        )));
        let base = json!({
            "schema": 1,
            "users": [user("one")],
            "transactions": [],
            "monthly_reports": [{
                "period": "2026-10", "approved_by": "one", "approved_at": "2026-10-01",
                "verified_by": null, "verified_at": "2026-10-01"}],
            "monthly_total_targets": [],
            "audit_log": []
        });
        assert!(Backup::from_value(base.as_object().unwrap()).is_err());
    }

    #[test]
    fn backup_rejects_invalid_transactions_approvals_and_audit_rows() {
        let mut bad_contributor = tx("one");
        bad_contributor["contributor_id"] = json!("missing");
        let mut zero = tx("one");
        zero["amount"] = json!(0);
        let mut bad_id = tx("one");
        bad_id["id"] = json!("x");
        let mut empty_submission = tx("one");
        empty_submission["submission_id"] = json!("");
        let mut bad_created = tx("one");
        bad_created["created_at"] = json!("bad");
        for broken in [
            with(json!({"users": [user("one")], "transactions": [tx("missing")]})),
            with(json!({"users": [user("one")], "transactions": [bad_contributor]})),
            with(json!({"users": [user("one")], "transactions": [zero]})),
            with(json!({"users": [user("one")], "transactions": [bad_id]})),
            with(json!({"users": [user("one")], "transactions": [empty_submission]})),
            with(json!({"users": [user("one")], "transactions": [bad_created]})),
            with(json!({"users": [user("one")], "audit_log": [
                {"id": 1, "actor": "missing", "action": "x", "target": "y", "at": "bad"}]})),
        ] {
            assert!(bad(broken));
        }
        let ok = Backup::from_value(&with(
            json!({"users": [user("one")], "transactions": [tx("one")]}),
        ))
        .unwrap();
        assert_eq!(ok.tables["transactions"].len(), 1);
    }
}
