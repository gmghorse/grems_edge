use crate::{entities::{chargers, connectors, pending_starts, session_budgets, sessions}, server::outbound::ChargerConnections};
use chrono::{DateTime, Utc};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use std::{collections::HashMap, time::Duration};
use super::holds::{self, HoldManager};

pub fn cost_minor(energy_wh: i64, rate: f64) -> f64 {
    (energy_wh.max(0) as f64 * rate / 1000.0).ceil()
}

pub async fn run(db: DatabaseConnection, connections: ChargerConnections, manager: HoldManager) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_attempt = HashMap::<String, std::time::Instant>::new();
    loop {
        tick.tick().await;
        if let Err(error) = recover_settlements(&db).await {
            eprintln!("Settlement recovery: {error}");
        }
        if let Err(error) = release_expired_pending_starts(&db).await {
            eprintln!("Pending start cleanup: {error}");
        }
        if let Err(error) = check(&db, &connections, &manager, &mut last_attempt).await {
            eprintln!("Budget monitor: {error}");
        }
    }
}

async fn release_expired_pending_starts(db: &DatabaseConnection) -> Result<(), String> {
    let now = Utc::now();
    let pending = pending_starts::Entity::find().all(db).await.map_err(|e| e.to_string())?;
    for start in pending {
        let expired = DateTime::parse_from_rfc3339(&start.expires_at)
            .map(|expires_at| expires_at <= now)
            .unwrap_or(true);
        if !expired {
            continue;
        }
        if let Some(budget) = session_budgets::Entity::find_by_id(&start.session_id).one(db).await.map_err(|e| e.to_string())? {
            if budget.status.as_deref() == Some("reserved") {
                let mut update: session_budgets::ActiveModel = budget.into();
                update.status = Set(Some("released".into()));
                update.updated_at = Set(Some(now.to_rfc3339()));
                update.update(db).await.map_err(|e| e.to_string())?;
            }
        }
        HoldManager::default().release(db, &start.session_id).await?;
        pending_starts::Entity::delete_by_id(start.id_tag).exec(db).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn recover_settlements(db: &DatabaseConnection) -> Result<(), String> {
    let rows = sessions::Entity::find().filter(sessions::Column::EndedAt.is_not_null())
        .filter(sessions::Column::HoldId.is_not_null()).all(db).await.map_err(|e| e.to_string())?;
    for session in rows {
        let Some(hold) = session.hold_id else { continue };
        if let Some(state) = holds::load(db, &session.id).await? {
            if !state.settled {
                if let Some(rate) = session.rate_snapshot_minor_per_kwh {
                    finalize(db, &hold, session.energy_wh.unwrap_or_default(), rate).await.map_err(|e| e.to_string())?;
                }
            }
        }
    }
    Ok(())
}

async fn check(db: &DatabaseConnection, connections: &ChargerConnections, manager: &HoldManager, last_attempt: &mut HashMap<String, std::time::Instant>) -> Result<(), sea_orm::DbErr> {
    let active = sessions::Entity::find().filter(sessions::Column::EndedAt.is_null())
        .filter(sessions::Column::HoldId.is_not_null()).all(db).await?;
    last_attempt.retain(|id, _| active.iter().any(|s| &s.id == id));
    for session in active {
        let (Some(hold), Some(rate), Some(transaction)) = (session.hold_id.clone(), session.rate_snapshot_minor_per_kwh, session.ocpp_transaction_id) else { continue };
        let Some(budget) = session_budgets::Entity::find_by_id(&hold).one(db).await? else { continue };
        let spent = cost_minor(session.energy_wh.or(session.last_energy_wh).unwrap_or_default(), rate);
        let mut limit = budget.budget_minor;
        if let Ok(Some(state)) = holds::load(db, &session.id).await {
            limit = state.reserved_minor as f64;
            match manager.extend(db, &session.id, spent as u64).await {
                Ok(Some(state)) => limit = state.reserved_minor as f64,
                Ok(None) => {},
                Err(error) => eprintln!("Local hold extension failed: {error}"),
            }
        }
        let Some(connector) = connectors::Entity::find_by_id(&session.connector_id).one(db).await? else { continue };
        let Some(charger) = chargers::Entity::find_by_id(&connector.charger_id).one(db).await? else { continue };
        let watts = (connector.allowed_power_kw.unwrap_or_default() * 1000.0)
            .max(session.last_power_w.unwrap_or_default() as f64).max(0.0);
        let reserve = (watts * (charger.stop_latency_ms.max(0) as f64 / 1000.0 + 31.0) * rate / 3_600_000.0).ceil();
        let stale = session.last_reading_at.as_deref()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map_or(true, |t| (Utc::now() - t.with_timezone(&Utc)).num_seconds() > 30);
        let stop = spent + reserve >= limit || stale;
        let already_requested = budget.status.as_deref() == Some("stop_requested");
        let mut update: session_budgets::ActiveModel = budget.into();
        update.budget_minor = Set(limit);
        update.spent_minor = Set(spent);
        update.updated_at = Set(Some(Utc::now().to_rfc3339()));
        if stop || already_requested { update.status = Set(Some("stop_requested".into())); }
        update.update(db).await?;
        if (stop || already_requested) && last_attempt.get(&session.id).is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
            last_attempt.insert(session.id.clone(), std::time::Instant::now());
            let connections = connections.clone();
            tokio::spawn(async move {
                match connections.remote_stop(&charger.id, transaction).await {
                    Ok(response) if response["status"] == "Accepted" => {},
                    Ok(response) => eprintln!("Budget stop declined for {}: {response}", session.id),
                    Err(error) => eprintln!("Budget stop uncertain for {}: {error}", session.id),
                }
            });
        }
    }
    Ok(())
}

pub async fn finalize(db: &DatabaseConnection, hold: &str, energy_wh: i64, rate: f64) -> Result<(), sea_orm::DbErr> {
    if let Some(budget) = session_budgets::Entity::find_by_id(hold).one(db).await? {
        let spent = cost_minor(energy_wh, rate);
        if let Err(error) = HoldManager::default().settle(db, hold, spent as u64).await {
            return Err(sea_orm::DbErr::Custom(error));
        }
        let mut update: session_budgets::ActiveModel = budget.into();
        update.spent_minor = Set(spent);
        update.status = Set(Some("completed".into()));
        update.updated_at = Set(Some(Utc::now().to_rfc3339()));
        update.update(db).await?;
    }
    Ok(())
}
