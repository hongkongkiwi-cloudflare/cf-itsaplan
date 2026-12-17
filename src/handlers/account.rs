use serde::Deserialize;
use serde_json::{json, Map, Value};
use worker::Env;

use crate::access::{team_by_id, team_role, workspace_role, ProjectAccess};
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::util::{changes, first, parse_json, run, ApiResponse};
use crate::HttpReq;

fn body_json(req: &HttpReq) -> Result<Value, ApiError> {
    if req.body.is_empty() {
        return Ok(json!({}));
    }
    parse_json(&req.body)
}

// ---------- Connected OAuth applications ----------

#[derive(Deserialize)]
struct ConnectedRow {
    client_id: String,
    client_name: String,
    client_created_at: String,
    first_code: Option<String>,
    first_token: Option<String>,
    last_token: Option<String>,
}

pub async fn list_connected_apps(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    let rows: Vec<ConnectedRow> = crate::util::all(
        env,
        "SELECT c.client_id, c.client_name, c.created_at AS client_created_at,
           (SELECT MIN(created_at) FROM oauth_code WHERE client_id = c.client_id AND user_id = ?) AS first_code,
           (SELECT MIN(created_at) FROM oauth_token WHERE client_id = c.client_id AND user_id = ?) AS first_token,
           (SELECT MAX(created_at) FROM oauth_token WHERE client_id = c.client_id AND user_id = ?) AS last_token
         FROM oauth_client c
         WHERE EXISTS (SELECT 1 FROM oauth_code WHERE client_id = c.client_id AND user_id = ?)
            OR EXISTS (SELECT 1 FROM oauth_token WHERE client_id = c.client_id AND user_id = ?)
         ORDER BY c.created_at DESC",
        &[
            user.id.clone().into(),
            user.id.clone().into(),
            user.id.clone().into(),
            user.id.clone().into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let connected = r
                .first_code
                .or(r.first_token)
                .unwrap_or(r.client_created_at);
            json!({
                "clientId": r.client_id,
                "name": if r.client_name.is_empty() { r.client_id } else { r.client_name },
                "icon": null,
                "scopes": ["mcp"],
                "connectedAt": connected,
                "lastUsedAt": r.last_token,
            })
        })
        .collect();
    Ok(ApiResponse::ok(items))
}

pub async fn revoke_connected_app(
    env: &Env,
    user: &AuthUser,
    client_id: &str,
) -> Result<ApiResponse, ApiError> {
    let tokens = run(
        env,
        "DELETE FROM oauth_token WHERE user_id = ? AND client_id = ?",
        &[user.id.clone().into(), client_id.into()],
    )
    .await?;
    let codes = run(
        env,
        "DELETE FROM oauth_code WHERE user_id = ? AND client_id = ?",
        &[user.id.clone().into(), client_id.into()],
    )
    .await?;
    if changes(&tokens) + changes(&codes) == 0 {
        return Err(ApiError::not_found("Connected application"));
    }
    Ok(ApiResponse::no_content())
}

// ---------- Notification preferences ----------

#[derive(Deserialize, Default)]
struct PreferenceRow {
    #[serde(default)]
    defaults: String,
    #[serde(default)]
    projects: String,
}

async fn read_preference_row(env: &Env, user_id: &str) -> Result<PreferenceRow, ApiError> {
    let row: Option<PreferenceRow> = first(
        env,
        "SELECT defaults, projects FROM notification_preference WHERE user_id = ?",
        &[user_id.into()],
    )
    .await?;
    Ok(row.unwrap_or_default())
}

fn parse_object(raw: &str) -> Value {
    serde_json::from_str::<Value>(raw)
        .ok()
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}))
}

fn preferences_payload(row: &PreferenceRow) -> Value {
    json!({
        "defaults": parse_object(&row.defaults),
        "projects": parse_object(&row.projects),
    })
}

pub async fn get_notification_preferences(
    env: &Env,
    user: &AuthUser,
) -> Result<ApiResponse, ApiError> {
    let row = read_preference_row(env, &user.id).await?;
    Ok(ApiResponse::ok(preferences_payload(&row)))
}

pub async fn update_notification_preferences(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    let existing = read_preference_row(env, &user.id).await?;
    let defaults = body
        .get("defaults")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| parse_object(&existing.defaults));
    let mut projects = parse_object(&existing.projects);
    if body
        .get("resetProjects")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        projects = json!({});
    }
    if let Some(list) = body.get("projects").and_then(Value::as_array) {
        if let Some(map) = projects.as_object_mut() {
            for item in list {
                let Some(project_id) = item.get("projectId").and_then(Value::as_i64) else {
                    continue;
                };
                let key = project_id.to_string();
                match item.get("preferences") {
                    Some(Value::Null) | None => {
                        map.remove(&key);
                    }
                    Some(prefs) if prefs.is_object() => {
                        map.insert(key, prefs.clone());
                    }
                    _ => {}
                }
            }
        }
    }
    run(
        env,
        "INSERT INTO notification_preference (user_id, defaults, projects, updated_at) VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(user_id) DO UPDATE SET defaults = excluded.defaults, projects = excluded.projects, updated_at = excluded.updated_at",
        &[
            user.id.clone().into(),
            defaults.to_string().into(),
            projects.to_string().into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(preferences_payload(&PreferenceRow {
        defaults: defaults.to_string(),
        projects: projects.to_string(),
    })))
}

pub async fn get_project_notification_preferences(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    let row = read_preference_row(env, &user.id).await?;
    let projects = parse_object(&row.projects);
    let preferences = projects
        .get(access.project.id.to_string())
        .cloned()
        .unwrap_or(Value::Null);
    Ok(ApiResponse::ok(json!({ "preferences": preferences })))
}

pub async fn set_project_notification_preferences(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    let existing = read_preference_row(env, &user.id).await?;
    let mut projects = parse_object(&existing.projects);
    let Some(map) = projects.as_object_mut() else {
        return Err(ApiError::internal("preferences are not an object"));
    };
    let key = access.project.id.to_string();
    let preferences = match body.get("preferences").cloned().unwrap_or(body) {
        Value::Null => {
            map.remove(&key);
            Value::Null
        }
        prefs if prefs.is_object() => {
            map.insert(key, prefs.clone());
            prefs
        }
        _ => {
            return Err(ApiError::bad_request(
                "\"preferences\" must be an object or null",
            ))
        }
    };
    run(
        env,
        "INSERT INTO notification_preference (user_id, defaults, projects, updated_at) VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(user_id) DO UPDATE SET defaults = excluded.defaults, projects = excluded.projects, updated_at = excluded.updated_at",
        &[
            user.id.clone().into(),
            existing.defaults.clone().into(),
            projects.to_string().into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(json!({ "preferences": preferences })))
}

// ---------- Team notification settings ----------

async fn require_team_notification_manager(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<(), ApiError> {
    let team = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    if workspace_role(env, user, team.workspace_id)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let role = team_role(env, user, team_id).await?;
    if matches!(role.as_deref(), Some("owner") | Some("manager")) {
        return Ok(());
    }
    Err(ApiError::forbidden(
        "You do not have permission to manage notification settings on this team",
    ))
}

#[derive(Deserialize)]
struct SettingRow {
    config: String,
}

async fn read_team_setting(env: &Env, team_id: i64) -> Result<Value, ApiError> {
    let row: Option<SettingRow> = first(
        env,
        "SELECT config FROM team_notification_setting WHERE team_id = ?",
        &[team_id.into()],
    )
    .await?;
    Ok(row
        .map(|r| parse_object(&r.config))
        .unwrap_or_else(|| json!({})))
}

pub async fn get_team_notification_settings(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_notification_manager(env, user, team_id).await?;
    Ok(ApiResponse::ok(read_team_setting(env, team_id).await?))
}

pub async fn update_team_notification_settings(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_team_notification_manager(env, user, team_id).await?;
    let patch = body_json(req)?;
    let patch = patch
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be an object"))?;
    let mut config = read_team_setting(env, team_id)
        .await?
        .as_object()
        .cloned()
        .unwrap_or_else(Map::new);
    for (key, value) in patch {
        match (config.get_mut(key), value) {
            (Some(Value::Object(existing)), Value::Object(next)) => {
                for (k, v) in next {
                    existing.insert(k.clone(), v.clone());
                }
            }
            _ => {
                config.insert(key.clone(), value.clone());
            }
        }
    }
    let value = Value::Object(config);
    run(
        env,
        "INSERT INTO team_notification_setting (team_id, config, updated_at) VALUES (?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(team_id) DO UPDATE SET config = excluded.config, updated_at = excluded.updated_at",
        &[team_id.into(), value.to_string().into()],
    )
    .await?;
    Ok(ApiResponse::ok(value))
}
