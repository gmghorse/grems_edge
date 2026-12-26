use crate::entities::{edge_config, sessions};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection, EntityTrait, ColumnTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, MutexGuard};

static WALLET_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Clone, Serialize, Deserialize)]
pub struct Wallet {
    pub wallet_id: String,
    pub allocation_id: String,
    pub currency: String,
    pub limit_minor: u64,
    pub settled_minor: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HoldState {
    pub session_id: String,
    pub wallet_id: String,
    pub allocation_id: String,
    pub rate_minor_per_kwh: u64,
    pub currency: String,
    pub reserved_minor: u64,
    pub settled: bool,
    #[serde(default)]
    pub acknowledged: bool,
}

#[derive(Clone, Default)]
pub struct HoldManager;

impl HoldManager {
    pub async fn lock(&self) -> MutexGuard<'static, ()> { WALLET_LOCK.lock().await }

    pub async fn reserve(&self, db: &DatabaseConnection, session_id: &str, wallet_id: &str, allocation_id: &str, rate: u64, currency: &str) -> Result<HoldState, String> {
        let _lock = self.lock().await;
        if load(db, session_id).await?.is_some() { return Err("Session hold already exists".into()); }
        let wallet = load_wallet(db, wallet_id, allocation_id).await?.ok_or("Wallet allocation not found")?;
        if wallet.currency != currency || rate == 0 { return Err("Invalid wallet currency or rate".into()); }
        let available = available(db, &wallet).await?;
        if available < rate { return Err("Insufficient allocated funds for 1 kWh".into()); }
        let state = HoldState { session_id: session_id.into(), wallet_id: wallet_id.into(),
            allocation_id: allocation_id.into(), rate_minor_per_kwh: rate, currency: currency.into(),
            reserved_minor: rate, settled: false, acknowledged: false };
        save(db, &state).await?;
        Ok(state)
    }

    pub async fn extend(&self, db: &DatabaseConnection, session_id: &str, spent_minor: u64) -> Result<Option<HoldState>, String> {
        let _lock = self.lock().await;
        let Some(mut state) = load(db, session_id).await? else { return Ok(None) };
        if state.settled || (spent_minor as u128) * 5 < (state.reserved_minor as u128) * 4 {
            return Ok(Some(state));
        }
        let wallet = load_wallet(db, &state.wallet_id, &state.allocation_id).await?.ok_or("Wallet allocation missing")?;
        let free = available(db, &wallet).await?;
        let increase = state.rate_minor_per_kwh.min(free);
        state.reserved_minor = state.reserved_minor.checked_add(increase).ok_or("Budget overflow")?;
        save(db, &state).await?;
        Ok(Some(state))
    }

    pub async fn settle(&self, db: &DatabaseConnection, session_id: &str, spent_minor: u64) -> Result<(), String> {
        let _lock = self.lock().await;
        let Some(mut state) = load(db, session_id).await? else { return Ok(()) };
        if state.settled { return Ok(()); }
        let mut wallet = load_wallet(db, &state.wallet_id, &state.allocation_id).await?.ok_or("Wallet allocation missing")?;
        wallet.settled_minor = wallet.settled_minor.checked_add(spent_minor).ok_or("Wallet overflow")?;
        // Store the wallet and session together so a restart cannot release funds twice.
        state.settled = true;
        use sea_orm::TransactionTrait;
        let tx = db.begin().await.map_err(|e| e.to_string())?;
        put(&tx, wallet_key(&state.wallet_id, &state.allocation_id), &wallet).await?;
        put(&tx, format!("rolling_hold:{session_id}"), &state).await?;
        tx.commit().await.map_err(|e| e.to_string())
    }

    pub async fn release(&self, db: &DatabaseConnection, session_id: &str) -> Result<(), String> {
        let _lock = self.lock().await;
        if let Some(mut state) = load(db, session_id).await? {
            state.settled = true;
            save(db, &state).await?;
        }
        Ok(())
    }

    pub async fn acknowledge(&self, db: &DatabaseConnection, session_id: &str) -> Result<(), String> {
        let _lock = self.lock().await;
        let mut state = load(db, session_id).await?.ok_or("Unknown session hold")?;
        if !state.settled { return Err("Session has not settled".into()); }
        state.acknowledged = true;
        save(db, &state).await
    }
}

pub async fn unsettled_notifications(db: &DatabaseConnection) -> Result<Vec<HoldState>, String> {
    let rows = edge_config::Entity::find().filter(edge_config::Column::Key.starts_with("rolling_hold:"))
        .all(db).await.map_err(|e| e.to_string())?;
    let mut pending = Vec::new();
    for row in rows {
        let state: HoldState = serde_json::from_str(row.value.as_deref().ok_or("Invalid hold")?).map_err(|e| e.to_string())?;
        if state.settled && !state.acknowledged { pending.push(state); }
    }
    Ok(pending)
}

fn wallet_key(wallet: &str, allocation: &str) -> String {
    format!("wallet_allocation:{}:{}:{}", wallet.len(), wallet, allocation)
}

async fn put<C: sea_orm::ConnectionTrait, T: Serialize>(db: &C, key: String, value: &T) -> Result<(), String> {
    let value = serde_json::to_string(value).map_err(|e| e.to_string())?;
    if let Some(row) = edge_config::Entity::find_by_id(&key).one(db).await.map_err(|e| e.to_string())? {
        let mut active: edge_config::ActiveModel = row.into();
        active.value = Set(Some(value));
        active.update(db).await.map_err(|e| e.to_string())?;
    } else {
        edge_config::ActiveModel { key: Set(key), value: Set(Some(value)) }.insert(db).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub async fn load_wallet(db: &DatabaseConnection, wallet: &str, allocation: &str) -> Result<Option<Wallet>, String> {
    let row = edge_config::Entity::find_by_id(wallet_key(wallet, allocation)).one(db).await.map_err(|e| e.to_string())?;
    row.and_then(|r| r.value).map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()
}

pub async fn wallet_snapshots(db: &DatabaseConnection) -> Result<Vec<serde_json::Value>, String> {
    let _lock = WALLET_LOCK.lock().await;
    let rows = edge_config::Entity::find().filter(edge_config::Column::Key.starts_with("wallet_allocation:"))
        .all(db).await.map_err(|e| e.to_string())?;
    let mut result = Vec::new();
    let sessions = sessions::Entity::find().filter(sessions::Column::EndedAt.is_null()).all(db).await.map_err(|e| e.to_string())?;
    for row in rows {
        let wallet: Wallet = serde_json::from_str(row.value.as_deref().ok_or("Invalid wallet")?).map_err(|e| e.to_string())?;
        let free = available(db, &wallet).await?;
        let mut live_spent = 0_u64;
        let mut unused_reserved = 0_u64;
        for session in &sessions {
            if let Some(hold) = load(db, &session.id).await? {
                if !hold.settled && hold.wallet_id == wallet.wallet_id && hold.allocation_id == wallet.allocation_id {
                    if let Some(rate) = session.rate_snapshot_minor_per_kwh {
                        let spent = super::budget::cost_minor(
                            session.energy_wh.or(session.last_energy_wh).unwrap_or_default(), rate) as u64;
                        live_spent = live_spent.saturating_add(spent);
                        unused_reserved = unused_reserved.saturating_add(hold.reserved_minor.saturating_sub(spent));
                    }
                }
            }
        }
        result.push(serde_json::json!({"wallet_id":wallet.wallet_id,"allocation_id":wallet.allocation_id,
            "currency":wallet.currency,"limit_minor":wallet.limit_minor,"settled_minor":wallet.settled_minor,
            "live_spent_minor":live_spent,"live_remaining_minor":wallet.limit_minor.saturating_sub(wallet.settled_minor).saturating_sub(live_spent),
            "reserved_minor":unused_reserved,
            "available_minor":free}));
    }
    Ok(result)
}

pub async fn grant(db: &DatabaseConnection, manager: &HoldManager, wallet_id: String, allocation_id: String, currency: String, limit_minor: u64) -> Result<(), String> {
    if wallet_id.trim().is_empty() || allocation_id.trim().is_empty() || currency.len() != 3 ||
        !currency.bytes().all(|c| c.is_ascii_uppercase()) || limit_minor == 0 || limit_minor > 9_000_000_000_000 {
        return Err("Invalid wallet allocation".into());
    }
    let _lock = manager.lock().await;
    let wallet = if let Some(existing) = load_wallet(db, &wallet_id, &allocation_id).await? {
        if existing.limit_minor != limit_minor || existing.currency != currency {
            return Err("Allocation ID already used with different values".into());
        }
        existing
    } else {
        Wallet { wallet_id: wallet_id.clone(), allocation_id: allocation_id.clone(), currency, limit_minor, settled_minor: 0 }
    };
    put(db, wallet_key(&wallet_id, &allocation_id), &wallet).await
}

async fn available(db: &DatabaseConnection, wallet: &Wallet) -> Result<u64, String> {
    let rows = edge_config::Entity::find().filter(edge_config::Column::Key.starts_with("rolling_hold:"))
        .all(db).await.map_err(|e| e.to_string())?;
    let mut used = wallet.settled_minor as u128;
    for row in rows {
        let state: HoldState = serde_json::from_str(row.value.as_deref().ok_or("Invalid hold")?).map_err(|e| e.to_string())?;
            if !state.settled && state.wallet_id == wallet.wallet_id && state.allocation_id == wallet.allocation_id {
            used += state.reserved_minor as u128;
        }
    }
    Ok((wallet.limit_minor as u128).saturating_sub(used) as u64)
}

pub async fn load(db: &DatabaseConnection, session: &str) -> Result<Option<HoldState>, String> {
    let row = edge_config::Entity::find_by_id(format!("rolling_hold:{session}")).one(db).await.map_err(|e| e.to_string())?;
    row.and_then(|r| r.value).map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()
}

pub async fn save(db: &DatabaseConnection, state: &HoldState) -> Result<(), String> {
    put(db, format!("rolling_hold:{}", state.session_id), state).await
}
