use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{NaiveDate, Utc};
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::backup::{columns, Backup, TABLES};
use crate::models::{
    dart_len, month_of, valid_date, valid_month_range, validate_month, AppError, CashTransaction,
    Member, MonthNet, MonthSnapshot, Overview, Role, StudentPayment, MAX_AMOUNT, SCHEMA,
};

pub type ChangeListener = Arc<dyn Fn() + Send + Sync>;

pub struct Repository {
    path: PathBuf,
    db: Mutex<Option<Connection>>,
    actor: Mutex<Option<Member>>,
    changes: Mutex<Vec<ChangeListener>>,
}

pub fn new_id() -> String {
    let mut bytes = [0u8; 18];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn sqlite_err(err: rusqlite::Error) -> AppError {
    let text = err.to_string();
    if text.contains("ERR_PERIOD_LOCKED") {
        return AppError::new("Bulan sudah dikunci Ketua.");
    }
    if text.contains("ERR_REPORT_VERIFIED") {
        return AppError::new("Laporan sudah diverifikasi.");
    }
    if text.contains("ERR_RBAC_DENIED") {
        return AppError::new("Peran tidak memiliki izin.");
    }
    if text.contains("SQLITE_FULL") || text.contains("database or disk is full") {
        return AppError::new("Penyimpanan penuh. Transaksi dibatalkan, data lama tetap utuh.");
    }
    AppError::new(format!(
        "Operasi gagal. Data lama tetap tersimpan. ({text})"
    ))
}

impl Repository {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Repository {
            path: path.into(),
            db: Mutex::new(None),
            actor: Mutex::new(None),
            changes: Mutex::new(Vec::new()),
        }
    }

    pub fn subscribe(&self, listener: ChangeListener) {
        self.changes.lock().unwrap().push(listener);
    }

    fn notify(&self) {
        let listeners = self.changes.lock().unwrap().clone();
        for listener in listeners {
            listener();
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn connect(&self) -> Result<Connection, AppError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| AppError::new(format!("Database gagal dibuat: {e}")))?;
        }
        quarantine_legacy(&self.path)?;
        let conn = Connection::open(&self.path).map_err(sqlite_err)?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))
            .map_err(sqlite_err)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(sqlite_err)?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(sqlite_err)?;
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(sqlite_err)?;
        if version == 0 {
            let has_tables: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='users'",
                    [],
                    |row| row.get(0),
                )
                .map_err(sqlite_err)?;
            if has_tables == 0 {
                create_schema(&conn)?;
                conn.pragma_update(None, "user_version", 2)
                    .map_err(sqlite_err)?;
            } else {
                migrate(&conn, version)?;
            }
        } else if version < 2 {
            migrate(&conn, version)?;
        }
        Ok(conn)
    }

    fn with_db<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let mut guard = self.db.lock().unwrap();
        if guard.is_none() {
            *guard = Some(self.connect()?);
        }
        let conn = guard.as_ref().unwrap();
        f(conn)
    }

    fn authorize(
        conn: &Connection,
        actor: Option<Member>,
        roles: Option<&[Role]>,
    ) -> Result<Member, AppError> {
        let Some(actor) = actor else {
            return Err(AppError::new("Pilih pengguna terlebih dahulu."));
        };
        let member = conn
            .query_row(
                "SELECT id,name,role,active FROM users WHERE id=? AND active=1",
                params![actor.id],
                member_from_row,
            )
            .optional()
            .map_err(sqlite_err)?
            .ok_or_else(|| AppError::new("Pengguna tidak aktif. Pilih pengguna lain."))?;
        if let Some(roles) = roles {
            if !roles.contains(&member.role) {
                return Err(AppError::new("Peran tidak memiliki izin."));
            }
        }
        Ok(member)
    }

    pub fn current_actor(&self) -> Option<Member> {
        self.actor.lock().unwrap().clone()
    }

    pub fn open(&self) -> Result<Option<Member>, AppError> {
        self.with_db(|conn| {
            let mut stmt = conn
                .prepare("SELECT id,name,role,active FROM users WHERE active=1 ORDER BY name")
                .map_err(sqlite_err)?;
            let rows: Vec<Member> = stmt
                .query_map([], member_from_row)
                .map_err(sqlite_err)?
                .collect::<Result<_, _>>()
                .map_err(sqlite_err)?;
            if rows.is_empty() {
                return Ok(None);
            }
            let owner = rows
                .iter()
                .find(|m| m.role == Role::Bendahara)
                .or_else(|| rows.first())
                .cloned()
                .unwrap();
            *self.actor.lock().unwrap() = Some(owner.clone());
            Ok(Some(owner))
        })
    }

    pub fn create_owner(&self, name: &str) -> Result<Member, AppError> {
        validate_name(name)?;
        let member = self.with_db_tx_raw(|txn| {
            let count: i64 = txn
                .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
                .map_err(sqlite_err)?;
            if count > 0 {
                return Err(AppError::new("Data sudah ada. Buka aplikasi kembali."));
            }
            let id = new_id();
            txn.execute(
                "INSERT INTO users(id,name,role) VALUES(?,?,?)",
                params![id, name.trim(), Role::Bendahara.name()],
            )
            .map_err(sqlite_err)?;
            Ok(Member {
                id,
                name: name.trim().to_string(),
                role: Role::Bendahara,
                active: true,
            })
        })?;
        *self.actor.lock().unwrap() = Some(member.clone());
        self.notify();
        Ok(member)
    }

    pub fn switch_user(&self, id: &str) -> Result<Member, AppError> {
        let member = self.with_db(|conn| {
            conn.query_row(
                "SELECT id,name,role,active FROM users WHERE id=? AND active=1",
                params![id],
                member_from_row,
            )
            .optional()
            .map_err(sqlite_err)?
            .ok_or_else(|| AppError::new("Anggota tidak aktif."))
        })?;
        *self.actor.lock().unwrap() = Some(member.clone());
        self.notify();
        Ok(member)
    }

    pub fn current_member(&self) -> Result<Member, AppError> {
        let actor = self.current_actor();
        self.with_db(|conn| Self::authorize(conn, actor, None))
    }

    pub fn close(&self) {
        *self.actor.lock().unwrap() = None;
        *self.db.lock().unwrap() = None;
    }

    fn with_db_tx<T>(
        &self,
        roles: Option<&[Role]>,
        action: impl FnOnce(&Transaction) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let actor = self.current_actor();
        let mut guard = self.db.lock().unwrap();
        if guard.is_none() {
            *guard = Some(self.connect()?);
        }
        let conn = guard.as_ref().unwrap();
        let txn = conn.unchecked_transaction().map_err(sqlite_err)?;
        Self::authorize(&txn, actor, roles)?;
        let result = action(&txn);
        match result {
            Ok(value) => {
                txn.commit().map_err(sqlite_err)?;
                drop(guard);
                self.notify();
                Ok(value)
            }
            Err(err) => {
                txn.rollback().map_err(sqlite_err)?;
                Err(err)
            }
        }
    }

    fn with_db_tx_raw<T>(
        &self,
        action: impl FnOnce(&Transaction) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let mut guard = self.db.lock().unwrap();
        if guard.is_none() {
            *guard = Some(self.connect()?);
        }
        let conn = guard.as_ref().unwrap();
        let txn = conn.unchecked_transaction().map_err(sqlite_err)?;
        match action(&txn) {
            Ok(value) => {
                txn.commit().map_err(sqlite_err)?;
                drop(guard);
                self.notify();
                Ok(value)
            }
            Err(err) => {
                txn.rollback().map_err(sqlite_err)?;
                Err(err)
            }
        }
    }

    fn audit(
        txn: &Transaction,
        actor: &Member,
        action: &str,
        target: &str,
    ) -> Result<(), AppError> {
        txn.execute(
            "INSERT INTO audit_log(actor,action,target,at) VALUES(?,?,?,?)",
            params![actor.id, action, target, now_iso()],
        )
        .map_err(sqlite_err)?;
        Ok(())
    }

    pub fn overview(&self, period: &str) -> Result<Overview, AppError> {
        validate_month(period)?;
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, None)?;
            let (balance, income, expense): (i64, i64, i64) = conn
                .query_row(
                    "SELECT
                       COALESCE(SUM(CASE type WHEN 'IN' THEN amount ELSE -amount END),0),
                       COALESCE(SUM(CASE WHEN type='IN' AND substr(tx_date,1,7)=? THEN amount ELSE 0 END),0),
                       COALESCE(SUM(CASE WHEN type='OUT' AND substr(tx_date,1,7)=? THEN amount ELSE 0 END),0)
                     FROM transactions",
                    params![period, period],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(sqlite_err)?;
            let target = monthly_amount(conn, "monthly_total_targets", period)?;
            let mut trends_stmt = conn
                .prepare("SELECT substr(tx_date,1,7) AS period, SUM(CASE type WHEN 'IN' THEN amount ELSE -amount END) AS net FROM transactions GROUP BY period ORDER BY period")
                .map_err(sqlite_err)?;
            let trends = trends_stmt
                .query_map([], |row| Ok(MonthNet { period: row.get(0)?, net: row.get(1)? }))
                .map_err(sqlite_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            let recent = history_rows(conn, "", "", None, None, 6, 0)?;
            Ok(Overview {
                balance,
                income,
                expense,
                target,
                paid: income,
                recent,
                trends,
            })
        })
    }

    pub fn month_snapshot(&self, period: &str) -> Result<MonthSnapshot, AppError> {
        validate_month(period)?;
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, None)?;
            let opening: i64 = conn
                .query_row(
                    "SELECT COALESCE(SUM(CASE type WHEN 'IN' THEN amount ELSE -amount END),0) FROM transactions WHERE tx_date<?",
                    params![format!("{period}-01")],
                    |row| row.get(0),
                )
                .map_err(sqlite_err)?;
            let (income, expense): (i64, i64) = conn
                .query_row(
                    "SELECT
                       COALESCE(SUM(CASE WHEN type='IN' THEN amount ELSE 0 END),0),
                       COALESCE(SUM(CASE WHEN type='OUT' THEN amount ELSE 0 END),0)
                     FROM transactions WHERE substr(tx_date,1,7)=?",
                    params![period],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(sqlite_err)?;
            let target = monthly_amount(conn, "monthly_total_targets", period)?;
            Ok(MonthSnapshot {
                opening,
                income,
                expense,
                closing: opening + income - expense,
                target,
                paid: income,
            })
        })
    }

    pub fn add_transaction(
        &self,
        entry: &CashTransaction,
        confirm_duplicate: bool,
    ) -> Result<(), AppError> {
        entry.validate()?;
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            let fingerprint = entry.fingerprint();
            if let Some(contributor) = &entry.contributor_id {
                let rows: i64 = txn
                    .query_row(
                        "SELECT COUNT(*) FROM users WHERE id=? AND role=? AND active=1",
                        params![contributor, Role::Siswa.name()],
                        |row| row.get(0),
                    )
                    .map_err(sqlite_err)?;
                if rows == 0 {
                    return Err(AppError::new("Nama penyetor tidak valid."));
                }
            }
            if !confirm_duplicate {
                let exists: Option<i64> = txn
                    .query_row(
                        "SELECT id FROM transactions WHERE fingerprint=? LIMIT 1",
                        params![fingerprint],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(sqlite_err)?;
                if exists.is_some() {
                    return Err(AppError::duplicate());
                }
            }
            txn.execute(
                "INSERT INTO transactions(amount,type,category,contributor_id,tx_date,description,created_by,created_at,fingerprint,submission_id)
                 VALUES(?,?,?,?,?,?,?,?,?,?)",
                params![
                    entry.amount,
                    entry.kind,
                    entry.category.trim(),
                    entry.contributor_id,
                    entry.date,
                    entry.description.trim(),
                    actor.id,
                    now_iso(),
                    fingerprint,
                    new_id()
                ],
            )
            .map_err(sqlite_err)?;
            let id = txn.last_insert_rowid();
            Self::audit(txn, &actor, "transaction.add", &id.to_string())
        })
    }

    fn authorize_txn(
        txn: &Transaction,
        actor: Option<Member>,
        roles: Option<&[Role]>,
    ) -> Result<Member, AppError> {
        let Some(actor) = actor else {
            return Err(AppError::new("Pilih pengguna terlebih dahulu."));
        };
        let member = txn
            .query_row(
                "SELECT id,name,role,active FROM users WHERE id=? AND active=1",
                params![actor.id],
                member_from_row,
            )
            .optional()
            .map_err(sqlite_err)?
            .ok_or_else(|| AppError::new("Pengguna tidak aktif. Pilih pengguna lain."))?;
        if let Some(roles) = roles {
            if !roles.contains(&member.role) {
                return Err(AppError::new("Peran tidak memiliki izin."));
            }
        }
        Ok(member)
    }

    pub fn delete_transaction(&self, id: i64) -> Result<(), AppError> {
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            let changed = txn
                .execute("DELETE FROM transactions WHERE id=?", params![id])
                .map_err(sqlite_err)?;
            if changed != 1 {
                return Err(AppError::new("Transaksi tidak ditemukan."));
            }
            Self::audit(txn, &actor, "transaction.delete", &id.to_string())
        })
    }

    pub fn history(
        &self,
        category: &str,
        keyword: &str,
        from: Option<&str>,
        to: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<CashTransaction>, AppError> {
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, None)?;
            let bad = !(1..=500).contains(&limit)
                || offset < 0
                || dart_len(keyword) > 100
                || from.is_some_and(|d| !valid_date(d))
                || to.is_some_and(|d| !valid_date(d))
                || matches!((from, to), (Some(f), Some(t)) if !valid_month_range(f, t));
            if bad {
                return Err(AppError::new("Filter tidak valid."));
            }
            history_rows(conn, category, keyword, from, to, limit, offset)
        })
    }

    pub fn members(&self) -> Result<Vec<Member>, AppError> {
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, None)?;
            let mut stmt = conn
                .prepare("SELECT id,name,role,active FROM users ORDER BY name")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], member_from_row)
                .map_err(sqlite_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            Ok(rows)
        })
    }

    pub fn student_payments(&self, period: &str) -> Result<Vec<StudentPayment>, AppError> {
        validate_month(period)?;
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, None)?;
            let due = monthly_amount(conn, "monthly_dues", period)?;
            let mut stmt = conn
                .prepare(
                    "SELECT u.id,u.name,u.role,u.active,
                       COALESCE(SUM(t.amount),0) AS total, COUNT(t.id) AS entries
                     FROM users u LEFT JOIN transactions t
                       ON t.contributor_id=u.id AND t.type='IN' AND substr(t.tx_date,1,7)=?
                     WHERE u.role=? AND u.active=1
                     GROUP BY u.id ORDER BY entries=0 DESC, u.name",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![period, Role::Siswa.name()], |row| {
                    Ok(StudentPayment {
                        member: member_from_row(row)?,
                        total: row.get(4)?,
                        count: row.get(5)?,
                        due,
                    })
                })
                .map_err(sqlite_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            Ok(rows)
        })
    }

    pub fn monthly_due(&self, period: &str) -> Result<i64, AppError> {
        validate_month(period)?;
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, None)?;
            monthly_amount(conn, "monthly_dues", period)
        })
    }

    pub fn monthly_targets(&self, period: &str) -> Result<MonthlyTargets, AppError> {
        validate_month(period)?;
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, None)?;
            Ok(MonthlyTargets {
                target: monthly_amount(conn, "monthly_total_targets", period)?,
                due: monthly_amount(conn, "monthly_dues", period)?,
            })
        })
    }

    pub fn set_total_monthly_target(&self, period: &str, amount: i64) -> Result<(), AppError> {
        validate_month(period)?;
        if !(0..=MAX_AMOUNT).contains(&amount) {
            return Err(AppError::new("Target tidak valid."));
        }
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            txn.execute(
                "INSERT OR REPLACE INTO monthly_total_targets(period,amount) VALUES(?,?)",
                params![period, amount],
            )
            .map_err(sqlite_err)?;
            Self::audit(
                txn,
                &actor,
                "target.total.set",
                &format!("{period}:{amount}"),
            )
        })
    }

    pub fn set_monthly_due(&self, period: &str, amount: i64) -> Result<(), AppError> {
        validate_month(period)?;
        if !(0..=MAX_AMOUNT).contains(&amount) {
            return Err(AppError::new("Iuran tidak valid."));
        }
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            txn.execute(
                "INSERT OR REPLACE INTO monthly_dues(period,amount) VALUES(?,?)",
                params![period, amount],
            )
            .map_err(sqlite_err)?;
            Self::audit(txn, &actor, "due.set", &format!("{period}:{amount}"))
        })
    }

    pub fn set_targets(&self, period: &str, target: i64, due: i64) -> Result<(), AppError> {
        validate_month(period)?;
        if !(0..=MAX_AMOUNT).contains(&target) {
            return Err(AppError::new("Target tidak valid."));
        }
        if !(0..=MAX_AMOUNT).contains(&due) {
            return Err(AppError::new("Iuran tidak valid."));
        }
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            txn.execute(
                "INSERT OR REPLACE INTO monthly_total_targets(period,amount) VALUES(?,?)",
                params![period, target],
            )
            .map_err(sqlite_err)?;
            txn.execute(
                "INSERT OR REPLACE INTO monthly_dues(period,amount) VALUES(?,?)",
                params![period, due],
            )
            .map_err(sqlite_err)?;
            Self::audit(
                txn,
                &actor,
                "target.total.set",
                &format!("{period}:{target}"),
            )?;
            Self::audit(txn, &actor, "due.set", &format!("{period}:{due}"))
        })
    }

    pub fn add_member(&self, name: &str, role: Role) -> Result<(), AppError> {
        validate_name(name)?;
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            let id = new_id();
            txn.execute(
                "INSERT INTO users(id,name,role) VALUES(?,?,?)",
                params![id, name.trim(), role.name()],
            )
            .map_err(sqlite_err)?;
            Self::audit(txn, &actor, "member.add", &id)
        })
    }

    pub fn add_students(&self, names: &[String]) -> Result<usize, AppError> {
        let clean: Vec<&String> = names.iter().filter(|n| !n.trim().is_empty()).collect();
        if clean.is_empty() {
            return Err(AppError::new("Nama harus 1–80 karakter."));
        }
        for name in &clean {
            validate_name(name)?;
        }
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            for name in &clean {
                let id = new_id();
                txn.execute(
                    "INSERT INTO users(id,name,role) VALUES(?,?,?)",
                    params![id, name.trim(), Role::Siswa.name()],
                )
                .map_err(sqlite_err)?;
                Self::audit(txn, &actor, "member.add", &id)?;
            }
            Ok(clean.len())
        })
    }

    pub fn change_member(&self, target_id: &str, role: Role, active: bool) -> Result<(), AppError> {
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            if target_id == actor.id && (!active || role != Role::Bendahara) {
                return Err(AppError::new(
                    "Tidak dapat mencabut akses pengelola sendiri.",
                ));
            }
            let changed = txn
                .execute(
                    "UPDATE users SET role=?, active=? WHERE id=?",
                    params![role.name(), if active { 1 } else { 0 }, target_id],
                )
                .map_err(sqlite_err)?;
            if changed != 1 {
                return Err(AppError::new("Anggota tidak ditemukan."));
            }
            Self::audit(txn, &actor, "member.change", target_id)
        })
    }

    pub fn approve(&self, period: &str) -> Result<(), AppError> {
        validate_month(period)?;
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Ketua]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Ketua]))?;
            txn.execute("INSERT OR IGNORE INTO monthly_reports(period) VALUES(?)", params![period])
                .map_err(sqlite_err)?;
            let changed = txn
                .execute(
                    "UPDATE monthly_reports SET approved_by=?, approved_at=? WHERE period=? AND approved_by IS NULL",
                    params![actor.id, now_iso(), period],
                )
                .map_err(sqlite_err)?;
            if changed != 1 {
                return Err(AppError::new("Laporan sudah dikunci."));
            }
            Self::audit(txn, &actor, "report.approve", period)
        })
    }

    pub fn verify(&self, period: &str) -> Result<(), AppError> {
        validate_month(period)?;
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::GuruWali]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::GuruWali]))?;
            let changed = txn
                .execute(
                    "UPDATE monthly_reports SET verified_by=?, verified_at=? WHERE period=? AND approved_by IS NOT NULL AND verified_by IS NULL",
                    params![actor.id, now_iso(), period],
                )
                .map_err(sqlite_err)?;
            if changed != 1 {
                return Err(AppError::new("Laporan belum dikunci atau sudah diverifikasi."));
            }
            Self::audit(txn, &actor, "report.verify", period)
        })
    }

    pub fn report_snapshot(&self, period: &str) -> Result<ReportSnapshot, AppError> {
        validate_month(period)?;
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, None)?;
            let mut stmt = conn
                .prepare(
                    "SELECT t.*, u.name AS contributor_name FROM transactions t LEFT JOIN users u ON u.id=t.contributor_id WHERE substr(t.tx_date,1,7)=? ORDER BY t.tx_date,t.id",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![period], tx_from_row)
                .map_err(sqlite_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            let status = conn
                .query_row(
                    "SELECT period,approved_by,approved_at,verified_by,verified_at FROM monthly_reports WHERE period=?",
                    params![period],
                    |row| {
                        Ok(ReportStatus {
                            period: row.get(0)?,
                            approved_by: row.get(1)?,
                            approved_at: row.get(2)?,
                            verified_by: row.get(3)?,
                            verified_at: row.get(4)?,
                        })
                    },
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(ReportSnapshot { period: period.to_string(), rows, status })
        })
    }

    pub fn backup_snapshot(&self) -> Result<Backup, AppError> {
        let actor = self.current_actor();
        self.with_db(|conn| {
            Self::authorize(conn, actor, Some(&[Role::Bendahara]))?;
            let mut tables = HashMap::new();
            for table in TABLES {
                let cols = columns(table).join(",");
                let mut stmt = conn
                    .prepare(&format!("SELECT {cols} FROM {table}"))
                    .map_err(sqlite_err)?;
                let sql_cols: Vec<String> = (0..stmt.column_count())
                    .map(|i| stmt.column_name(i).unwrap_or("").to_string())
                    .collect();
                let rows = stmt
                    .query_map([], |row| {
                        let mut obj = serde_json::Map::new();
                        for (i, name) in sql_cols.iter().enumerate() {
                            let value: rusqlite::types::Value = row.get(i)?;
                            obj.insert(name.clone(), sql_value_to_json(value));
                        }
                        Ok(obj)
                    })
                    .map_err(sqlite_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sqlite_err)?;
                tables.insert(table.to_string(), rows);
            }
            Ok(Backup { tables })
        })
    }

    pub fn restore(&self, backup: &Backup) -> Result<Member, AppError> {
        let actor = self.current_actor();
        self.with_db_tx(Some(&[Role::Bendahara]), |txn| {
            let actor = Self::authorize_txn(txn, actor.clone(), Some(&[Role::Bendahara]))?;
            for table in TABLES.iter().filter(|t| **t != "users") {
                let count: i64 = txn
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .map_err(sqlite_err)?;
                if count != 0 {
                    return Err(AppError::new(
                        "Pemulihan hanya untuk data kosong. Data lama tidak ditimpa.",
                    ));
                }
            }
            let members: i64 = txn
                .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
                .map_err(sqlite_err)?;
            let users = backup.tables.get("users").cloned().unwrap_or_default();
            let collides = users
                .iter()
                .any(|row| row.get("id").and_then(|v| v.as_str()) == Some(actor.id.as_str()));
            if members != 1 || collides {
                return Err(AppError::new("Gunakan data baru tanpa anggota tambahan."));
            }
            if !users
                .iter()
                .any(|row| row.get("active").and_then(|v| v.as_i64()) == Some(1))
            {
                return Err(AppError::new("Cadangan tidak berisi anggota."));
            }
            txn.execute("DELETE FROM users", []).map_err(sqlite_err)?;
            let triggers: Vec<String> = {
                let mut stmt = txn
                    .prepare("SELECT name FROM sqlite_master WHERE type='trigger'")
                    .map_err(sqlite_err)?;
                let names = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(sqlite_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sqlite_err)?;
                names
            };
            for name in triggers {
                if !name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                    return Err(AppError::new("Skema tidak valid."));
                }
                txn.execute(&format!("DROP TRIGGER {name}"), [])
                    .map_err(sqlite_err)?;
            }
            for table in TABLES {
                for row in backup.tables.get(table).map(Vec::as_slice).unwrap_or(&[]) {
                    let cols = columns(table);
                    let placeholders = vec!["?"; cols.len()].join(",");
                    let sql = format!(
                        "INSERT INTO {table}({}) VALUES({placeholders})",
                        cols.join(",")
                    );
                    let values: Vec<rusqlite::types::Value> = cols
                        .iter()
                        .map(|c| json_to_sql_value(row.get(*c).unwrap_or(&serde_json::Value::Null)))
                        .collect();
                    txn.execute(&sql, rusqlite::params_from_iter(values))
                        .map_err(sqlite_err)?;
                }
            }
            for statement in SCHEMA.split("-- @statement") {
                if statement.trim().starts_with("CREATE TRIGGER") {
                    txn.execute(statement, []).map_err(sqlite_err)?;
                }
            }
            let bad_relations: i64 = txn
                .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get(0)
                })
                .map_err(sqlite_err)?;
            if bad_relations != 0 {
                return Err(AppError::new(
                    "Relasi cadangan rusak. Pemulihan dibatalkan.",
                ));
            }
            Ok(())
        })?;
        let owner = self
            .open()?
            .ok_or_else(|| AppError::new("Cadangan tidak berisi anggota."))?;
        Ok(owner)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MonthlyTargets {
    pub target: i64,
    pub due: i64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReportStatus {
    pub period: String,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    pub verified_by: Option<String>,
    pub verified_at: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReportSnapshot {
    pub period: String,
    pub rows: Vec<CashTransaction>,
    pub status: Option<ReportStatus>,
}

fn io_err(err: std::io::Error) -> AppError {
    AppError::new(format!("Operasi gagal. Data lama tetap tersimpan. ({err})"))
}

fn validate_name(name: &str) -> Result<(), AppError> {
    if name.trim().is_empty() || dart_len(name) > 80 {
        return Err(AppError::new("Nama harus 1–80 karakter."));
    }
    Ok(())
}

fn quarantine_legacy(path: &Path) -> Result<(), AppError> {
    if !path.exists() {
        return Ok(());
    }
    let mut file = fs::File::open(path).map_err(io_err)?;
    let mut header = [0u8; 16];
    let read = file.read(&mut header).map_err(io_err)?;
    if read == 16 && &header == b"SQLite format 3\0" {
        return Ok(());
    }
    let mut target = PathBuf::from(format!("{}.legacy", path.display()));
    if target.exists() {
        let stamp = Utc::now().timestamp_millis();
        target = PathBuf::from(format!("{}.legacy-{stamp}", path.display()));
    }
    fs::rename(path, target).map_err(io_err)?;
    Ok(())
}

fn create_schema(conn: &Connection) -> Result<(), AppError> {
    for statement in SCHEMA.split("-- @statement") {
        if !statement.trim().is_empty() {
            conn.execute(statement, []).map_err(sqlite_err)?;
        }
    }
    Ok(())
}

fn migrate(conn: &Connection, old_version: i64) -> Result<(), AppError> {
    if old_version < 2 {
        conn.execute(
            "CREATE TABLE IF NOT EXISTS monthly_dues (
              period TEXT PRIMARY KEY CHECK(length(period)=7 AND substr(period,6,2) BETWEEN '01' AND '12'),
              amount INTEGER NOT NULL CHECK(typeof(amount)='integer' AND amount BETWEEN 0 AND 1000000000000)
            )",
            [],
        )
        .map_err(sqlite_err)?;
    }
    conn.pragma_update(None, "user_version", 2)
        .map_err(sqlite_err)?;
    Ok(())
}

fn member_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Member> {
    let role_raw: String = row.get(2)?;
    let role = Role::parse(&role_raw).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Peran anggota tidak dikenal.",
            )),
        )
    })?;
    Ok(Member {
        id: row.get(0)?,
        name: row.get(1)?,
        role,
        active: row.get::<_, i64>(3)? == 1,
    })
}

fn tx_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CashTransaction> {
    Ok(CashTransaction {
        id: Some(row.get("id")?),
        amount: row.get("amount")?,
        kind: row.get("type")?,
        category: row.get("category")?,
        contributor_id: row.get("contributor_id")?,
        contributor_name: row.get("contributor_name").ok(),
        date: row.get("tx_date")?,
        description: row.get("description")?,
    })
}

fn monthly_amount(conn: &Connection, table: &str, period: &str) -> Result<i64, AppError> {
    let value: Option<i64> = conn
        .query_row(
            &format!("SELECT amount FROM {table} WHERE period=?"),
            params![period],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_err)?;
    Ok(value.unwrap_or(0))
}

fn history_rows(
    conn: &Connection,
    category: &str,
    keyword: &str,
    from: Option<&str>,
    to: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Vec<CashTransaction>, AppError> {
    let mut where_parts: Vec<&str> = Vec::new();
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    if !category.is_empty() {
        where_parts.push("t.category=?");
        args.push(category.to_string().into());
    }
    if !keyword.is_empty() {
        where_parts.push("(instr(lower(t.description),lower(?))>0 OR instr(lower(COALESCE(u.name,'')),lower(?))>0)");
        args.push(keyword.to_string().into());
        args.push(keyword.to_string().into());
    }
    if let Some(from) = from {
        where_parts.push("t.tx_date>=?");
        args.push(from.to_string().into());
    }
    if let Some(to) = to {
        where_parts.push("t.tx_date<=?");
        args.push(to.to_string().into());
    }
    let clause = if where_parts.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", where_parts.join(" AND "))
    };
    let sql = format!(
        "SELECT t.*, u.name AS contributor_name FROM transactions t LEFT JOIN users u ON u.id=t.contributor_id {clause} ORDER BY t.tx_date DESC,t.id DESC LIMIT ? OFFSET ?"
    );
    args.push(limit.into());
    args.push(offset.into());
    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(args), tx_from_row)
        .map_err(sqlite_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sqlite_err)?;
    Ok(rows)
}

fn sql_value_to_json(value: rusqlite::types::Value) -> serde_json::Value {
    use rusqlite::types::Value as V;
    match value {
        V::Null => serde_json::Value::Null,
        V::Integer(i) => serde_json::Value::from(i),
        V::Real(f) => serde_json::Value::from(f),
        V::Text(s) => serde_json::Value::from(s),
        V::Blob(b) => serde_json::Value::from(b),
    }
}

fn json_to_sql_value(value: &serde_json::Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as V;
    match value {
        serde_json::Value::Null => V::Null,
        serde_json::Value::Bool(b) => V::Integer(if *b { 1 } else { 0 }),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                V::Integer(i)
            } else {
                V::Real(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => V::Text(s.clone()),
        other => V::Text(other.to_string()),
    }
}

pub fn period_from_date(date: NaiveDate) -> String {
    month_of(date)
}
