use super::common::{db_error, CallError};
use crate::entities::{chargers, connectors, credentials, edge_config, ocpp_transactions, outbox, pending_starts, session_budgets, sessions};
use chrono::{DateTime, NaiveDate, Utc};
use rust_ocpp::v1_6::messages;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
};
use serde_json::{json, Value};
use uuid::Uuid;

pub(super) async fn is_credential_valid(
    db: &DatabaseConnection,
    id_tag: &str,
) -> Result<bool, CallError> {
    let rows = credentials::Entity::find()
        .all(db)
        .await
        .map_err(db_error)?;
    let now = Utc::now();
    Ok(rows.into_iter().any(|credential| {
        if !credential.id_tag.eq_ignore_ascii_case(id_tag)
            || !credential.status.eq_ignore_ascii_case("Active")
            || credential.revoked_at.is_some()
        {
            return false;
        }
        credential.expires_at.as_deref().map_or(true, |expiry| {
            if let Ok(timestamp) = DateTime::parse_from_rfc3339(expiry) {
                timestamp > now
            } else if let Ok(date) = NaiveDate::parse_from_str(expiry, "%Y-%m-%d") {
                date >= now.date_naive()
            } else {
                false
            }
        })
    }))
}

pub(super) async fn is_pending_credential(
    db: &DatabaseConnection,
    charger_id: &str,
    id_tag: &str,
) -> Result<bool, CallError> {
    let Some(pending) = pending_starts::Entity::find_by_id(id_tag)
        .one(db).await.map_err(db_error)? else { return Ok(false); };
    if !DateTime::parse_from_rfc3339(&pending.expires_at).is_ok_and(|expiry| expiry > Utc::now()) {
        return Ok(false);
    }
    Ok(connectors::Entity::find_by_id(pending.connector_id).one(db).await.map_err(db_error)?
        .is_some_and(|connector| connector.charger_id == charger_id))
}
pub(super) async fn update_status(
    db: &DatabaseConnection,
    charger_id: &str,
    request: messages::status_notification::StatusNotificationRequest,
) -> Result<(), CallError> {
    let now = request
        .timestamp
        .map(|value| value.to_rfc3339())
        .unwrap_or_else(|| Utc::now().to_rfc3339());
    if request.connector_id == 0 {
        return Ok(());
    }
    let status = serde_json::to_value(request.status)
        .unwrap_or(Value::Null)
        .as_str()
        .unwrap_or("Unavailable")
        .to_owned();
    let error = serde_json::to_value(request.error_code)
        .unwrap_or(Value::Null)
        .as_str()
        .unwrap_or("NoError")
        .to_owned();
    let connector_number = request.connector_id as i64;
    let existing_connector = connectors::Entity::find()
        .filter(connectors::Column::ChargerId.eq(charger_id))
        .filter(connectors::Column::ConnectorNumber.eq(connector_number))
        .one(db)
        .await
        .map_err(db_error)?;
    if existing_connector.is_none() {
        connectors::ActiveModel {
            id: Set(Uuid::now_v7().to_string()),
            charger_id: Set(charger_id.to_owned()),
            connector_number: Set(connector_number),
            connector_type: Set("[]".to_owned()),
            power_kw: Set(Some(0.0)),
            allowed_power_kw: Set(Some(22.0)),
            status: Set(status.clone()),
            error_code: Set(if error == "NoError" {
                None
            } else {
                Some(error.clone())
            }),
            status_updated_at: Set(Some(now.clone())),
        }
        .insert(db)
        .await
        .map_err(db_error)?;
        if let Some(model) = chargers::Entity::find_by_id(charger_id.to_owned())
            .one(db)
            .await
            .map_err(db_error)?
        {
            if connector_number > model.connector_count {
                let mut charger: chargers::ActiveModel = model.into();
                charger.connector_count = Set(connector_number);
                charger.updated_at = Set(now.clone());
                charger.update(db).await.map_err(db_error)?;
            }
        }
    }
    connectors::Entity::update_many()
        .col_expr(
            connectors::Column::Status,
            sea_orm::sea_query::Expr::value(status.clone()),
        )
        .col_expr(
            connectors::Column::ErrorCode,
            sea_orm::sea_query::Expr::value(if error == "NoError" {
                None::<String>
            } else {
                Some(error)
            }),
        )
        .col_expr(
            connectors::Column::StatusUpdatedAt,
            sea_orm::sea_query::Expr::value(now.clone()),
        )
        .filter(connectors::Column::ChargerId.eq(charger_id))
        .filter(connectors::Column::ConnectorNumber.eq(connector_number))
        .exec(db)
        .await
        .map_err(db_error)?;
    // Connector status alone does not establish the final meter reading.
    // Keep the session open until StopTransaction supplies it.
    Ok(())
}

pub(super) async fn end_active_sessions_for_charger(
    db: &DatabaseConnection,
    charger_id: &str,
    ended_at: &str,
    stop_reason: &str,
) -> Result<(), CallError> {
    let connector_ids = connectors::Entity::find()
        .filter(connectors::Column::ChargerId.eq(charger_id))
        .all(db)
        .await
        .map_err(db_error)?
        .into_iter()
        .map(|connector| connector.id)
        .collect::<Vec<_>>();
    end_active_sessions_for_connectors(db, connector_ids, ended_at, stop_reason).await
}

pub(super) async fn end_active_sessions_for_connectors(
    db: &DatabaseConnection,
    connector_ids: Vec<String>,
    ended_at: &str,
    stop_reason: &str,
) -> Result<(), CallError> {
    if connector_ids.is_empty() {
        return Ok(());
    }
    let active_sessions = sessions::Entity::find()
        .filter(sessions::Column::ConnectorId.is_in(connector_ids))
        .filter(sessions::Column::EndedAt.is_null())
        .all(db)
        .await
        .map_err(db_error)?;
    for session in active_sessions {
        let mut active: sessions::ActiveModel = session.into();
        active.status = Set("Completed".into());
        active.ended_at = Set(Some(ended_at.to_owned()));
        active.stop_reason = Set(Some(stop_reason.to_owned()));
        active.updated_at = Set(ended_at.to_owned());
        active.update(db).await.map_err(db_error)?;
    }
    Ok(())
}

pub(super) async fn start_transaction(
    db: &DatabaseConnection,
    charger_id: &str,
    request: messages::start_transaction::StartTransactionRequest,
) -> Result<Value, CallError> {
    let connector = connectors::Entity::find()
        .filter(connectors::Column::ChargerId.eq(charger_id))
        .filter(connectors::Column::ConnectorNumber.eq(request.connector_id as i64))
        .one(db)
        .await
        .map_err(db_error)?;
    let Some(connector) = connector else {
        return Ok(json!({"transactionId":0,"idTagInfo":{"status":"Invalid"}}));
    };
    let pending = pending_starts::Entity::find_by_id(&request.id_tag)
        .one(db).await.map_err(db_error)?
        .filter(|p| p.connector_id == connector.id &&
            DateTime::parse_from_rfc3339(&p.expires_at).is_ok_and(|expiry| expiry > Utc::now()));
    if pending.is_none() && !is_credential_valid(db, &request.id_tag).await? {
        return Ok(json!({"transactionId":0,"idTagInfo":{"status":"Invalid"}}));
    }
    let now = request.timestamp.to_rfc3339();
    let session_id = pending.as_ref().map(|p| p.session_id.clone()).unwrap_or_else(|| Uuid::now_v7().to_string());
    let cloud_command = if pending.is_some() {
        crate::entities::inbound_commands::Entity::find().all(db).await.map_err(db_error)?
            .into_iter().find(|row| row.r#type == "charging.start" &&
                serde_json::from_str::<Value>(&row.payload).ok().is_some_and(|p| p["session_id"] == session_id))
    } else { None };
    let budget_data = cloud_command.as_ref().and_then(|row| serde_json::from_str::<Value>(&row.payload).ok());
    let hold_id = if pending.is_some() {
        crate::sync::holds::load(db, &session_id).await
            .map_err(|error| ("InternalError".into(), error, json!({})))?
            .map(|state| state.session_id)
    } else { None };
    let mut rate = budget_data.as_ref().and_then(|p| p["rate_minor_per_kwh"].as_u64()).map(|n| n as f64);
    let mut currency = budget_data.as_ref().and_then(|p| p["currency"].as_str()).map(str::to_owned);
    if pending.is_none() {
        let local_price = edge_config::Entity::find_by_id("price_minor_per_kwh").one(db).await.map_err(db_error)?
            .and_then(|row| row.value).and_then(|value| value.parse::<u64>().ok()).filter(|n| *n > 0);
        rate = local_price.map(|n| n as f64);
        currency = local_price.map(|_| "NGN".to_owned());
    }
    if pending.is_some() && (hold_id.is_none() || rate.is_none() || currency.is_none()) {
        return Ok(json!({"transactionId":0,"idTagInfo":{"status":"Invalid"}}));
    }
    let command_id = cloud_command.map(|row| row.id);
    let session = sessions::ActiveModel {
        id: Set(session_id.clone()),
        connector_id: Set(connector.id.clone()),
        origin: Set(if pending.is_some() { "cloud" } else { "charger" }.into()),
        billable: Set(1),
        hold_id: Set(hold_id.clone()),
        command_id: Set(command_id),
        id_tag: Set(Some(request.id_tag.clone())),
        ocpp_transaction_id: Set(None),
        status: Set("Charging".into()),
        tariff_id: Set(None),
        rate_snapshot_minor_per_kwh: Set(rate),
        currency: Set(currency),
        meter_start_wh: Set(Some(request.meter_start as i64)),
        meter_stop_wh: Set(None),
        energy_wh: Set(Some(0)),
        last_energy_wh: Set(Some(0)),
        last_power_w: Set(None),
        last_reading_at: Set(Some(now.clone())),
        started_at: Set(Some(now.clone())),
        ended_at: Set(None),
        stop_reason: Set(None),
        overshoot_wh: Set(0),
        created_at: Set(now.clone()),
        updated_at: Set(now.clone()),
    };
    session.insert(db).await.map_err(db_error)?;
    if let Some(hold) = hold_id {
        if let Some(budget) = session_budgets::Entity::find_by_id(hold).one(db).await.map_err(db_error)? {
            let mut budget: session_budgets::ActiveModel = budget.into();
            budget.status = Set(Some("active".into()));
            budget.updated_at = Set(Some(now.clone()));
            budget.update(db).await.map_err(db_error)?;
        }
    }
    if pending.is_some() {
        pending_starts::Entity::delete_by_id(request.id_tag).exec(db).await.map_err(db_error)?;
    }
    let tx = ocpp_transactions::ActiveModel {
        transaction_id: Default::default(),
        session_id: Set(session_id.clone()),
    }
    .insert(db)
    .await
    .map_err(db_error)?;
    let mut active: sessions::ActiveModel = sessions::Entity::find_by_id(session_id)
        .one(db)
        .await
        .map_err(db_error)?
        .ok_or_else(|| {
            (
                "InternalError".into(),
                "Created session could not be reloaded".into(),
                json!({}),
            )
        })?
        .into();
    active.ocpp_transaction_id = Set(Some(tx.transaction_id));
    active.update(db).await.map_err(db_error)?;
    connectors::Entity::update_many()
        .col_expr(
            connectors::Column::Status,
            sea_orm::sea_query::Expr::value("Charging".to_owned()),
        )
        .col_expr(
            connectors::Column::StatusUpdatedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .filter(connectors::Column::Id.eq(connector.id))
        .exec(db)
        .await
        .map_err(db_error)?;
    Ok(json!({"transactionId":tx.transaction_id,"idTagInfo":{"status":"Accepted"}}))
}

pub(super) async fn stop_transaction(
    db: &DatabaseConnection,
    charger_id: &str,
    request: messages::stop_transaction::StopTransactionRequest,
) -> Result<(), CallError> {
    let tx = ocpp_transactions::Entity::find_by_id(request.transaction_id as i64)
        .one(db)
        .await
        .map_err(db_error)?;
    let Some(tx) = tx else {
        return Ok(());
    };
    let session = sessions::Entity::find_by_id(tx.session_id)
        .one(db)
        .await
        .map_err(db_error)?;
    let Some(session) = session else {
        return Ok(());
    };
    if !connectors::Entity::find_by_id(&session.connector_id).one(db).await.map_err(db_error)?
        .is_some_and(|connector| connector.charger_id == charger_id) || session.ended_at.is_some() {
        return Ok(());
    }
    let connector_id = session.connector_id.clone();
    let session_id = session.id.clone();
    let hold = session.hold_id.clone();
    let rate = session.rate_snapshot_minor_per_kwh;
    let hold_details = if let Some(hold_id) = hold.as_deref() {
        crate::sync::holds::load(db, hold_id).await.map_err(db_error)?.map(|state| (state.wallet_id, state.allocation_id))
    } else {
        None
    };
    let mut active: sessions::ActiveModel = session.into();
    let ended = request.timestamp.to_rfc3339();
    let start = active.meter_start_wh.clone().unwrap().unwrap_or_default();
    let stop_reason = request.reason.map(|r| {
        serde_json::to_value(r).unwrap_or(Value::Null).as_str().unwrap_or("Other").to_owned()
    });
    active.status = Set("Completed".into());
    active.meter_stop_wh = Set(Some(request.meter_stop as i64));
    let final_energy = (request.meter_stop as i64 - start).max(0);
    active.energy_wh = Set(Some(final_energy));
    active.ended_at = Set(Some(ended.clone()));
    active.stop_reason = Set(stop_reason.clone());
    active.updated_at = Set(ended.clone());
    active.update(db).await.map_err(db_error)?;
    if let (Some(hold), Some(rate)) = (hold, rate) {
        crate::sync::budget::finalize(db, &hold, final_energy, rate).await.map_err(db_error)?;
    }
    let completed_payload = json!({
        "session_id": session_id,
        "wallet_id": hold_details.as_ref().map(|details| &details.0),
        "allocation_id": hold_details.as_ref().map(|details| &details.1),
        "status": "Completed",
        "energy_wh": final_energy,
        "currency": active.currency.clone().unwrap_or(None),
        "rate_minor_per_kwh": rate,
        "spent_minor": rate.map(|rate| crate::sync::budget::cost_minor(final_energy, rate)),
        "ended_at": ended.clone(),
        "stop_reason": stop_reason
    }).to_string();
    outbox::ActiveModel {
        seq: Default::default(),
        event_id: Set(uuid::Uuid::now_v7().to_string()),
        r#type: Set("session.completed".into()),
        payload: Set(completed_payload),
        created_at: Set(Utc::now().to_rfc3339()),
        sent_at: Set(None),
        acked_at: Set(None),
    }.insert(db).await.map_err(db_error)?;
    connectors::Entity::update_many()
        .col_expr(
            connectors::Column::Status,
            sea_orm::sea_query::Expr::value("Available".to_owned()),
        )
        .col_expr(
            connectors::Column::StatusUpdatedAt,
            sea_orm::sea_query::Expr::value(ended),
        )
        .filter(connectors::Column::Id.eq(connector_id))
        .exec(db)
        .await
        .map_err(db_error)?;
    Ok(())
}
