use sea_orm::{ConnectionTrait, Database, DatabaseConnection, EntityTrait};
use tauri::Manager;
mod entities;
mod server;
mod sync;

pub struct AppState {
    pub db: DatabaseConnection,
    pub cloud_address: tokio::sync::watch::Sender<String>,
    pub reading_interval: tokio::sync::watch::Sender<u64>,
}

#[tauri::command]
fn app_ready(app: tauri::AppHandle) {
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.show();
        let _ = main.set_focus();
    }
    if let Some(splash) = app.get_webview_window("splash") {
        let _ = splash.close();
    }
}

// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[tauri::command]
fn restart_app(app: tauri::AppHandle) {
    app.request_restart();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let url = "sqlite://grems_edge.db";
            let db = tauri::async_runtime::block_on(Database::connect(url))?;
            // Online state describes live WebSocket connections, which cannot
            // survive an application restart. Clear persisted flags before
            // serving the frontend so stale state never grants settings access.
            tauri::async_runtime::block_on(async {
                db.execute_unprepared("CREATE TABLE IF NOT EXISTS wallet_overshoots (id TEXT PRIMARY KEY, wallet_id TEXT NOT NULL, allocation_id TEXT NOT NULL, session_id TEXT NOT NULL, currency TEXT NOT NULL, owed_minor INTEGER NOT NULL, status TEXT NOT NULL DEFAULT 'pending', created_at TEXT NOT NULL, acknowledged_at TEXT)").await?;
                crate::entities::chargers::Entity::update_many()
                    .col_expr(
                        crate::entities::chargers::Column::IsOnline,
                        sea_orm::sea_query::Expr::value(0),
                    )
                    .exec(&db)
                    .await
            })?;
            let connections = server::outbound::ChargerConnections::default();
            let address = tauri::async_runtime::block_on(sync::load_address(&db))?;
            let (cloud_address, address_rx) = tokio::sync::watch::channel(address);
            let interval = tauri::async_runtime::block_on(sync::load_interval(&db))?;
            let (reading_interval, interval_rx) = tokio::sync::watch::channel(interval);
            let holds = sync::holds::HoldManager::default();
            tauri::async_runtime::spawn(sync::run(db.clone(), connections.clone(), address_rx, interval_rx, holds.clone()));
            tauri::async_runtime::spawn(sync::budget::run(db.clone(), connections.clone(), holds));
            let server_db = db.clone();
            let server_app = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(error) = actix_web::rt::System::new()
                    .block_on(crate::server::start_server(server_db, server_app, connections))
                {
                    eprintln!("OCPP WebSocket server stopped: {error}");
                }
            });
            app.manage(AppState { db, cloud_address, reading_interval });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            greet,
            restart_app,
            app_ready,
            sync::get_cloud_address,
            sync::set_cloud_address,
            sync::get_reading_interval,
            sync::set_reading_interval,
            sync::get_price_per_kwh,
            sync::set_price_per_kwh,
            sync::get_local_authorize_offline,
            sync::set_local_authorize_offline,
            sync::get_charger_settings,
            sync::set_charger_settings,
            server::commands::charger::create_charger,
            server::commands::charger::update_charger,
            server::commands::charger::load_chargers,
            server::commands::credential::load_credentials,
            server::commands::credential::create_credential,
            server::commands::credential::update_credential,
            server::commands::event::load_events,
            server::commands::session::load_sessions
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

// sea-orm-cli generate entity -u "sqlite://src-tauri/grems_edge.db?mode=ro" -o src-tauri/src/entities -t connectors
