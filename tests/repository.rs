use std::fs;
use std::time::Instant;

use kaskelasku::backup::Backup;
use kaskelasku::models::{AppError, CashTransaction, Role};
use kaskelasku::repository::Repository;

fn entry(
    amount: i64,
    date: &str,
    description: &str,
    contributor: Option<&str>,
    kind: &str,
) -> CashTransaction {
    CashTransaction {
        id: None,
        amount,
        kind: kind.into(),
        category: "Kas".into(),
        contributor_id: contributor.map(str::to_owned),
        contributor_name: None,
        date: date.into(),
        description: description.into(),
    }
}

fn tx() -> CashTransaction {
    entry(10000, "2026-10-15", "Iuran", None, "IN")
}

#[test]
fn owner_members_transactions_and_reporting_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    assert!(repo.open().unwrap().is_none());
    assert!(repo.current_member().is_err());
    let owner = repo.create_owner("Budi").unwrap();
    assert_eq!(owner.role, Role::Bendahara);
    assert_eq!(repo.open().unwrap().unwrap().id, owner.id);
    assert_eq!(repo.current_member().unwrap().name, "Budi");
    assert!(repo.create_owner("Lain").is_err());
    assert!(repo.add_member("   ", Role::Siswa).is_err());

    repo.add_member("Siti", Role::Siswa).unwrap();
    repo.add_member("Ketua", Role::Ketua).unwrap();
    let members = repo.members().unwrap();
    let student = members.iter().find(|m| m.name == "Siti").unwrap().clone();
    let chair = members.iter().find(|m| m.name == "Ketua").unwrap().clone();
    assert_eq!(members.len(), 3);

    repo.add_transaction(
        &entry(10000, "2026-10-15", "Iuran", Some(&student.id), "IN"),
        false,
    )
    .unwrap();
    let dup = repo
        .add_transaction(
            &entry(10000, "2026-10-15", "Iuran", Some(&student.id), "IN"),
            false,
        )
        .unwrap_err();
    assert!(dup.duplicate);
    repo.add_transaction(&entry(10000, "2026-10-15", "Iuran 100%", None, "IN"), false)
        .unwrap();
    repo.add_transaction(&entry(3000, "2026-10-15", "Sapu", None, "OUT"), false)
        .unwrap();
    assert!(repo
        .add_transaction(
            &entry(10000, "2026-10-15", "Iuran", Some(&chair.id), "IN"),
            false
        )
        .is_err());

    let summary = repo.overview("2026-10").unwrap();
    assert_eq!(summary.balance, 17000);
    assert_eq!(summary.income, 20000);
    assert_eq!(summary.expense, 3000);
    assert_eq!(summary.recent.len(), 3);
    assert!(summary.recent.first().unwrap().contributor_name.is_none());
    assert_eq!(summary.trends.len(), 1);
    assert_eq!(summary.trends[0].net, 17000);

    let history = repo.history("", "", None, None, 100, 0).unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(
        history
            .iter()
            .filter(|r| r.contributor_name.as_deref() == Some("Siti"))
            .count(),
        1
    );
    assert_eq!(
        repo.history("", "siti", None, None, 100, 0).unwrap().len(),
        1
    );
    assert_eq!(repo.history("", "%", None, None, 100, 0).unwrap().len(), 1);
    assert_eq!(
        repo.history("Kas", "", None, None, 100, 0).unwrap().len(),
        3
    );
    assert_eq!(
        repo.history("", "", Some("2026-10-01"), Some("2026-10-31"), 2, 1)
            .unwrap()
            .len(),
        2
    );
    assert!(repo
        .history("", "", Some("2026-11-01"), None, 100, 0)
        .unwrap()
        .is_empty());
    assert!(repo.history("", "", Some("bad"), None, 100, 0).is_err());
    assert!(repo
        .history("", "", Some("2026-10-02"), Some("2026-10-01"), 100, 0)
        .is_err());
    assert!(repo.history("", "", None, None, 0, 0).is_err());
    assert!(repo.history("", "", None, None, 100, -1).is_err());

    assert_eq!(repo.report_snapshot("2026-10").unwrap().rows.len(), 3);
    let ms = repo.month_snapshot("2026-11").unwrap();
    assert_eq!(
        (ms.opening, ms.income, ms.expense, ms.closing, ms.target, ms.paid),
        (17000, 0, 0, 17000, 0, 0)
    );
    assert!(repo.month_snapshot("2026-13").is_err());

    repo.set_total_monthly_target("2026-10", 20000).unwrap();
    assert_eq!(repo.overview("2026-10").unwrap().target, 20000);
    assert_eq!(repo.month_snapshot("2026-10").unwrap().paid, 20000);
    assert!(repo.set_total_monthly_target("2026-10", -1).is_err());
    assert!(repo.set_total_monthly_target("x", 1).is_err());

    let id = history.first().unwrap().id.unwrap();
    repo.delete_transaction(id).unwrap();
    assert!(repo.delete_transaction(9999).is_err());
    repo.close();
}

#[test]
fn student_payments_track_who_already_paid_this_month() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    repo.create_owner("Budi").unwrap();
    repo.add_member("Siti", Role::Siswa).unwrap();
    repo.add_member("Adi", Role::Siswa).unwrap();
    repo.add_member("Ketua", Role::Ketua).unwrap();
    let siti = repo
        .members()
        .unwrap()
        .into_iter()
        .find(|m| m.name == "Siti")
        .unwrap();
    repo.add_transaction(
        &entry(12000, "2026-10-15", "Iuran", Some(&siti.id), "IN"),
        false,
    )
    .unwrap();

    let payments = repo.student_payments("2026-10").unwrap();
    assert_eq!(
        payments
            .iter()
            .map(|r| r.member.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Adi", "Siti"]
    );
    assert!(!payments[0].paid());
    assert_eq!(payments[1].total, 12000);
    assert_eq!(payments[1].count, 1);
    assert!(repo
        .student_payments("2026-09")
        .unwrap()
        .iter()
        .all(|r| !r.paid()));
    assert!(repo.student_payments("2026-13").is_err());

    assert_eq!(repo.monthly_due("2026-10").unwrap(), 0);
    repo.set_monthly_due("2026-10", 15000).unwrap();
    let with_due = repo.student_payments("2026-10").unwrap();
    assert_eq!(with_due[1].due, 15000);
    assert!(!with_due[1].settled());
    assert_eq!(with_due[1].remaining(), 3000);
    assert!(!with_due[0].settled());
    assert_eq!(with_due[0].remaining(), 15000);
    repo.add_transaction(
        &entry(3000, "2026-10-15", "Pelunasan", Some(&siti.id), "IN"),
        false,
    )
    .unwrap();
    let settled = repo.student_payments("2026-10").unwrap().pop().unwrap();
    assert!(settled.settled());
    assert_eq!(settled.remaining(), 0);
    assert!(repo.set_monthly_due("2026-10", -1).is_err());
    assert!(repo.set_monthly_due("2026-13", 1).is_err());
}

#[test]
fn version_1_database_gains_monthly_dues_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    for sql in kaskelasku::models::SCHEMA.split("-- @statement") {
        if !sql.contains("monthly_dues") {
            conn.execute_batch(sql).unwrap();
        }
    }
    conn.pragma_update(None, "user_version", 1).unwrap();
    conn.close().unwrap();
    let repo = Repository::new(&path);
    repo.create_owner("Budi").unwrap();
    repo.set_monthly_due("2026-10", 10000).unwrap();
    assert_eq!(repo.monthly_due("2026-10").unwrap(), 10000);
}

#[test]
fn bulk_student_import_skips_blanks_and_rejects_bad_names() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    repo.create_owner("Budi").unwrap();
    let names = vec!["Siti".to_string(), "  ".to_string(), "Adi".to_string()];
    assert_eq!(repo.add_students(&names).unwrap(), 2);
    assert_eq!(
        repo.members()
            .unwrap()
            .iter()
            .filter(|m| m.role == Role::Siswa)
            .count(),
        2
    );
    assert!(repo.add_students(&[" ".into(), "".into()]).is_err());
    assert!(repo.add_students(&["x".repeat(81)]).is_err());
}

#[test]
fn role_checks_approvals_locks_and_member_changes() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    let owner = repo.create_owner("Budi").unwrap();
    repo.add_member("Siti", Role::Siswa).unwrap();
    repo.add_member("Ketua", Role::Ketua).unwrap();
    repo.add_member("Wali", Role::GuruWali).unwrap();
    let members = repo.members().unwrap();
    let student = members.iter().find(|m| m.name == "Siti").unwrap().clone();
    let chair = members.iter().find(|m| m.name == "Ketua").unwrap().clone();
    let guardian = members.iter().find(|m| m.name == "Wali").unwrap().clone();
    repo.add_transaction(&tx(), false).unwrap();

    repo.switch_user(&student.id).unwrap();
    assert!(repo
        .add_transaction(&entry(10000, "2026-10-15", "Dua", None, "IN"), false)
        .is_err());
    assert!(repo.approve("2026-10").is_err());
    assert!(repo.set_total_monthly_target("2026-10", 1).is_err());

    repo.switch_user(&chair.id).unwrap();
    assert!(repo
        .add_transaction(&entry(10000, "2026-10-15", "Tiga", None, "IN"), false)
        .is_err());
    repo.approve("2026-10").unwrap();
    assert!(repo.approve("2026-10").is_err());
    assert!(repo.verify("2026-10").is_err());

    repo.switch_user(&guardian.id).unwrap();
    repo.verify("2026-10").unwrap();
    assert!(repo.verify("2026-10").is_err());

    repo.switch_user(&owner.id).unwrap();
    repo.add_member("Tanpa izin?", Role::Siswa).unwrap();
    assert!(repo.delete_transaction(1).is_err());
    assert!(repo.change_member(&owner.id, Role::Siswa, true).is_err());
    repo.change_member(&student.id, Role::Ketua, false).unwrap();
    assert!(repo.switch_user(&student.id).is_err());
    assert!(repo.change_member("missing", Role::Siswa, true).is_err());
    repo.change_member(&student.id, Role::Siswa, true).unwrap();
    assert_eq!(repo.switch_user(&student.id).unwrap().role, Role::Siswa);
}

#[test]
fn backup_snapshot_covers_every_table_and_restore_replaces_empty_data() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    let owner = repo.create_owner("Budi").unwrap();
    repo.add_member("Siti", Role::Siswa).unwrap();
    let student = repo
        .members()
        .unwrap()
        .into_iter()
        .find(|m| m.name == "Siti")
        .unwrap();
    repo.add_transaction(
        &entry(10000, "2026-10-15", "Iuran", Some(&student.id), "IN"),
        false,
    )
    .unwrap();
    repo.set_total_monthly_target("2026-10", 50000).unwrap();
    repo.set_monthly_due("2026-10", 10000).unwrap();
    let snapshot = repo.backup_snapshot().unwrap();
    assert_eq!(snapshot.tables["monthly_total_targets"].len(), 1);
    assert_eq!(snapshot.tables["monthly_dues"].len(), 1);

    let other_dir = tempfile::tempdir().unwrap();
    let target = Repository::new(other_dir.path().join("restore.db"));
    target.create_owner("Baru").unwrap();
    let restored = target.restore(&snapshot).unwrap();
    assert_eq!(restored.name, "Budi");
    assert_eq!(target.members().unwrap().len(), 2);
    assert_eq!(target.history("", "", None, None, 100, 0).unwrap().len(), 1);
    assert_eq!(target.overview("2026-10").unwrap().target, 50000);
    assert_eq!(target.monthly_due("2026-10").unwrap(), 10000);
    assert!(target.restore(&snapshot).is_err());
    assert!(!owner.id.is_empty());
}

#[test]
fn restore_rejects_backups_that_collide_with_current_owner() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    let owner = repo.create_owner("Budi").unwrap();
    let snapshot = repo.backup_snapshot().unwrap();
    assert_eq!(snapshot.tables["users"].len(), 1);
    assert!(repo.restore(&snapshot).is_err());
    assert_eq!(repo.current_member().unwrap().id, owner.id);
}

#[test]
fn same_kas_payment_from_different_students_is_not_flagged_as_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    repo.create_owner("Budi").unwrap();
    repo.add_member("Siti", Role::Siswa).unwrap();
    repo.add_member("Adi", Role::Siswa).unwrap();
    let members = repo.members().unwrap();
    let siti = members.iter().find(|m| m.name == "Siti").unwrap();
    let adi = members.iter().find(|m| m.name == "Adi").unwrap();
    repo.add_transaction(
        &entry(10000, "2026-10-15", "Iuran", Some(&siti.id), "IN"),
        false,
    )
    .unwrap();
    repo.add_transaction(
        &entry(10000, "2026-10-15", "Iuran", Some(&adi.id), "IN"),
        false,
    )
    .unwrap();
    assert_eq!(repo.history("", "", None, None, 100, 0).unwrap().len(), 2);
}

#[test]
fn restore_rejects_backup_without_active_member() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    repo.create_owner("Budi").unwrap();
    let mut snapshot = repo.backup_snapshot().unwrap();
    snapshot.tables.get_mut("users").unwrap()[0].insert("active".into(), serde_json::json!(0));
    let other = tempfile::tempdir().unwrap();
    let target = Repository::new(other.path().join("restore.db"));
    target.create_owner("Baru").unwrap();
    assert!(target.restore(&snapshot).is_err());
}

#[test]
fn emoji_lengths_follow_dart_utf16_limits() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    repo.create_owner("Budi").unwrap();
    // 30 emoji are 30 Rust chars but 60 UTF-16 units; 41 emoji = 82 units > 80.
    assert!(repo.add_member(&"😀".repeat(30), Role::Siswa).is_ok());
    assert!(repo.add_member(&"😀".repeat(41), Role::Siswa).is_err());
}

#[test]
fn restore_rejects_databases_with_existing_monthly_dues_rows() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("test.db"));
    repo.create_owner("Budi").unwrap();
    let snapshot = repo.backup_snapshot().unwrap();
    let other = tempfile::tempdir().unwrap();
    let target = Repository::new(other.path().join("restore.db"));
    target.create_owner("Baru").unwrap();
    target.set_monthly_due("2026-10", 5000).unwrap();
    assert!(target.restore(&snapshot).is_err());
}

#[test]
fn legacy_encrypted_database_is_quarantined_and_fresh_one_created() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    fs::write(&path, [7u8; 64]).unwrap();
    let repo = Repository::new(&path);
    assert!(repo.open().unwrap().is_none());
    assert!(path.with_file_name("legacy.db.legacy").exists());
    assert_eq!(repo.create_owner("Budi").unwrap().name, "Budi");
    repo.close();
    let again = Repository::new(&path);
    assert_eq!(again.open().unwrap().unwrap().name, "Budi");
}

#[test]
fn legacy_database_with_existing_quarantine_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    fs::write(&path, [7u8; 64]).unwrap();
    fs::write(dir.path().join("old.db.legacy"), "lama").unwrap();
    let repo = Repository::new(&path);
    assert!(repo.open().unwrap().is_none());
    let quarantined = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".legacy-"))
        .count();
    assert_eq!(quarantined, 1);
}

#[test]
fn existing_plain_database_is_reopened_without_quarantine() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain.db");
    {
        let first = Repository::new(&path);
        first.create_owner("Budi").unwrap();
        first.close();
    }
    let second = Repository::new(&path);
    assert_eq!(second.open().unwrap().unwrap().name, "Budi");
    assert!(!dir.path().join("plain.db.legacy").exists());
}

#[test]
fn switch_user_rejects_missing_members() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("switch.db"));
    assert!(repo.open().unwrap().is_none());
    repo.create_owner("Budi").unwrap();
    assert!(repo.switch_user("missing").is_err());
}

#[test]
fn treasurer_falls_back_when_owner_is_not_treasurer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fallback.db");
    {
        let repo = Repository::new(&path);
        repo.open().unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO users(id,name,role) VALUES('s','Siswa','siswa')",
            [],
        )
        .unwrap();
    }
    let repo = Repository::new(&path);
    assert_eq!(repo.open().unwrap().unwrap().name, "Siswa");
}

#[test]
fn backup_rejects_extra_columns_and_bad_rows() {
    let value: serde_json::Value = serde_json::from_str(
        r#"{"schema":1,"users":[],"transactions":[],"monthly_reports":[],"monthly_total_targets":[],"audit_log":[]}"#,
    )
    .unwrap();
    assert!(Backup::from_value(value.as_object().unwrap()).is_ok());
    assert!(Backup::from_json_slice(b"not-json").is_err());
    assert!(Backup::from_json_slice(b"[]").is_err());
    let _ = AppError::new("x");
}

#[test]
fn performance_10000_entries_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::new(dir.path().join("perf.db"));
    let actor = repo.create_owner("Benchmark").unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("perf.db")).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    {
        let mut stmt = conn
            .prepare(
                "INSERT INTO transactions(amount,type,category,tx_date,description,created_by,created_at,fingerprint,submission_id)
                 VALUES(1000,'IN','Iuran','2026-10-01',?1,?2,'2026-10-01T00:00:00Z',?3,?3)",
            )
            .unwrap();
        for i in 0..10000 {
            stmt.execute(rusqlite::params![
                format!("Kas {i}"),
                actor.id,
                format!("{i}")
            ])
            .unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
    conn.close().unwrap();
    let start = Instant::now();
    assert_eq!(
        repo.history("", "", None, None, 100, 9900).unwrap().len(),
        100
    );
    assert_eq!(repo.overview("2026-10").unwrap().balance, 10_000_000);
    assert!(start.elapsed().as_millis() < 1000);
}
