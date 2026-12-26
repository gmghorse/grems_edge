use crate::{entities::{connectors, inbound_commands, pending_starts, session_budgets, sessions}, server::outbound::ChargerConnections};
use super::holds::HoldManager;
use chrono::{Duration, Utc};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, TransactionTrait};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

// Serialize the check and reservation across cloud start requests.
static START_RESERVATION: Mutex<()> = Mutex::const_new(());

#[derive(Deserialize)]
#[serde(tag = "type")]
pub enum CloudCommand {
    #[serde(rename = "charging.start")]
    Start { command_id: String, charger_id: String, connector_number: i64, id_tag: String,
        wallet_id: String, allocation_id: String, currency: String, rate_minor_per_kwh: u64 },
    #[serde(rename = "charging.stop")]
    Stop { command_id: String, session_id: String },
}

impl CloudCommand {
    fn id(&self) -> &str {
        match self { Self::Start { command_id, .. } | Self::Stop { command_id, .. } => command_id }
    }
    fn kind(&self) -> &'static str {
        match self { Self::Start { .. } => "charging.start", Self::Stop { .. } => "charging.stop" }
    }
    fn payload(&self) -> Value {
        match self {
            Self::Start { charger_id, connector_number, id_tag, wallet_id, allocation_id, currency, rate_minor_per_kwh, .. } => json!({"charger_id":charger_id,"connector_number":connector_number,"id_tag":id_tag,
                "wallet_id":wallet_id,"allocation_id":allocation_id,"currency":currency,"rate_minor_per_kwh":rate_minor_per_kwh}),
            Self::Stop { session_id, .. } => json!({"session_id":session_id}),
        }
    }
}

pub async fn execute(db: &DatabaseConnection, chargers: &ChargerConnections, holds: &HoldManager, command: CloudCommand) -> Value {
    let id = command.id().to_owned();
    let payload = command.payload().to_string();
    match process(db, chargers, holds, command, &id, &payload).await {
        Ok(value) => value,
        Err(error) => json!({"type":"command.result","command_id":id,"status":"rejected","error":error}),
    }
}

async fn process(db: &DatabaseConnection, chargers: &ChargerConnections, holds: &HoldManager, command: CloudCommand, id: &str, payload: &str) -> Result<Value, String> {
    if id.trim().is_empty() { return Err("command_id is required".into()); }
    if let Some(existing) = inbound_commands::Entity::find_by_id(id).one(db).await.map_err(|e| e.to_string())? {
        if existing.r#type != command.kind() || existing.payload != payload { return Err("Command ID already used for another request".into()); }
        return existing.result.map(|r| serde_json::from_str(&r).map_err(|e| e.to_string())).unwrap_or_else(|| Ok(json!({"type":"command.result","command_id":id,"status":"unknown","error":"Previous request did not finish; inspect session state"})));
    }
    let row = inbound_commands::ActiveModel { id: Set(id.into()), r#type: Set(command.kind().into()), payload: Set(payload.into()),
        status: Set("received".into()), result: Set(None), expires_at: Set(None), received_at: Set(super::now()), finished_at: Set(None) };
    let mut row: inbound_commands::ActiveModel = row.insert(db).await.map_err(|e| e.to_string())?.into();
    let outcome: Result<Value, String> = async {
        match command {
            CloudCommand::Start { charger_id, connector_number, id_tag, wallet_id, allocation_id, currency, rate_minor_per_kwh, .. } => {
                let reservation = START_RESERVATION.lock().await;
                let session_id = uuid::Uuid::now_v7().to_string();
                if connector_number <= 0 || id_tag.is_empty() || id_tag.len() > 20
                    || rate_minor_per_kwh == 0 || rate_minor_per_kwh > 9_000_000_000_000
                    || currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_uppercase()) {
                    return Err("Invalid start request or charging budget".into());
                }
                if sessions::Entity::find_by_id(&session_id).one(db).await.map_err(|e| e.to_string())?.is_some() { return Err("Session ID already exists".into()); }
                let connector = connectors::Entity::find().filter(connectors::Column::ChargerId.eq(&charger_id))
                    .filter(connectors::Column::ConnectorNumber.eq(connector_number)).one(db).await.map_err(|e| e.to_string())?.ok_or("Unknown connector")?;
                if sessions::Entity::find().filter(sessions::Column::ConnectorId.eq(&connector.id)).filter(sessions::Column::EndedAt.is_null()).one(db).await.map_err(|e| e.to_string())?.is_some() { return Err("Connector already has an active session".into()); }
                if pending_starts::Entity::find().filter(pending_starts::Column::ConnectorId.eq(&connector.id)).one(db).await.map_err(|e| e.to_string())?.is_some() {
                    return Err("Connector has a pending start".into());
                }
                let transaction = db.begin().await.map_err(|e| e.to_string())?;
                pending_starts::ActiveModel { id_tag: Set(id_tag.clone()), session_id: Set(session_id.clone()), connector_id: Set(connector.id),
                    expires_at: Set((Utc::now() + Duration::minutes(2)).to_rfc3339()) }.insert(&transaction).await.map_err(|e| e.to_string())?;
                transaction.commit().await.map_err(|e| e.to_string())?;
                let state = match holds.reserve(db, &session_id, &wallet_id, &allocation_id, rate_minor_per_kwh, &currency).await {
                    Ok(state) => state,
                    Err(error) => {
                        let _ = pending_starts::Entity::delete_by_id(&id_tag).exec(db).await;
                        return Err(error);
                    }
                };
                let hold_id = session_id.clone();
                session_budgets::ActiveModel { hold_id: Set(hold_id.clone()), budget_minor: Set(state.reserved_minor as f64),
                    spent_minor: Set(0.0), currency: Set(Some(state.currency)), status: Set(Some("reserved".into())),
                    updated_at: Set(Some(super::now())) }.insert(db).await.map_err(|e| e.to_string())?;
                drop(reservation);
                let mut response = chargers.remote_start(&charger_id, connector_number, &id_tag).await;
                if let Ok(value) = response.as_mut() {
                    value["session_id"] = json!(session_id);
                }
                if !response.as_ref().is_ok_and(|r| r["status"] == "Accepted") {
                    let _ = pending_starts::Entity::delete_by_id(id_tag).exec(db).await;
                    if let Some(budget) = session_budgets::Entity::find_by_id(hold_id).one(db).await.map_err(|e| e.to_string())? {
                        let mut active: session_budgets::ActiveModel = budget.into();
                        active.status = Set(Some("released".into()));
                        active.updated_at = Set(Some(super::now()));
                        active.update(db).await.map_err(|e| e.to_string())?;
                    }
                    let _ = holds.release(db, &session_id).await;
                }
                response
            }
            CloudCommand::Stop { session_id, .. } => {
                let session = sessions::Entity::find_by_id(session_id).one(db).await.map_err(|e| e.to_string())?.ok_or("Unknown session")?;
                if session.ended_at.is_some() { return Err("Session has already ended".into()); }
                let transaction = session.ocpp_transaction_id.ok_or("Session has no OCPP transaction")?;
                let connector = connectors::Entity::find_by_id(session.connector_id).one(db).await.map_err(|e| e.to_string())?.ok_or("Unknown connector")?;
                chargers.remote_stop(&connector.charger_id, transaction).await
            }
        }
    }.await;
    let result = match outcome {
        Ok(response) if response["status"] == "Accepted" => json!({"type":"command.result","command_id":id,"status":"accepted","session_id":response["session_id"]}),
        Ok(response) => json!({"type":"command.result","command_id":id,"status":"rejected","response":response}),
        Err(error) => json!({"type":"command.result","command_id":id,"status":"unknown","error":error}),
    };
    row.status = Set(result["status"].as_str().unwrap_or("unknown").into());
    row.result = Set(Some(result.to_string()));
    row.finished_at = Set(Some(super::now()));
    row.update(db).await.map_err(|e| e.to_string())?;
    Ok(result)
}
