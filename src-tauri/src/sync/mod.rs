mod commands;
mod publisher;
pub(crate) mod budget;
pub(crate) mod holds;

use crate::{entities::{edge_config, outbox}, server::outbound::ChargerConnections, AppState};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tauri::State;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use uuid::Uuid;

const ADDRESS_KEY: &str = "cloud_websocket_address";
const INTERVAL_KEY: &str = "reading_interval_seconds";
const DEFAULT_INTERVAL: u64 = 5;
const PRICE_KEY: &str = "price_minor_per_kwh";
pub(crate) const LOCAL_AUTHORIZE_OFFLINE_KEY: &str = "local_authorize_offline";
pub(crate) const HEARTBEAT_INTERVAL_KEY: &str = "heartbeat_interval_seconds";
pub(crate) const METER_INTERVAL_KEY: &str = "meter_value_interval_seconds";

async fn set_config_value(db: &DatabaseConnection, key: &str, value: String) -> Result<(), String> {
    if let Some(row) = edge_config::Entity::find_by_id(key).one(db).await.map_err(|e| e.to_string())? {
        let mut active: edge_config::ActiveModel = row.into();
        active.value = Set(Some(value));
        active.update(db).await.map_err(|e| e.to_string())?;
    } else {
        edge_config::ActiveModel { key: Set(key.into()), value: Set(Some(value)) }.insert(db).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn get_charger_settings(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "heartbeat_interval": edge_config::Entity::find_by_id(HEARTBEAT_INTERVAL_KEY).one(&state.db).await.map_err(|e| e.to_string())?.and_then(|r| r.value).and_then(|v| v.parse::<u64>().ok()).unwrap_or(300),
        "meter_interval": edge_config::Entity::find_by_id(METER_INTERVAL_KEY).one(&state.db).await.map_err(|e| e.to_string())?.and_then(|r| r.value).and_then(|v| v.parse::<u64>().ok()).unwrap_or(60)
    }))
}

#[tauri::command]
pub async fn set_charger_settings(heartbeat_interval: u64, meter_interval: u64, state: State<'_, AppState>) -> Result<(), String> {
    if !(10..=3600).contains(&heartbeat_interval) || !(1..=3600).contains(&meter_interval) {
        return Err("Intervals are out of range".into());
    }
    set_config_value(&state.db, HEARTBEAT_INTERVAL_KEY, heartbeat_interval.to_string()).await?;
    set_config_value(&state.db, METER_INTERVAL_KEY, meter_interval.to_string()).await
}

#[tauri::command]
pub async fn get_local_authorize_offline(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(edge_config::Entity::find_by_id(LOCAL_AUTHORIZE_OFFLINE_KEY).one(&state.db).await
        .map_err(|e| e.to_string())?.and_then(|row| row.value).is_some_and(|value| value == "true"))
}

#[tauri::command]
pub async fn set_local_authorize_offline(enabled: bool, state: State<'_, AppState>) -> Result<(), String> {
    let existing = edge_config::Entity::find_by_id(LOCAL_AUTHORIZE_OFFLINE_KEY).one(&state.db).await.map_err(|e| e.to_string())?;
    if let Some(row) = existing {
        let mut active: edge_config::ActiveModel = row.into();
        active.value = Set(Some(enabled.to_string()));
        active.update(&state.db).await.map_err(|e| e.to_string())?;
    } else {
        edge_config::ActiveModel { key: Set(LOCAL_AUTHORIZE_OFFLINE_KEY.into()), value: Set(Some(enabled.to_string())) }.insert(&state.db).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn get_price_per_kwh(state: State<'_, AppState>) -> Result<Option<u64>, String> {
    let row = edge_config::Entity::find_by_id(PRICE_KEY).one(&state.db).await.map_err(|e| e.to_string())?;
    Ok(row.and_then(|r| r.value).and_then(|v| v.parse().ok()))
}

#[tauri::command]
pub async fn set_price_per_kwh(minor: u64, state: State<'_, AppState>) -> Result<(), String> {
    if minor == 0 || minor > 9_000_000_000_000 {
        return Err("Enter a positive price per kWh".into());
    }
    let existing = edge_config::Entity::find_by_id(PRICE_KEY).one(&state.db).await.map_err(|e| e.to_string())?;
    if let Some(row) = existing {
        let mut active: edge_config::ActiveModel = row.into();
        active.value = Set(Some(minor.to_string()));
        active.update(&state.db).await.map_err(|e| e.to_string())?;
    } else {
        edge_config::ActiveModel { key: Set(PRICE_KEY.into()), value: Set(Some(minor.to_string())) }
            .insert(&state.db).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub async fn load_interval(db: &DatabaseConnection) -> Result<u64, sea_orm::DbErr> {
    Ok(edge_config::Entity::find_by_id(INTERVAL_KEY).one(db).await?
        .and_then(|row| row.value).and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (1..=3600).contains(value)).unwrap_or(DEFAULT_INTERVAL))
}

#[tauri::command]
pub async fn get_reading_interval(state: State<'_, AppState>) -> Result<u64, String> {
    Ok(*state.reading_interval.borrow())
}

#[tauri::command]
pub async fn set_reading_interval(seconds: u64, state: State<'_, AppState>) -> Result<(), String> {
    if !(1..=3600).contains(&seconds) {
        return Err("Reading interval must be between 1 and 3600 seconds".into());
    }
    let existing = edge_config::Entity::find_by_id(INTERVAL_KEY).one(&state.db).await.map_err(|e| e.to_string())?;
    if let Some(row) = existing {
        let mut active: edge_config::ActiveModel = row.into();
        active.value = Set(Some(seconds.to_string()));
        active.update(&state.db).await.map_err(|e| e.to_string())?;
    } else {
        edge_config::ActiveModel { key: Set(INTERVAL_KEY.into()), value: Set(Some(seconds.to_string())) }
            .insert(&state.db).await.map_err(|e| e.to_string())?;
    }
    state.reading_interval.send_replace(seconds);
    Ok(())
}

pub async fn load_address(db: &DatabaseConnection) -> Result<String, sea_orm::DbErr> {
    Ok(edge_config::Entity::find_by_id(ADDRESS_KEY).one(db).await?
        .and_then(|row| row.value).unwrap_or_default())
}

async fn edge_id(db: &DatabaseConnection) -> Result<String, sea_orm::DbErr> {
    const KEY: &str = "edge_id";
    if let Some(value) = edge_config::Entity::find_by_id(KEY).one(db).await?.and_then(|row| row.value) {
        return Ok(value);
    }
    let id = Uuid::now_v7().to_string();
    edge_config::ActiveModel { key: Set(KEY.into()), value: Set(Some(id.clone())) }.insert(db).await?;
    Ok(id)
}

#[tauri::command]
pub async fn get_cloud_address(state: State<'_, AppState>) -> Result<String, String> {
    Ok(state.cloud_address.borrow().clone())
}

#[tauri::command]
pub async fn set_cloud_address(address: String, state: State<'_, AppState>) -> Result<(), String> {
    let address = address.trim().to_owned();
    if !address.is_empty() {
        let uri: tokio_tungstenite::tungstenite::http::Uri = address.parse().map_err(|_| "Invalid WebSocket address")?;
        if !matches!(uri.scheme_str(), Some("ws" | "wss")) || uri.host().is_none() || uri.authority().is_some_and(|a| a.as_str().contains('@')) {
            return Err("Enter a ws:// or wss:// address with a host".into());
        }
    }
    let existing = edge_config::Entity::find_by_id(ADDRESS_KEY).one(&state.db).await.map_err(|e| e.to_string())?;
    if let Some(row) = existing {
        let mut active: edge_config::ActiveModel = row.into();
        active.value = Set(Some(address.clone()));
        active.update(&state.db).await.map_err(|e| e.to_string())?;
    } else {
        edge_config::ActiveModel { key: Set(ADDRESS_KEY.into()), value: Set(Some(address.clone())) }
            .insert(&state.db).await.map_err(|e| e.to_string())?;
    }
    state.cloud_address.send_replace(address);
    Ok(())
}

pub async fn run(db: DatabaseConnection, chargers: ChargerConnections, mut address: watch::Receiver<String>, mut interval: watch::Receiver<u64>,
    holds: holds::HoldManager) {
    let mut delay = 1_u64;
    loop {
        let url = address.borrow_and_update().clone();
        if url.is_empty() {
            if address.changed().await.is_err() { return; }
            continue;
        }
        let connection = tokio::time::timeout(Duration::from_secs(15), connect_async(&url)).await;
        match connection {
            Ok(Ok((socket, _))) => {
                let edge_id = match edge_id(&db).await {
                    Ok(id) => id,
                    Err(error) => {
                        eprintln!("Cannot load edge ID: {error}");
                        continue;
                    }
                };
                delay = 1;
                let (mut sink, mut stream) = socket.split();
                let (results_tx, mut results_rx) = mpsc::channel::<Value>(32);
                let mut ticker = tokio::time::interval(Duration::from_secs(10));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut pending_snapshot: Option<(Value, Instant)> = None;
                let mut completion_tick = tokio::time::interval(Duration::from_secs(1));
                let mut tasks = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        _ = address.changed() => break,
                        _ = ticker.tick() => {
                            match publisher::snapshot(&db, &edge_id).await {
                                Ok(snapshot) => {
                                    let has_live_session = snapshot["chargers"].as_array().is_some_and(|chargers|
                                        chargers.iter().any(|charger| charger["connectors"].as_array().is_some_and(|connectors|
                                            connectors.iter().any(|connector| !connector["session"].is_null()))));
                                    ticker = tokio::time::interval(Duration::from_secs(if has_live_session { 1 } else { 10 }));
                                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                                    let should_send = pending_snapshot.as_ref().map_or(true, |(_, sent_at)| sent_at.elapsed() >= Duration::from_secs(10));
                                    if should_send {
                                        if sink.send(Message::Text(snapshot.to_string().into())).await.is_err() { break; }
                                        pending_snapshot = Some((snapshot, Instant::now()));
                                    }
                                }
                                Err(error) => eprintln!("Cloud snapshot failed: {error}"),
                            }
                        }
                        _ = completion_tick.tick() => {
                            if let Ok(Some(event)) = outbox::Entity::find()
                                .filter(outbox::Column::AckedAt.is_null())
                                .order_by_asc(outbox::Column::Seq)
                                .one(&db).await {
                                if event.r#type != "session.completed" && event.r#type != "balance.overshoot" {
                                    continue;
                                }
                                if let Ok(mut payload) = serde_json::from_str::<Value>(&event.payload) {
                                    payload["type"] = json!(event.r#type);
                                    if sink.send(Message::Text(payload.to_string().into())).await.is_err() { break; }
                                    let mut update: outbox::ActiveModel = event.into();
                                    update.sent_at = Set(Some(Utc::now().to_rfc3339()));
                                    let _ = update.update(&db).await;
                                }
                            }
                        }
                        message = stream.next() => match message {
                            Some(Ok(Message::Text(text))) => {
                                if let Ok(value) = serde_json::from_str::<Value>(&text) {
                                    if value["type"] == "edge.status.ack" {
                                        if pending_snapshot.as_ref().is_some_and(|(snapshot, _)| snapshot["snapshot_id"] == value["snapshot_id"]) {
                                            pending_snapshot = None;
                                        }
                                        continue;
                                    }
                                    if value["type"] == "session.completed.ack" {
                                        if let Some(session_id) = value["session_id"].as_str() {
                                            if let Ok(Some(event)) = outbox::Entity::find()
                                                .filter(outbox::Column::Type.eq("session.completed"))
                                                .filter(outbox::Column::Payload.contains(session_id))
                                                .filter(outbox::Column::AckedAt.is_null())
                                                .one(&db).await {
                                                let mut update: outbox::ActiveModel = event.into();
                                                update.acked_at = Set(Some(Utc::now().to_rfc3339()));
                                                let _ = update.update(&db).await;
                                            }
                                        }
                                        continue;
                                    }
                                    if value["type"] == "wallet.allocate" {
                                        #[derive(serde::Deserialize)]
                                        struct Allocation { request_id: String, wallet_id: String, allocation_id: String, currency: String, limit_minor: u64 }
                                        let result = match serde_json::from_value::<Allocation>(value) {
                                            Ok(a) => {
                                                let result = holds::grant(&db, &holds, a.wallet_id, a.allocation_id, a.currency, a.limit_minor).await;
                                                json!({"type":"wallet.allocation.result","request_id":a.request_id,"status":if result.is_ok() {"accepted"} else {"rejected"},"error":result.err()})
                                            }
                                            Err(e) => json!({"type":"message.error","error":e.to_string()}),
                                        };
                                        if sink.send(Message::Text(result.to_string().into())).await.is_err() { break; }
                                        continue;
                                    }
                                    if value["type"] == "charging.settlement.ack" {
                                        let result = match value["session_id"].as_str() {
                                            Some(id) if !id.is_empty() => holds.acknowledge(&db, id).await,
                                            _ => Err("session_id is required".into()),
                                        };
                                        if let Err(error) = result {
                                            let _ = sink.send(Message::Text(json!({"type":"message.error","error":error}).to_string().into())).await;
                                        }
                                        continue;
                                    }
                                }
                                match serde_json::from_str::<commands::CloudCommand>(&text) {
                                    Ok(command) => {
                                        let db = db.clone();
                                        let chargers = chargers.clone();
                                        let tx = results_tx.clone();
                                        let holds = holds.clone();
                                        tasks.spawn(async move {
                                            let result = commands::execute(&db, &chargers, &holds, command).await;
                                            let _ = tx.send(result).await;
                                        });
                                    }
                                    Err(error) => {
                                        let _ = sink.send(Message::Text(json!({"type":"message.error","error":error.to_string()}).to_string().into())).await;
                                    }
                                }
                            }
                            Some(Ok(Message::Ping(data))) => if sink.send(Message::Pong(data)).await.is_err() { break; },
                            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                            _ => {}
                        },
                        Some(result) = results_rx.recv() => {
                            if sink.send(Message::Text(result.to_string().into())).await.is_err() { break; }
                        }
                        Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                    }
                }
                // Let commands finish and persist their results even if the cloud disconnects.
                drop(results_rx);
                while tasks.join_next().await.is_some() {}
                let _ = sink.close().await;
            }
            _ => eprintln!("Cloud WebSocket connection failed"),
        }
        if address.has_changed().unwrap_or(false) { continue; }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {},
            _ = address.changed() => {},
        }
        delay = (delay * 2).min(30);
    }
}

pub(super) fn now() -> String { Utc::now().to_rfc3339() }
