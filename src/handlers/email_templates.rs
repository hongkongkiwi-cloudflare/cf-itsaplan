use serde::Deserialize;
use serde_json::{json, Value};
use worker::Env;

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::handlers::one_of;
use crate::handlers::tenants::require_god;
use crate::util::{all, changes, first, insert, parse_json, run, ApiResponse};
use crate::HttpReq;

fn body_json(req: &HttpReq) -> Result<Value, ApiError> {
    if req.body.is_empty() {
        return Ok(json!({}));
    }
    parse_json(&req.body)
}

#[derive(Deserialize)]
struct TemplateRow {
    key: String,
    name: String,
    subject: String,
    body: String,
    enabled: i64,
    updated_at: String,
}

fn template_json(row: &TemplateRow) -> Value {
    json!({
        "key": row.key,
        "name": row.name,
        "subject": row.subject,
        "body": row.body,
        "enabled": row.enabled != 0,
        "updatedAt": row.updated_at,
    })
}

const TEMPLATE_COLS: &str = "key, name, subject, body, enabled, updated_at";

pub async fn list_templates(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let rows: Vec<TemplateRow> = all(
        env,
        &format!("SELECT {TEMPLATE_COLS} FROM email_template ORDER BY key"),
        &[],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(template_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_template(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let body = body_json(req)?;
    let key = one_of(
        "key",
        body.get("key").and_then(|v| v.as_str()).unwrap_or(""),
        &[
            "notification",
            "verify_email",
            "password_reset",
            "magic_link",
            "invite",
            "webhook_test",
        ],
    )?;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(&key)
        .to_string();
    let subject = body
        .get("subject")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let text = body
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if subject.trim().is_empty() || text.trim().is_empty() {
        return Err(ApiError::bad_request(
            "\"subject\" and \"body\" must not be empty",
        ));
    }
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let existing: Option<TemplateRow> = first(
        env,
        &format!("SELECT {TEMPLATE_COLS} FROM email_template WHERE key = ?"),
        &[key.clone().into()],
    )
    .await?;
    if existing.is_some() {
        return Err(ApiError::conflict("An email template with this key exists"));
    }
    insert(
        env,
        "INSERT INTO email_template (key, name, subject, body, enabled) VALUES (?, ?, ?, ?, ?)",
        &[
            key.clone().into(),
            name.into(),
            subject.into(),
            text.into(),
            enabled.into(),
        ],
    )
    .await?;
    let row: TemplateRow = first(
        env,
        &format!("SELECT {TEMPLATE_COLS} FROM email_template WHERE key = ?"),
        &[key.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("email template missing"))?;
    Ok(ApiResponse::created(template_json(&row)))
}

pub async fn update_template(
    env: &Env,
    user: &AuthUser,
    key: &str,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let body = body_json(req)?;
    let current: TemplateRow = first(
        env,
        &format!("SELECT {TEMPLATE_COLS} FROM email_template WHERE key = ?"),
        &[key.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Email template"))?;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or(current.name);
    let subject = body
        .get("subject")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or(current.subject);
    let text = body
        .get("body")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or(current.body);
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(current.enabled != 0);
    if subject.trim().is_empty() || text.trim().is_empty() {
        return Err(ApiError::bad_request(
            "\"subject\" and \"body\" must not be empty",
        ));
    }
    run(
        env,
        "UPDATE email_template SET name = ?, subject = ?, body = ?, enabled = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE key = ?",
        &[
            name.into(),
            subject.into(),
            text.into(),
            enabled.into(),
            key.into(),
        ],
    )
    .await?;
    let row: TemplateRow = first(
        env,
        &format!("SELECT {TEMPLATE_COLS} FROM email_template WHERE key = ?"),
        &[key.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Email template"))?;
    Ok(ApiResponse::ok(template_json(&row)))
}

pub async fn delete_template(
    env: &Env,
    user: &AuthUser,
    key: &str,
) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let result = run(
        env,
        "DELETE FROM email_template WHERE key = ?",
        &[key.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Email template"));
    }
    Ok(ApiResponse::no_content())
}

fn apply_vars(text: &str, vars: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (key, value) in vars {
        out = out.replace(&format!("{{{{{key}}}}}"), value);
    }
    out
}

pub async fn render_template(
    env: &Env,
    key: &str,
    vars: &[(String, String)],
    default_subject: &str,
    default_text: &str,
) -> (String, String) {
    let row: Option<TemplateRow> = first(
        env,
        "SELECT key, name, subject, body, enabled, updated_at FROM email_template WHERE key = ? AND enabled = 1",
        &[key.into()],
    )
    .await
    .ok()
    .flatten();
    match row {
        Some(row) => (apply_vars(&row.subject, vars), apply_vars(&row.body, vars)),
        None => (
            apply_vars(default_subject, vars),
            apply_vars(default_text, vars),
        ),
    }
}

pub async fn send_template(
    env: &Env,
    to: &str,
    key: &str,
    vars: &[(String, String)],
    default_subject: &str,
    default_text: &str,
) -> bool {
    let (subject, text) = render_template(env, key, vars, default_subject, default_text).await;
    crate::handlers::push::send_email(env, to, &subject, &text).await
}
