use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use kaskelasku::backup::Backup;
use kaskelasku::exports::Exports;
use kaskelasku::repository::Repository;
use kaskelasku::server::{app, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

fn setup() -> (tempfile::TempDir, Arc<Repository>, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let repo = Arc::new(Repository::new(dir.path().join("test.db")));
    let exports = Exports::with_temp_dir(repo.clone(), dir.path(), dir.path().join("tmp"));
    let state = Arc::new(AppState {
        repo: repo.clone(),
        exports,
        data_dir: dir.path().to_path_buf(),
        dark: AtomicBool::new(false),
    });
    (dir, repo, app(state))
}

async fn call(
    router: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(match body {
            Some(value) => Body::from(value.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn raw(
    router: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(match body {
            Some(value) => Body::from(value.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let bytes = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, bytes, content_type)
}

#[tokio::test]
async fn index_and_onboarding_api_flow() {
    let (_dir, _repo, router) = setup();
    let (status, body, content_type) = raw(&router, "GET", "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/html"));
    assert!(String::from_utf8(body).unwrap().contains("KasKelasKu"));

    let (status, st) = call(&router, "GET", "/api/state", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(st["session"], Value::Null);
    assert_eq!(st["version"], "1.2.4");

    let (status, body) = call(&router, "POST", "/api/owner", Some(json!({"name": "Budi"}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["session"]["role"], "bendahara");

    let (status, body) = call(&router, "POST", "/api/owner", Some(json!({"name": "Lain"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("Data sudah ada"));

    let (status, body) = call(
        &router,
        "POST",
        "/api/members",
        Some(json!({"names": ["Siti", "Adi"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);
    let (_, members) = call(&router, "GET", "/api/members", None).await;
    let siti = members["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "Siti")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let tx = json!({
        "type": "IN", "amount": 10000, "category": "Kas",
        "description": "", "date": "2026-10-15", "contributor_id": siti
    });
    let (status, _) = call(&router, "POST", "/api/transactions", Some(tx.clone())).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&router, "POST", "/api/transactions", Some(tx.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["duplicate"], true);
    let (status, _) = call(
        &router,
        "POST",
        "/api/transactions",
        Some(json!({
            "type": "IN", "amount": 10000, "category": "Kas",
            "description": "Kas", "date": "2026-10-15", "contributor_id": siti,
            "confirm_duplicate": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, overview) = call(&router, "GET", "/api/overview?period=2026-10", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(overview["balance"], 20000);
    assert_eq!(overview["recent"][0]["contributor_name"], "Siti");

    let (status, history) = call(&router, "GET", "/api/history?keyword=siti&limit=10", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history["rows"].as_array().unwrap().len(), 2);

    let (status, _) = call(
        &router,
        "PUT",
        "/api/target",
        Some(json!({"period": "2026-10", "target": 50000, "due": 15000})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, payments) = call(&router, "GET", "/api/payments?period=2026-10", None).await;
    let rows = payments["payments"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["member"]["name"], "Adi");
    assert_eq!(rows[1]["total"], 20000);
    assert_eq!(rows[1]["due"], 15000);
    let (_, target) = call(&router, "GET", "/api/target?period=2026-10", None).await;
    assert_eq!(target["due"], 15000);
}

#[tokio::test]
async fn report_exports_approval_and_backup_restore_api() {
    let (_dir, repo, router) = setup();
    call(&router, "POST", "/api/owner", Some(json!({"name": "Budi"}))).await;
    call(
        &router,
        "POST",
        "/api/members",
        Some(json!({"name": "Siti", "role": "siswa"})),
    )
    .await;
    call(
        &router,
        "POST",
        "/api/members",
        Some(json!({"name": "Ketua", "role": "ketua"})),
    )
    .await;
    call(
        &router,
        "POST",
        "/api/members",
        Some(json!({"name": "Wali", "role": "guruWali"})),
    )
    .await;
    call(
        &router,
        "POST",
        "/api/transactions",
        Some(json!({
            "type": "OUT", "amount": 1000, "category": "Alat",
            "description": "=formula", "date": "2026-10-16"
        })),
    )
    .await;
    call(
        &router,
        "PUT",
        "/api/target",
        Some(json!({"period": "2026-10", "target": 20000, "due": 5000})),
    )
    .await;

    let (status, body) = call(&router, "GET", "/api/report?period=2026-10", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["summary"]["closing"], -1000);
    assert_eq!(body["snapshot"]["rows"].as_array().unwrap().len(), 1);

    let (status, csv, content_type) =
        raw(&router, "GET", "/api/report/csv?period=2026-10", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/csv"));
    let csv = String::from_utf8(csv).unwrap();
    assert!(csv.contains("'=formula"));
    assert!(csv.contains("Target kas,20000"));
    let (status, pdf, content_type) =
        raw(&router, "GET", "/api/report/pdf?period=2026-10", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/pdf");
    assert!(pdf.starts_with(b"%PDF-"));

    let (status, backup_bytes, content_type) = raw(&router, "GET", "/api/backup", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("application/json"));
    let backup: Value = serde_json::from_slice(&backup_bytes).unwrap();
    assert_eq!(backup["schema"], 1);

    let members = repo.members().unwrap();
    let ketua = members.iter().find(|m| m.name == "Ketua").unwrap();
    let wali = members.iter().find(|m| m.name == "Wali").unwrap();
    let (status, _) = call(
        &router,
        "POST",
        "/api/approve",
        Some(json!({"period": "2026-10"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    call(
        &router,
        "POST",
        "/api/switch",
        Some(json!({"id": ketua.id})),
    )
    .await;
    let (status, _) = call(
        &router,
        "POST",
        "/api/approve",
        Some(json!({"period": "2026-10"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &router,
        "POST",
        "/api/transactions",
        Some(json!({
            "type": "IN", "amount": 1000, "category": "Kas",
            "description": "Terkunci", "date": "2026-10-17"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    call(&router, "POST", "/api/switch", Some(json!({"id": wali.id}))).await;
    let (status, _) = call(
        &router,
        "POST",
        "/api/verify",
        Some(json!({"period": "2026-10"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &router,
        "POST",
        "/api/verify",
        Some(json!({"period": "2026-10"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let other_dir = tempfile::tempdir().unwrap();
    let other_repo = Arc::new(Repository::new(other_dir.path().join("restore.db")));
    other_repo.create_owner("Baru").unwrap();
    let state = Arc::new(AppState {
        repo: other_repo.clone(),
        exports: Exports::with_temp_dir(
            other_repo.clone(),
            other_dir.path(),
            other_dir.path().join("tmp"),
        ),
        data_dir: other_dir.path().to_path_buf(),
        dark: AtomicBool::new(false),
    });
    let other_router = app(state);
    let (status, body) = call(
        &other_router,
        "POST",
        "/api/restore",
        Some(json!({
            "content": String::from_utf8(backup_bytes).unwrap()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["session"]["name"], "Budi");
    let (status, body) = call(
        &other_router,
        "POST",
        "/api/restore",
        Some(json!({"content": "not-json"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string());
}

#[tokio::test]
async fn settings_route_persists_dark_mode() {
    let (dir, _repo, router) = setup();
    let (status, _) = call(&router, "PUT", "/api/settings", Some(json!({"dark": true}))).await;
    assert_eq!(status, StatusCode::OK);
    let (_, st) = call(&router, "GET", "/api/state", None).await;
    assert_eq!(st["dark"], true);
    let saved = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
    assert!(saved.contains("true"));
}

#[tokio::test]
async fn restore_rejects_paths_and_rolls_back_invalid_duplicate_ids() {
    let (_dir, repo, router) = setup();
    call(&router, "POST", "/api/owner", Some(json!({"name": "Budi"}))).await;
    let owner = repo.current_member().unwrap();
    let backup = repo.backup_snapshot().unwrap();

    let other_dir = tempfile::tempdir().unwrap();
    let other_repo = Arc::new(Repository::new(other_dir.path().join("restore.db")));
    let other_owner = other_repo.create_owner("Baru").unwrap();
    let state = Arc::new(AppState {
        repo: other_repo.clone(),
        exports: Exports::with_temp_dir(
            other_repo.clone(),
            other_dir.path(),
            other_dir.path().join("tmp"),
        ),
        data_dir: other_dir.path().to_path_buf(),
        dark: AtomicBool::new(false),
    });
    let other_router = app(state);
    let (status, _) = call(
        &other_router,
        "POST",
        "/api/restore",
        Some(json!({"path": "/etc/passwd"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut broken = backup.clone();
    let tx = json!({
        "id": 7,
        "amount": 5000,
        "type": "IN",
        "category": "Kas",
        "contributor_id": null,
        "tx_date": "2026-10-15",
        "description": "Iuran",
        "created_by": owner.id,
        "created_at": "2026-10-15T00:00:00Z",
        "fingerprint": "hash",
        "submission_id": "sub"
    });
    broken.tables.insert(
        "transactions".into(),
        vec![
            tx.as_object().unwrap().clone(),
            tx.as_object().unwrap().clone(),
        ],
    );
    let content = Backup::to_json(&broken).unwrap().to_string();
    let (status, body) = call(
        &other_router,
        "POST",
        "/api/restore",
        Some(json!({"content": content})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string());
    assert_eq!(other_repo.current_member().unwrap().id, other_owner.id);
    assert!(other_repo
        .members()
        .unwrap()
        .iter()
        .any(|m| m.name == "Baru"));
    // Triggers must still be active after the rolled-back restore.
    assert!(other_repo.delete_transaction(1).is_err());
}
