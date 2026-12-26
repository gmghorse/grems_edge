use std::{collections::HashMap, sync::{Arc, Mutex}, time::Duration};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub struct OutboundCall {
    pub id: String,
    pub action: String,
    pub payload: Value,
    pub reply: oneshot::Sender<Result<Value, String>>,
}

#[derive(Clone, Default)]
pub struct ChargerConnections(Arc<Mutex<HashMap<String, (String, mpsc::Sender<OutboundCall>)>>>);

impl ChargerConnections {
    pub fn register(&self, charger_id: &str) -> (String, mpsc::Receiver<OutboundCall>) {
        let token = Uuid::now_v7().to_string();
        let (tx, rx) = mpsc::channel(32);
        self.0.lock().unwrap().insert(charger_id.to_owned(), (token.clone(), tx));
        (token, rx)
    }

    pub fn unregister(&self, charger_id: &str, token: &str) -> bool {
        let mut connections = self.0.lock().unwrap();
        if connections.get(charger_id).is_some_and(|(current, _)| current == token) {
            connections.remove(charger_id);
            true
        } else { false }
    }

    pub async fn call(&self, charger_id: &str, action: &str, payload: Value) -> Result<Value, String> {
        let tx = self.0.lock().unwrap().get(charger_id).map(|(_, tx)| tx.clone())
            .ok_or_else(|| "Charger is offline".to_owned())?;
        let (reply, response) = oneshot::channel();
        let call = OutboundCall { id: Uuid::now_v7().to_string(), action: action.into(), payload, reply };
        tokio::time::timeout(Duration::from_secs(30), async {
            tx.send(call).await.map_err(|_| "Charger disconnected".to_owned())?;
            response.await.map_err(|_| "Charger disconnected".to_owned())?
        }).await.map_err(|_| "Charger response timed out".to_owned())?
    }

    pub async fn remote_start(&self, charger_id: &str, connector_number: i64, id_tag: &str) -> Result<Value, String> {
        if connector_number <= 0 || id_tag.is_empty() || id_tag.len() > 20 {
            return Err("A positive connector number and an id_tag of at most 20 characters are required".into());
        }
        self.call(charger_id, "RemoteStartTransaction", json!({"connectorId":connector_number,"idTag":id_tag})).await
    }

    pub async fn remote_stop(&self, charger_id: &str, transaction_id: i64) -> Result<Value, String> {
        self.call(charger_id, "RemoteStopTransaction", json!({"transactionId":transaction_id})).await
    }
}
