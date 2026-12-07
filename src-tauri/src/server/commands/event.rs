use crate::AppState;
use chrono::{Local, NaiveDate, TimeZone, Utc};
use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement, Value};
use serde::Serialize;
use tauri::State;

const PAGE_SIZE_MAX: u64 = 100;

#[derive(Clone, Debug, Serialize, FromQueryResult)]
pub struct EventRecord {
    pub id: String,
    pub occurred_at: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub source: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct EventPage {
    pub events: Vec<EventRecord>,
    pub total: u64,
    pub warnings: u64,
    pub has_more: bool,
}

#[derive(Clone, Debug, FromQueryResult)]
struct RawEvent {
    source_type: String,
    source_id: String,
    occurred_at: String,
    action: Option<String>,
    direction: Option<String>,
    payload: Option<String>,
    source_name: String,
    charger_identity: Option<String>,
    entity_type: Option<String>,
    entity_id: Option<String>,
    kind: String,
}

#[derive(Clone, Debug, FromQueryResult)]
struct EventCounts {
    total: i64,
    warnings: i64,
}

fn utc_bound(date: Option<&str>, next_day: bool) -> Result<Option<String>, String> {
    let Some(date) = date.filter(|date| !date.is_empty()) else {
        return Ok(None);
    };
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|_| "Event date must use YYYY-MM-DD format".to_owned())?;
    let date = if next_day {
        date.succ_opt()
            .ok_or_else(|| "Event date is outside the supported range".to_owned())?
    } else {
        date
    };
    let local_midnight = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| "Event date is invalid".to_owned())?;
    let local_datetime = Local
        .from_local_datetime(&local_midnight)
        .earliest()
        .ok_or_else(|| "Could not resolve the selected date".to_owned())?;
    Ok(Some(local_datetime.with_timezone(&Utc).to_rfc3339()))
}

const EVENTS_CTE: &str = r#"
WITH events AS (
    SELECT
        'audit' AS source_type,
        CAST(a.id AS TEXT) AS source_id,
        a.created_at AS occurred_at,
        a.action AS action,
        NULL AS direction,
        a.details AS payload,
        COALESCE(a.entity_type, 'Edge server') AS source_name,
        NULL AS charger_identity,
        a.entity_type AS entity_type,
        a.entity_id AS entity_id,
        CASE
            WHEN lower(a.action) LIKE '%disconnect%' OR lower(a.action) LIKE '%failed%' OR lower(a.action) LIKE '%error%' THEN 'warning'
            WHEN lower(a.action) LIKE '%connect%' OR lower(a.action) LIKE '%complete%' THEN 'success'
            ELSE 'info'
        END AS kind
    FROM local_audit_log a
    WHERE (? IS NULL OR a.created_at >= ?) AND (? IS NULL OR a.created_at < ?)

    UNION ALL

    SELECT
        'ocpp' AS source_type,
        CAST(o.id AS TEXT) AS source_id,
        o.logged_at AS occurred_at,
        o.action AS action,
        o.direction AS direction,
        o.payload AS payload,
        COALESCE(c.name, c.ocpp_identity, 'Charger') AS source_name,
        c.ocpp_identity AS charger_identity,
        NULL AS entity_type,
        NULL AS entity_id,
        CASE
            WHEN o.action = 'CALLERROR' THEN 'warning'
            WHEN o.action = 'BootNotification' THEN 'success'
            WHEN o.action = 'StatusNotification' AND json_extract(o.payload, '$.status') IN ('Faulted', 'Unavailable') THEN 'warning'
            ELSE 'info'
        END AS kind
    FROM ocpp_message_log o
    LEFT JOIN chargers c ON c.id = o.charger_id
    WHERE ((o.direction = 'charger_to_server' AND o.action IN ('BootNotification', 'StatusNotification')) OR o.action = 'CALLERROR')
      AND (? IS NULL OR o.logged_at >= ?) AND (? IS NULL OR o.logged_at < ?)

    UNION ALL

    SELECT
        'session_start' AS source_type,
        s.id || ':start' AS source_id,
        COALESCE(s.started_at, s.created_at) AS occurred_at,
        NULL AS action,
        NULL AS direction,
        s.id_tag AS payload,
        COALESCE(c.name, c.ocpp_identity, 'Charger') AS source_name,
        c.ocpp_identity AS charger_identity,
        NULL AS entity_type,
        CAST(co.connector_number AS TEXT) AS entity_id,
        'info' AS kind
    FROM sessions s
    JOIN connectors co ON co.id = s.connector_id
    JOIN chargers c ON c.id = co.charger_id
    WHERE s.started_at IS NOT NULL
      AND (? IS NULL OR s.started_at >= ?) AND (? IS NULL OR s.started_at < ?)

    UNION ALL

    SELECT
        'session_end' AS source_type,
        s.id || ':end' AS source_id,
        s.ended_at AS occurred_at,
        NULL AS action,
        NULL AS direction,
        CAST(COALESCE(s.energy_wh, s.last_energy_wh, 0) AS TEXT) AS payload,
        COALESCE(c.name, c.ocpp_identity, 'Charger') AS source_name,
        c.ocpp_identity AS charger_identity,
        NULL AS entity_type,
        CAST(co.connector_number AS TEXT) AS entity_id,
        'success' AS kind
    FROM sessions s
    JOIN connectors co ON co.id = s.connector_id
    JOIN chargers c ON c.id = co.charger_id
    WHERE s.ended_at IS NOT NULL
      AND (? IS NULL OR s.ended_at >= ?) AND (? IS NULL OR s.ended_at < ?)
)
"#;

fn range_values(from: &Option<String>, to: &Option<String>) -> Vec<Value> {
    let mut values = Vec::with_capacity(16);
    for _ in 0..4 {
        values.push(from.clone().into());
        values.push(from.clone().into());
        values.push(to.clone().into());
        values.push(to.clone().into());
    }
    values
}

fn event_from_raw(raw: RawEvent) -> EventRecord {
    let payload: serde_json::Value = raw
        .payload
        .as_deref()
        .and_then(|value| serde_json::from_str(value).ok())
        .unwrap_or(serde_json::Value::Null);
    let charger_source = raw
        .charger_identity
        .as_deref()
        .map(|identity| format!("{} · {identity}", raw.source_name))
        .unwrap_or_else(|| raw.source_name.clone());

    let (title, detail, source) = match raw.source_type.as_str() {
        "audit" => {
            let action = raw.action.as_deref().unwrap_or("Station activity");
            let name = payload.get("name").and_then(|value| value.as_str());
            let detail = name
                .map(str::to_owned)
                .or_else(|| payload.as_str().map(str::to_owned))
                .or_else(|| {
                    payload
                        .get("description")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| {
                    raw.entity_type
                        .as_deref()
                        .map(|kind| format!("{kind} record updated"))
                        .unwrap_or_else(|| "Station activity recorded".into())
                });
            let title = match action {
                "credential.created" => "Access credential added".into(),
                "credential.updated" => "Access credential updated".into(),
                "credential.revoked" => "Access credential revoked".into(),
                "charger.disconnected" => "Charger disconnected".into(),
                other => other.replace(['.', '_'], " "),
            };
            let source = if action.starts_with("credential.") {
                payload
                    .get("suffix")
                    .and_then(|value| value.as_str())
                    .map(|suffix| format!("Credential ·•••• {suffix}"))
                    .unwrap_or_else(|| "Access control".into())
            } else {
                payload
                    .get("charger_identity")
                    .and_then(|value| value.as_str())
                    .map(|identity| format!("{} · {identity}", raw.source_name))
                    .unwrap_or(raw.source_name)
            };
            (title, detail, source)
        }
        "session_start" => {
            let tag_suffix = raw
                .payload
                .as_deref()
                .filter(|tag| !tag.is_empty())
                .map(|tag| {
                    format!(
                        " · Credential •••• {}",
                        tag.chars()
                            .rev()
                            .take(4)
                            .collect::<String>()
                            .chars()
                            .rev()
                            .collect::<String>()
                    )
                })
                .unwrap_or_default();
            (
                "Charging session started".into(),
                format!(
                    "Connector {} began charging{tag_suffix}.",
                    raw.entity_id.as_deref().unwrap_or("—")
                ),
                charger_source,
            )
        }
        "session_end" => {
            let energy_wh = raw
                .payload
                .as_deref()
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or_default();
            (
                "Charging session completed".into(),
                format!(
                    "Connector {} delivered {:.3} kWh.",
                    raw.entity_id.as_deref().unwrap_or("—"),
                    energy_wh.max(0) as f64 / 1000.0
                ),
                charger_source,
            )
        }
        _ => match raw.action.as_deref().unwrap_or_default() {
            "BootNotification" => {
                let model = payload
                    .get("chargePointModel")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                let vendor = payload
                    .get("chargePointVendor")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                let description = [vendor, model]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                (
                    "Charger connected".into(),
                    if description.is_empty() {
                        "Charger registered with the edge server.".into()
                    } else {
                        format!("{description} registered with the edge server.")
                    },
                    charger_source,
                )
            }
            "StatusNotification" => {
                let status = payload
                    .get("status")
                    .and_then(|value| value.as_str())
                    .unwrap_or("Unknown");
                let connector = payload
                    .get("connectorId")
                    .and_then(|value| value.as_i64())
                    .unwrap_or_default();
                let error = payload
                    .get("errorCode")
                    .and_then(|value| value.as_str())
                    .unwrap_or("NoError");
                let kind = if matches!(status, "Faulted" | "Unavailable") {
                    format!("Connector {connector} reported {status}; error {error}.")
                } else {
                    format!("Connector {connector} reported {status}.")
                };
                (format!("Connector status: {status}"), kind, charger_source)
            }
            "CALLERROR" => {
                let frame = payload.as_array();
                let code = frame
                    .and_then(|frame| frame.get(2))
                    .and_then(|value| value.as_str())
                    .unwrap_or("OCPP error");
                let description = frame
                    .and_then(|frame| frame.get(3))
                    .and_then(|value| value.as_str())
                    .unwrap_or("The charger request failed.");
                (
                    format!("Charger request failed: {code}"),
                    description.into(),
                    charger_source,
                )
            }
            _ => (
                raw.action.unwrap_or_else(|| "System event".into()),
                raw.direction.unwrap_or_else(|| "Event recorded".into()),
                charger_source,
            ),
        },
    };

    EventRecord {
        id: format!("{}:{}", raw.source_type, raw.source_id),
        occurred_at: raw.occurred_at,
        kind: raw.kind,
        title,
        detail,
        source,
    }
}

#[tauri::command]
pub async fn load_events(
    from_date: Option<String>,
    to_date: Option<String>,
    after_occurred_at: Option<String>,
    after_source_type: Option<String>,
    after_source_id: Option<String>,
    offset: u64,
    limit: Option<u64>,
    state: State<'_, AppState>,
) -> Result<EventPage, String> {
    let from_bound = utc_bound(from_date.as_deref(), false)?;
    let to_bound = utc_bound(to_date.as_deref(), true)?;
    if from_date.is_some() && to_date.is_some() && from_date > to_date {
        return Err("Start date must be on or before end date".into());
    }
    let limit = limit.unwrap_or(30).clamp(1, PAGE_SIZE_MAX);
    let count_values = range_values(&from_bound, &to_bound);
    let count_sql = format!(
        "{EVENTS_CTE} SELECT COUNT(*) AS total, COALESCE(SUM(CASE WHEN kind = 'warning' THEN 1 ELSE 0 END), 0) AS warnings FROM events"
    );
    let count_rows = state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            count_sql,
            count_values,
        ))
        .await
        .map_err(|error| error.to_string())?;
    let counts = count_rows
        .first()
        .ok_or_else(|| "Could not load event totals".to_owned())?;
    let counts = EventCounts::from_query_result(counts, "").map_err(|error| error.to_string())?;

    let mut page_values = range_values(&from_bound, &to_bound);
    let cursor = match (after_occurred_at, after_source_type, after_source_id) {
        (Some(occurred_at), Some(source_type), Some(source_id)) => {
            page_values.push(occurred_at.clone().into());
            page_values.push(occurred_at.into());
            page_values.push(source_type.clone().into());
            page_values.push(source_type.into());
            page_values.push(source_id.into());
            " WHERE occurred_at > ? OR (occurred_at = ? AND (source_type < ? OR (source_type = ? AND source_id > ?)))"
        }
        (None, None, None) => "",
        _ => return Err("Event cursor fields must be provided together".into()),
    };
    page_values.push((limit + 1).into());
    page_values.push(offset.into());
    let page_sql = format!(
        "{EVENTS_CTE} SELECT source_type, source_id, occurred_at, action, direction, payload, source_name, charger_identity, entity_type, entity_id, kind FROM events{cursor} ORDER BY occurred_at DESC, source_type ASC, source_id DESC LIMIT ? OFFSET ?"
    );
    let raw_events = state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            page_sql,
            page_values,
        ))
        .await
        .map_err(|error| error.to_string())?
        .iter()
        .map(|row| RawEvent::from_query_result(row, "").map_err(|error| error.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = raw_events.len() as u64 > limit;
    let events = raw_events
        .into_iter()
        .take(limit as usize)
        .map(event_from_raw)
        .collect();
    Ok(EventPage {
        events,
        total: counts.total.max(0) as u64,
        warnings: counts.warnings.max(0) as u64,
        has_more,
    })
}
