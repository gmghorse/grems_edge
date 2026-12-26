use super::protocol::handle_text_message;
use crate::entities::{chargers, edge_config, local_audit_log};
use crate::sync::{HEARTBEAT_INTERVAL_KEY, LOCAL_AUTHORIZE_OFFLINE_KEY, METER_INTERVAL_KEY};
use crate::server::outbound::{ChargerConnections, OutboundCall};
use std::collections::HashMap;
use tokio::sync::oneshot;
use serde_json::Value;
use actix_web::{
    http::header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL},
    web, App, Error, HttpRequest, HttpServer,
};
use actix_ws::Message;
use chrono::Utc;
use futures_util::StreamExt;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
};
use serde_json::json;
use tauri::{AppHandle, Emitter};
pub(super) async fn charger_ws(
    req: HttpRequest,
    body: web::Payload,
    db: web::Data<DatabaseConnection>,
    app: web::Data<AppHandle>,
    connections: web::Data<ChargerConnections>,
) -> Result<actix_web::HttpResponse, Error> {
    let identity = req
        .match_info()
        .get("charger_id")
        .unwrap_or_default()
        .to_owned();
    let Some(charger) = chargers::Entity::find()
        .filter(chargers::Column::OcppIdentity.eq(identity.clone()))
        .one(db.get_ref())
        .await
        .map_err(actix_web::error::ErrorInternalServerError)?
    else {
        return Ok(actix_web::HttpResponse::NotFound().finish());
    };
    if charger.is_active != 1 {
        return Ok(actix_web::HttpResponse::Forbidden().finish());
    }
    if let Some(password_hash) = charger.auth_password_hash.as_deref() {
        use argon2::{password_hash::PasswordHash, Argon2, PasswordVerifier};
        use base64::{engine::general_purpose::STANDARD, Engine as _};

        let valid_credentials = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|header| header.to_str().ok())
            .and_then(|header| {
                let (scheme, encoded) = header.split_once(' ')?;
                scheme.eq_ignore_ascii_case("Basic").then_some(encoded)
            })
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .and_then(|decoded| String::from_utf8(decoded).ok())
            .and_then(|credentials| {
                let (username, password) = credentials.split_once(':')?;
                if username != charger.ocpp_identity.as_str() {
                    return None;
                }
                let parsed_hash = PasswordHash::new(password_hash).ok()?;
                Some(
                    Argon2::default()
                        .verify_password(password.as_bytes(), &parsed_hash)
                        .is_ok(),
                )
            })
            .unwrap_or(false);
        if !valid_credentials {
            return Ok(actix_web::HttpResponse::Unauthorized().finish());
        }
    }
    let supports_ocpp_16 = req.headers().get_all(SEC_WEBSOCKET_PROTOCOL).any(|header| {
        header.to_str().ok().is_some_and(|value| {
            value
                .split(',')
                .any(|protocol| protocol.trim() == "ocpp1.6")
        })
    });
    if !supports_ocpp_16 {
        return Ok(actix_web::HttpResponse::BadRequest().body("OCPP 1.6J subprotocol required"));
    }

    let charger_id = charger.id;
    let charger_identity = charger.ocpp_identity;
    let (response, mut session, mut stream) =
        actix_ws::handle_with_protocols(&req, body, &["ocpp1.6"])?;
    actix_web::rt::spawn(async move {
        let mut boot_accepted = false;
        let (token, mut calls) = connections.register(&charger_id);
        let mut pending: HashMap<String, oneshot::Sender<Result<Value, String>>> = HashMap::new();
        loop {
            pending.retain(|_, reply| !reply.is_closed());
            let message = tokio::select! {
                message = stream.next() => match message { Some(Ok(message)) => message, _ => break },
                call = calls.recv(), if boot_accepted => {
                    let Some(OutboundCall { id, action, payload, reply }) = call else { break };
                    if reply.is_closed() { continue; }
                    let frame = json!([2, id, action, payload]);
                    if session.text(frame.to_string()).await.is_err() {
                        let _ = reply.send(Err("Charger disconnected".into()));
                        break;
                    }
                    super::common::log_message(db.get_ref(), &charger_id, "server_to_charger", &action, &id, &payload).await;
                    pending.insert(id, reply);
                    continue;
                }
            };
            match message {
                Message::Text(text) => {
                    if let Ok(frame) = serde_json::from_str::<Value>(&text) {
                        if matches!(frame.get(0).and_then(Value::as_u64), Some(3 | 4)) {
                            if let Some(id) = frame.get(1).and_then(Value::as_str) {
                                if let Some(reply) = pending.remove(id) {
                                    let result = if frame[0] == 3 && frame.get(2).is_some_and(Value::is_object) {
                                        Ok(frame[2].clone())
                                    } else { Err(format!("OCPP call failed: {frame}")) };
                                    let _ = reply.send(result);
                                }
                            }
                            continue;
                        }
                    }
                    if let Some(reply) = handle_text_message(
                        &text,
                        &charger_id,
                        db.get_ref(),
                        app.get_ref(),
                        &mut boot_accepted,
                    )
                    .await
                    {
                        let accepted_boot = serde_json::from_str::<Value>(&reply).ok().is_some_and(|frame|
                            frame.get(2).is_some_and(|payload| payload["status"] == "Accepted"));
                        if session.text(reply).await.is_err() {
                            break;
                        }
                        let action = serde_json::from_str::<Value>(&text).ok()
                            .and_then(|frame| frame.get(2).and_then(Value::as_str).map(str::to_owned));
                        if action.as_deref() == Some("BootNotification") && accepted_boot {
                            let allow_offline = edge_config::Entity::find_by_id(LOCAL_AUTHORIZE_OFFLINE_KEY)
                                .one(db.get_ref()).await.ok().flatten().and_then(|row| row.value)
                                .is_some_and(|value| value == "true");
                            let heartbeat = edge_config::Entity::find_by_id(HEARTBEAT_INTERVAL_KEY)
                                .one(db.get_ref()).await.ok().flatten().and_then(|row| row.value)
                                .and_then(|value| value.parse::<u64>().ok()).unwrap_or(300);
                            let meter_interval = edge_config::Entity::find_by_id(METER_INTERVAL_KEY)
                                .one(db.get_ref()).await.ok().flatten().and_then(|row| row.value)
                                .and_then(|value| value.parse::<u64>().ok()).unwrap_or(60);
                            for (key, value) in [
                                ("LocalAuthorizeOffline", allow_offline.to_string()),
                                ("HeartbeatInterval", heartbeat.to_string()),
                                ("MeterValueSampleInterval", meter_interval.to_string()),
                            ] {
                                let configuration = json!([2, uuid::Uuid::now_v7().to_string(), "ChangeConfiguration", {
                                    "key": key, "value": value
                                }]);
                                if session.text(configuration.to_string()).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                Message::Ping(bytes) => {
                    let _ = session.pong(&bytes).await;
                }
                Message::Close(reason) => {
                    let _ = session.close(reason).await;
                    break;
                }
                _ => {}
            }
        }
        for (_, reply) in pending { let _ = reply.send(Err("Charger disconnected".into())); }
        if !connections.unregister(&charger_id, &token) { return; }
        let now = Utc::now().to_rfc3339();
        // if let Err(error) =
        //     end_active_sessions_for_charger(db.get_ref(), &charger_id, &now, "Other").await
        // {
        //     eprintln!("Failed to close sessions for disconnected charger: {error:?}");
        // }
        let _ = chargers::Entity::update_many()
            .col_expr(
                chargers::Column::IsOnline,
                sea_orm::sea_query::Expr::value(0),
            )
            .col_expr(
                chargers::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(now.clone()),
            )
            .filter(chargers::Column::Id.eq(charger_id.clone()))
            .exec(db.get_ref())
            .await;
        let details = json!({ "charger_identity": charger_identity }).to_string();
        let _ = local_audit_log::ActiveModel {
            id: Default::default(),
            user_id: Set(None),
            action: Set("charger.disconnected".into()),
            entity_type: Set(Some("Charger".into())),
            entity_id: Set(Some(charger_id.clone())),
            details: Set(Some(details)),
            created_at: Set(now.clone()),
        }
        .insert(db.get_ref())
        .await;
        let _ = app.emit(
            "events-updated",
            json!({"chargerId":charger_id,"action":"Disconnected"}),
        );
        let _ = app.emit(
            "charger-state-updated",
            json!({"chargerId":charger_id,"action":"Disconnected"}),
        );
    });

    Ok(response)
}

pub async fn start_server(db: DatabaseConnection, app: AppHandle, connections: ChargerConnections) -> std::io::Result<()> {
    HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(db.clone()))
            .app_data(web::Data::new(app.clone()))
            .app_data(web::Data::new(connections.clone()))
            .route("/ocpp/{charger_id}", web::get().to(charger_ws))
    })
    .bind(("0.0.0.0", 9000))?
    .run()
    .await
}
