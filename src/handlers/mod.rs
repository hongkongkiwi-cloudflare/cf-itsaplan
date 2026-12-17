pub mod account;
pub mod background;
pub mod docs;
pub mod email_templates;
pub mod extras;
pub mod fields;
pub mod git;
pub mod god;
pub mod issues;
pub mod notify;
pub mod oauth;
pub mod openapi;
pub mod passkey;
pub mod platform;
pub mod projects;
pub mod push;
pub mod runtime;
pub mod sync;
pub mod tenants;
pub mod workspaces;

use serde::Deserialize;
use worker::Env;

use crate::error::ApiError;
use crate::util::{first, run, Val};

pub fn one_of(field: &str, value: &str, allowed: &[&str]) -> Result<String, ApiError> {
    if allowed.contains(&value) {
        Ok(value.to_string())
    } else {
        Err(ApiError::bad_request(format!(
            "\"{field}\" must be one of: {}",
            allowed.join(", ")
        )))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserLookupRow {
    pub id: String,
    pub name: String,
    pub email: String,
    pub username: Option<String>,
    pub image: Option<String>,
}

pub async fn find_user_by_email(env: &Env, email: &str) -> Result<Option<UserLookupRow>, ApiError> {
    first(
        env,
        "SELECT id, name, email, username, image FROM \"user\" WHERE lower(email) = lower(?)",
        &[email.into()],
    )
    .await
}

pub async fn find_user_by_id(env: &Env, user_id: &str) -> Result<Option<UserLookupRow>, ApiError> {
    first(
        env,
        "SELECT id, name, email, username, image FROM \"user\" WHERE id = ?",
        &[user_id.into()],
    )
    .await
}

pub async fn record_activity(
    env: &Env,
    issue_id: i64,
    actor_user_id: &str,
    action: &str,
    subject: Option<&str>,
    payload: Option<serde_json::Value>,
) -> Result<(), ApiError> {
    let payload_text = payload.map(|p| p.to_string());
    run(
        env,
        "INSERT INTO issue_activity (issue_id, actor_user_id, action, subject, payload) VALUES (?, ?, ?, ?, ?)",
        &[
            issue_id.into(),
            actor_user_id.into(),
            action.into(),
            Val::from(subject),
            Val::from(payload_text),
        ],
    )
    .await?;
    Ok(())
}

pub async fn bump_scope(env: &Env, scope: &str, project_id: i64) -> Result<(), ApiError> {
    run(
        env,
        "INSERT INTO revision (scope, project_id, rev) VALUES (?, ?, 1) ON CONFLICT(scope) DO UPDATE SET rev = rev + 1",
        &[scope.into(), project_id.into()],
    )
    .await?;
    Ok(())
}
