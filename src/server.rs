use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::exports::Exports;
use crate::models::{AppError, CashTransaction, Role};
use crate::repository::Repository;

pub const VERSION: &str = "1.2.4";
const INDEX_HTML: &str = include_str!("../assets/index.html");

pub struct AppState {
    pub repo: Arc<Repository>,
    pub exports: Exports,
    pub data_dir: PathBuf,
    pub dark: AtomicBool,
}

struct ApiError(AppError);

impl From<AppError> for ApiError {
    fn from(value: AppError) -> Self {
        ApiError(value)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::BAD_REQUEST;
        let body = json!({ "error": self.0.message, "duplicate": self.0.duplicate });
        (status, Json(body)).into_response()
    }
}

type Api<T> = Result<T, ApiError>;

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

#[derive(Deserialize)]
struct IdBody {
    id: String,
}

#[derive(Deserialize)]
struct TransactionBody {
    #[serde(rename = "type")]
    kind: String,
    amount: i64,
    category: String,
    description: String,
    date: String,
    contributor_id: Option<String>,
    #[serde(default)]
    confirm_duplicate: bool,
}

#[derive(Deserialize)]
struct MemberBody {
    name: Option<String>,
    names: Option<Vec<String>>,
    role: Option<Role>,
}

#[derive(Deserialize)]
struct ChangeMemberBody {
    role: Role,
    active: bool,
}

#[derive(Deserialize)]
struct TargetBody {
    period: String,
    target: i64,
    due: i64,
}

#[derive(Deserialize)]
struct PeriodBody {
    period: String,
}

#[derive(Deserialize)]
struct SettingsBody {
    dark: bool,
}

#[derive(Deserialize)]
struct RestoreBody {
    content: Option<String>,
}

pub fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/state", get(api_state))
        .route("/api/open", post(api_open))
        .route("/api/owner", post(api_owner))
        .route("/api/switch", post(api_switch))
        .route("/api/overview", get(api_overview))
        .route("/api/history", get(api_history))
        .route("/api/transactions", post(api_add_transaction))
        .route("/api/transactions/{id}", delete(api_delete_transaction))
        .route("/api/members", get(api_members).post(api_add_member))
        .route("/api/members/{id}", put(api_change_member))
        .route("/api/payments", get(api_payments))
        .route("/api/target", get(api_target).put(api_set_target))
        .route("/api/report", get(api_report))
        .route("/api/report/pdf", get(api_report_pdf))
        .route("/api/report/csv", get(api_report_csv))
        .route("/api/approve", post(api_approve))
        .route("/api/verify", post(api_verify))
        .route("/api/backup", get(api_backup))
        .route("/api/restore", post(api_restore))
        .route("/api/settings", put(api_settings))
        .layer(DefaultBodyLimit::max(160 * 1024 * 1024))
        .with_state(state)
}

async fn index() -> Response {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        INDEX_HTML,
    )
        .into_response()
}

async fn api_state(State(state): State<Arc<AppState>>) -> Api<Json<Value>> {
    let session = state.repo.current_actor();
    let members = if session.is_some() {
        state.repo.members().unwrap_or_default()
    } else {
        vec![]
    };
    Ok(Json(json!({
        "version": VERSION,
        "dark": state.dark.load(Ordering::Relaxed),
        "session": session,
        "members": members,
    })))
}

async fn api_open(State(state): State<Arc<AppState>>) -> Api<Json<Value>> {
    let member = state.repo.open()?;
    Ok(Json(json!({ "session": member })))
}

async fn api_owner(
    State(state): State<Arc<AppState>>,
    Json(body): Json<NameBody>,
) -> Api<Json<Value>> {
    let member = state.repo.create_owner(&body.name)?;
    Ok(Json(json!({ "session": member })))
}

async fn api_switch(
    State(state): State<Arc<AppState>>,
    Json(body): Json<IdBody>,
) -> Api<Json<Value>> {
    let member = state.repo.switch_user(&body.id)?;
    Ok(Json(json!({ "session": member })))
}

#[derive(Deserialize)]
struct OverviewQuery {
    period: String,
}

async fn api_overview(
    State(state): State<Arc<AppState>>,
    Query(query): Query<OverviewQuery>,
) -> Api<Json<Value>> {
    let overview = state.repo.overview(&query.period)?;
    Ok(Json(serde_json::to_value(overview).unwrap()))
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default)]
    keyword: String,
    #[serde(default)]
    category: String,
    from: Option<String>,
    to: Option<String>,
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

fn default_limit() -> i64 {
    100
}

async fn api_history(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HistoryQuery>,
) -> Api<Json<Value>> {
    let rows = state.repo.history(
        &query.category,
        &query.keyword,
        query.from.as_deref(),
        query.to.as_deref(),
        query.limit,
        query.offset,
    )?;
    Ok(Json(json!({ "rows": rows })))
}

async fn api_add_transaction(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TransactionBody>,
) -> Api<Json<Value>> {
    let description = if body.description.trim().is_empty() {
        body.category.clone()
    } else {
        body.description
    };
    let entry = CashTransaction {
        id: None,
        amount: body.amount,
        kind: body.kind,
        category: body.category,
        contributor_id: body.contributor_id,
        contributor_name: None,
        date: body.date,
        description,
    };
    state.repo.add_transaction(&entry, body.confirm_duplicate)?;
    Ok(Json(json!({ "ok": true })))
}

async fn api_delete_transaction(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Api<Json<Value>> {
    state.repo.delete_transaction(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn api_members(State(state): State<Arc<AppState>>) -> Api<Json<Value>> {
    Ok(Json(json!({ "members": state.repo.members()? })))
}

async fn api_add_member(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MemberBody>,
) -> Api<Json<Value>> {
    if let Some(names) = body.names {
        let count = state.repo.add_students(&names)?;
        return Ok(Json(json!({ "count": count })));
    }
    let name = body.name.unwrap_or_default();
    let role = body.role.unwrap_or(Role::Siswa);
    state.repo.add_member(&name, role)?;
    Ok(Json(json!({ "ok": true })))
}

async fn api_change_member(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ChangeMemberBody>,
) -> Api<Json<Value>> {
    state.repo.change_member(&id, body.role, body.active)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PaymentsQuery {
    period: String,
}

async fn api_payments(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PaymentsQuery>,
) -> Api<Json<Value>> {
    let rows = state.repo.student_payments(&query.period)?;
    Ok(Json(json!({ "payments": rows })))
}

async fn api_target(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PaymentsQuery>,
) -> Api<Json<Value>> {
    let targets = state.repo.monthly_targets(&query.period)?;
    Ok(Json(
        json!({ "target": targets.target, "due": targets.due }),
    ))
}

async fn api_set_target(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TargetBody>,
) -> Api<Json<Value>> {
    state
        .repo
        .set_targets(&body.period, body.target, body.due)?;
    Ok(Json(json!({ "ok": true })))
}

async fn api_report(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PaymentsQuery>,
) -> Api<Json<Value>> {
    let snapshot = state.repo.report_snapshot(&query.period)?;
    let summary = state.repo.month_snapshot(&query.period)?;
    let mut snapshot = serde_json::to_value(snapshot).unwrap();
    if snapshot["status"].is_null() {
        snapshot["status"] = json!({});
    }
    Ok(Json(json!({
        "snapshot": snapshot,
        "summary": summary,
    })))
}

fn attachment(content_type: &str, filename: &str, bytes: Vec<u8>) -> Response {
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(bytes))
        .unwrap();
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

async fn api_report_pdf(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PaymentsQuery>,
) -> Api<Response> {
    let files = state.exports.report(&query.period)?;
    let bytes = std::fs::read(&files.pdf).map_err(|_| AppError::new("Berkas PDF gagal dibaca."))?;
    Ok(attachment(
        "application/pdf",
        &format!("KasKelasKu-{}.pdf", query.period),
        bytes,
    ))
}

async fn api_report_csv(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PaymentsQuery>,
) -> Api<Response> {
    let files = state.exports.report(&query.period)?;
    let bytes = std::fs::read(&files.csv).map_err(|_| AppError::new("Berkas CSV gagal dibaca."))?;
    Ok(attachment(
        "text/csv; charset=utf-8",
        &format!("KasKelasKu-{}.csv", query.period),
        bytes,
    ))
}

async fn api_approve(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PeriodBody>,
) -> Api<Json<Value>> {
    state.repo.approve(&body.period)?;
    Ok(Json(json!({ "ok": true })))
}

async fn api_verify(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PeriodBody>,
) -> Api<Json<Value>> {
    state.repo.verify(&body.period)?;
    Ok(Json(json!({ "ok": true })))
}

async fn api_backup(State(state): State<Arc<AppState>>) -> Api<Response> {
    let file = state.exports.backup()?;
    let bytes = std::fs::read(&file).map_err(|_| AppError::new("Cadangan gagal dibaca."))?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "KasKelasKu-backup.json".into());
    Ok(attachment("application/json", &name, bytes))
}

async fn api_restore(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RestoreBody>,
) -> Api<Json<Value>> {
    let Some(content) = body.content else {
        return Err(ApiError(AppError::new("Cadangan tidak valid.")));
    };
    let member = state.exports.restore(content.as_bytes())?;
    Ok(Json(json!({ "session": member })))
}

async fn api_settings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SettingsBody>,
) -> Api<Json<Value>> {
    let path = state.data_dir.join("settings.json");
    let temp = state.data_dir.join("settings.json.partial");
    let bytes = json!({ "dark": body.dark }).to_string();
    let write = (|| -> std::io::Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(&state.data_dir)?;
        let mut handle = std::fs::File::create(&temp)?;
        handle.write_all(bytes.as_bytes())?;
        handle.sync_all()?;
        drop(handle);
        std::fs::rename(&temp, &path)?;
        Ok(())
    })();
    if let Err(err) = write {
        let _ = std::fs::remove_file(&temp);
        return Err(ApiError(AppError::new(format!(
            "Pengaturan gagal disimpan: {err}"
        ))));
    }
    state.dark.store(body.dark, Ordering::Relaxed);
    Ok(Json(json!({ "ok": true })))
}
