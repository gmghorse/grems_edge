use crate::entities::{chargers, connectors, meter_values, session_budgets, sessions};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{json, Value};
use uuid::Uuid;

pub async fn snapshot(db: &DatabaseConnection, edge_id: &str) -> Result<Value, sea_orm::DbErr> {
    let chargers = chargers::Entity::find().all(db).await?;
    let connectors = connectors::Entity::find().all(db).await?;
    let sessions = sessions::Entity::find().filter(sessions::Column::EndedAt.is_null()).all(db).await?;
    let budgets = session_budgets::Entity::find().all(db).await?.into_iter()
        .map(|b| (b.hold_id.clone(), b)).collect::<std::collections::HashMap<_, _>>();
    let mut readings = std::collections::HashMap::new();
    let mut holds = std::collections::HashMap::new();
    for session in &sessions {
        if let Ok(Some(state)) = super::holds::load(db, &session.id).await {
            holds.insert(session.id.clone(), state);
        }
        if let Some(reading) = meter_values::Entity::find()
            .filter(meter_values::Column::SessionId.eq(&session.id))
            .order_by_desc(meter_values::Column::Id).one(db).await? {
            readings.insert(session.id.clone(), reading);
        }
    }
    let chargers = chargers.into_iter().map(|charger| {
        let ports = connectors.iter().filter(|c| c.charger_id == charger.id).map(|c| {
            let active = sessions.iter().find(|s| s.connector_id == c.id && s.ended_at.is_none());
            json!({"connector_number":c.connector_number,"status":c.status,"error_code":c.error_code,
                "session":active.map(|s| json!({"session_id":s.id,"command_id":s.command_id,
                    "status":s.status,"transaction_id":s.ocpp_transaction_id,"power_w":s.last_power_w,
                    "hold_id":s.hold_id,"currency":s.currency,"rate_minor_per_kwh":s.rate_snapshot_minor_per_kwh,
                    "budget_minor":holds.get(&s.id).map(|h| h.reserved_minor as f64)
                        .or_else(|| s.hold_id.as_ref().and_then(|h| budgets.get(h)).map(|b| b.budget_minor)),
                    "wallet_id":holds.get(&s.id).map(|h| &h.wallet_id),
                    "allocation_id":holds.get(&s.id).map(|h| &h.allocation_id),
                    "spent_minor":s.rate_snapshot_minor_per_kwh.map(|r| super::budget::cost_minor(s.energy_wh.or(s.last_energy_wh).unwrap_or_default(), r)),
                    "budget_status":s.hold_id.as_ref().and_then(|h| budgets.get(h)).and_then(|b| b.status.clone()),
                    "energy_wh":s.energy_wh.or(s.last_energy_wh),"measured_at":s.last_reading_at,
                    "current_a":readings.get(&s.id).and_then(|r| r.current_a),
                    "voltage_v":readings.get(&s.id).and_then(|r| r.voltage_v),
                    "soc_percent":readings.get(&s.id).and_then(|r| r.soc_percent)}))})
        }).collect::<Vec<_>>();
        json!({"charger_id":charger.id,"ocpp_identity":charger.ocpp_identity,"online":charger.is_online != 0,"connectors":ports})
    }).collect::<Vec<_>>();
    Ok(json!({"type":"edge.status","snapshot_id":Uuid::now_v7().to_string(),"edge_id":edge_id,"timestamp":super::now(),
        "chargers":chargers}))
}
