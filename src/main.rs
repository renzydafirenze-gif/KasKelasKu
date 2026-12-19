use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use kaskelasku::exports::Exports;
use kaskelasku::repository::Repository;
use kaskelasku::server::{app, AppState};

fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("KASKELASKU_DATA_DIR") {
        return PathBuf::from(dir);
    }
    if let Ok(dir) = std::env::var("XDG_DATA_HOME") {
        return PathBuf::from(dir).join("kaskelasku");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".local/share/kaskelasku")
}

#[tokio::main]
async fn main() {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let dark = std::fs::read_to_string(dir.join("settings.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|value| value.get("dark").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    let repo = Arc::new(Repository::new(dir.join("kaskelasku.db")));
    let exports = Exports::with_temp_dir(repo.clone(), &dir, std::env::temp_dir());
    let state = Arc::new(AppState {
        repo,
        exports,
        data_dir: dir.clone(),
        dark: AtomicBool::new(dark),
    });
    let port: u16 = std::env::var("KASKELASKU_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap_or_else(|e| panic!("Tidak bisa membuka port {port}: {e}"));
    println!(
        "KasKelasKu 1.2.4 berjalan di http://127.0.0.1:{port} (data: {})",
        dir.display()
    );
    axum::serve(listener, app(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .unwrap();
}
