use crate::{
    entities::{credentials as credential_entity, local_audit_log, sessions as session_entity},
    AppState,
};
use chrono::Utc;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, State};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
pub struct CredentialInput {
    pub id_tag: String,
    pub name: String,
    pub assigned_to: Option<String>,
    pub status: String,
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CredentialRecord {
    pub id: String,
    pub id_tag: String,
    pub name: String,
    pub assigned_to: String,
    pub status: String,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_at: String,
    pub updated: String,
    pub last_used_at: Option<String>,
}

fn normalized_input(input: CredentialInput) -> Result<CredentialInput, String> {
    let id_tag = input.id_tag.trim().to_owned();
    let name = input.name.trim().to_owned();
    let status = input.status.trim().to_owned();
    if id_tag.is_empty() || name.is_empty() {
        return Err("Credential ID and name are required".into());
    }
    if !matches!(status.as_str(), "Active" | "Revoked") {
        return Err("Credential status must be Active or Revoked".into());
    }
    Ok(CredentialInput {
        id_tag,
        name,
        assigned_to: input
            .assigned_to
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
        status,
        expires_at: input
            .expires_at
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
    })
}

async fn audit_credential_change(
    state: &State<'_, AppState>,
    action: &str,
    id: &str,
    name: &str,
    id_tag: &str,
) {
    let suffix = id_tag
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    let details = serde_json::json!({ "name": name, "suffix": suffix }).to_string();
    if let Err(error) = (local_audit_log::ActiveModel {
        id: Default::default(),
        user_id: Set(None),
        action: Set(action.to_owned()),
        entity_type: Set(Some("Credential".to_owned())),
        entity_id: Set(Some(id.to_owned())),
        details: Set(Some(details)),
        created_at: Set(Utc::now().to_rfc3339()),
    })
    .insert(&state.db)
    .await
    {
        eprintln!("Failed to record credential audit event: {error}");
    }
}

async fn check_unique_id_tag(
    id_tag: &str,
    exclude_id: Option<&str>,
    state: &State<'_, AppState>,
) -> Result<(), String> {
    let existing = credential_entity::Entity::find()
        .all(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    if existing.iter().any(|credential| {
        Some(credential.id.as_str()) != exclude_id && credential.id_tag.eq_ignore_ascii_case(id_tag)
    }) {
        return Err("A credential with this ID already exists".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn load_credentials(state: State<'_, AppState>) -> Result<Vec<CredentialRecord>, String> {
    let credentials = credential_entity::Entity::find()
        .all(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    let sessions = session_entity::Entity::find()
        .all(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    let mut last_used = std::collections::HashMap::<String, String>::new();
    for session in sessions {
        if let Some(id_tag) = session.id_tag {
            let used_at = session.started_at.unwrap_or(session.created_at);
            last_used
                .entry(id_tag.to_ascii_lowercase())
                .and_modify(|current| {
                    if used_at > *current {
                        *current = used_at.clone();
                    }
                })
                .or_insert(used_at);
        }
    }
    let mut records = credentials
        .into_iter()
        .map(|credential| CredentialRecord {
            last_used_at: last_used
                .get(&credential.id_tag.to_ascii_lowercase())
                .cloned(),
            id: credential.id,
            id_tag: credential.id_tag,
            name: credential.name,
            assigned_to: credential.assigned_to,
            status: credential.status,
            expires_at: credential.expires_at,
            revoked_at: credential.revoked_at,
            created_at: credential.created_at,
            updated: credential.updated,
        })
        .collect::<Vec<_>>();
    records.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()));
    Ok(records)
}

#[tauri::command]
pub async fn create_credential(
    credential: CredentialInput,
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<CredentialRecord, String> {
    let credential = normalized_input(credential)?;
    check_unique_id_tag(&credential.id_tag, None, &state).await?;
    let now = Utc::now().to_rfc3339();
    let id = Uuid::now_v7().to_string();
    let revoked_at = (credential.status == "Revoked").then(|| now.clone());
    let model = credential_entity::ActiveModel {
        id: Set(id.clone()),
        id_tag: Set(credential.id_tag.clone()),
        name: Set(credential.name.clone()),
        assigned_to: Set(credential.assigned_to.clone().unwrap_or_default()),
        status: Set(credential.status.clone()),
        expires_at: Set(credential.expires_at.clone()),
        revoked_at: Set(revoked_at.clone()),
        created_at: Set(now.clone()),
        updated: Set(now.clone()),
    }
    .insert(&state.db)
    .await
    .map_err(|error| error.to_string())?;
    audit_credential_change(
        &state,
        if model.status == "Revoked" {
            "credential.revoked"
        } else {
            "credential.created"
        },
        &model.id,
        &model.name,
        &model.id_tag,
    )
    .await;
    let _ = app.emit(
        "events-updated",
        serde_json::json!({"action":"credential.created"}),
    );
    Ok(CredentialRecord {
        id: model.id,
        id_tag: model.id_tag,
        name: model.name,
        assigned_to: model.assigned_to,
        status: model.status,
        expires_at: model.expires_at,
        revoked_at: model.revoked_at,
        created_at: model.created_at,
        updated: model.updated,
        last_used_at: None,
    })
}

#[tauri::command]
pub async fn update_credential(
    id: String,
    credential: CredentialInput,
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<CredentialRecord, String> {
    let credential = normalized_input(credential)?;
    check_unique_id_tag(&credential.id_tag, Some(&id), &state).await?;
    let model = credential_entity::Entity::find_by_id(id.clone())
        .one(&state.db)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Credential not found".to_owned())?;
    let was_revoked = model.status.eq_ignore_ascii_case("Revoked");
    let now = Utc::now().to_rfc3339();
    let revoked_at = if credential.status == "Revoked" {
        model.revoked_at.clone().or_else(|| Some(now.clone()))
    } else {
        None
    };
    let mut active: credential_entity::ActiveModel = model.into();
    active.id_tag = Set(credential.id_tag);
    active.name = Set(credential.name);
    active.assigned_to = Set(credential.assigned_to.unwrap_or_default());
    active.status = Set(credential.status);
    active.expires_at = Set(credential.expires_at);
    active.revoked_at = Set(revoked_at);
    active.updated = Set(now);
    let updated = active
        .update(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    let action = if updated.status == "Revoked" && !was_revoked {
        "credential.revoked"
    } else {
        "credential.updated"
    };
    audit_credential_change(&state, action, &updated.id, &updated.name, &updated.id_tag).await;
    let _ = app.emit("events-updated", serde_json::json!({"action":action}));
    let last_used_at = session_entity::Entity::find()
        .all(&state.db)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|session| {
            session
                .id_tag
                .as_deref()
                .is_some_and(|id_tag| id_tag.eq_ignore_ascii_case(&updated.id_tag))
        })
        .filter_map(|session| session.started_at.or(Some(session.created_at)))
        .max();
    Ok(CredentialRecord {
        id: updated.id,
        id_tag: updated.id_tag,
        name: updated.name,
        assigned_to: updated.assigned_to,
        status: updated.status,
        expires_at: updated.expires_at,
        revoked_at: updated.revoked_at,
        created_at: updated.created_at,
        updated: updated.updated,
        last_used_at,
    })
}
