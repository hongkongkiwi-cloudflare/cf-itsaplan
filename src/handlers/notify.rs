use serde::Deserialize;
use serde_json::{json, Value};
use worker::wasm_bindgen::JsValue;
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

use crate::access::ProjectAccess;
use crate::auth::AuthUser;
use crate::util::{all, first, run};

pub fn extract_handles(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() {
                let c = bytes[end] as char;
                if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' {
                    end += 1;
                } else {
                    break;
                }
            }
            if end > start {
                let handle = text[start..end].trim_end_matches('.').to_lowercase();
                if !handle.is_empty() && !out.contains(&handle) {
                    out.push(handle);
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

pub async fn resolve_mentions(env: &Env, project_id: i64, text: &str) -> Vec<String> {
    let handles = extract_handles(text);
    if handles.is_empty() {
        return Vec::new();
    }
    #[derive(Deserialize)]
    struct Row {
        id: String,
        username: Option<String>,
        name: String,
        email: String,
    }
    let members: Vec<Row> = all(
        env,
        "SELECT u.id, u.username, u.name, u.email FROM project_member pm JOIN \"user\" u ON u.id = pm.user_id WHERE pm.project_id = ?",
        &[project_id.into()],
    )
    .await
    .unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for handle in handles {
        for member in &members {
            let matches = member
                .username
                .as_deref()
                .map(|u| u.to_lowercase() == handle)
                .unwrap_or(false)
                || member.name.to_lowercase() == handle
                || member
                    .email
                    .split('@')
                    .next()
                    .map(|p| p.to_lowercase() == handle)
                    .unwrap_or(false);
            if matches && !out.contains(&member.id) {
                out.push(member.id.clone());
            }
        }
    }
    out
}

pub async fn is_project_member(env: &Env, project_id: i64, user_id: &str) -> bool {
    #[derive(Deserialize)]
    struct Row {
        n: i64,
    }
    first::<Row>(
        env,
        "SELECT COUNT(*) AS n FROM project_member WHERE project_id = ? AND user_id = ?",
        &[project_id.into(), user_id.into()],
    )
    .await
    .ok()
    .flatten()
    .map(|r| r.n > 0)
    .unwrap_or(false)
}

async fn auto_watch(env: &Env, project_id: i64, issue_id: i64, user_ids: &[String]) {
    for user_id in user_ids {
        if !is_project_member(env, project_id, user_id).await {
            continue;
        }
        let _ = run(
            env,
            "INSERT OR IGNORE INTO issue_watcher (issue_id, user_id) VALUES (?, ?)",
            &[issue_id.into(), user_id.clone().into()],
        )
        .await;
    }
}

async fn watcher_ids(env: &Env, project_id: i64, issue_id: i64) -> Vec<String> {
    #[derive(Deserialize)]
    struct Row {
        user_id: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT w.user_id FROM issue_watcher w JOIN project_member pm ON pm.user_id = w.user_id AND pm.project_id = ? WHERE w.issue_id = ?",
        &[project_id.into(), issue_id.into()],
    )
    .await
    .unwrap_or_default();
    rows.into_iter().map(|r| r.user_id).collect()
}

async fn create_rows(
    env: &Env,
    project_id: i64,
    issue_id: i64,
    actor: &AuthUser,
    kind: &str,
    title: &str,
    body: &str,
    recipients: &[String],
) {
    let mut any = false;
    for user_id in recipients {
        if user_id == &actor.id {
            continue;
        }
        if !is_project_member(env, project_id, user_id).await {
            continue;
        }
        if crate::handlers::extras::create_notification(
            env,
            user_id,
            kind,
            Some(issue_id),
            Some(project_id),
            Some(&actor.id),
            title,
            body,
        )
        .await
        .is_ok()
        {
            any = true;
            let _ = crate::handlers::extras::bump_inbox(env, project_id, user_id).await;
            deliver_user(env, user_id, title, body).await;
        }
    }
    if any {
        deliver_integrations(env, project_id, title, body).await;
    }
}

async fn channel_allowed(env: &Env, user_id: &str, channel: &str) -> bool {
    #[derive(Deserialize)]
    struct Row {
        preferences: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT preferences FROM user_preference WHERE user_id = ?",
        &[user_id.into()],
    )
    .await
    .ok()
    .flatten();
    let Some(row) = row else { return true };
    let prefs: Value = serde_json::from_str(&row.preferences).unwrap_or_else(|_| json!({}));
    let keys: [&str; 2] = match channel {
        "email" => ["emailNotifications", "email"],
        _ => ["pushNotifications", "push"],
    };
    for key in keys {
        if let Some(value) = prefs.get(key).and_then(|v| v.as_bool()) {
            if !value {
                return false;
            }
        }
    }
    true
}

pub async fn deliver_user(env: &Env, user_id: &str, title: &str, body: &str) {
    if channel_allowed(env, user_id, "push").await {
        crate::handlers::push::send_to_user(env, user_id, title, body).await;
    }
    if channel_allowed(env, user_id, "email").await
        && crate::handlers::push::email_configured(env).await
    {
        #[derive(Deserialize)]
        struct Row {
            name: String,
            email: String,
        }
        let row: Option<Row> = first(
            env,
            "SELECT name, email FROM \"user\" WHERE id = ?",
            &[user_id.into()],
        )
        .await
        .ok()
        .flatten();
        if let Some(row) = row {
            let text = if body.is_empty() {
                title.to_string()
            } else {
                format!("{title}\n\n{body}")
            };
            let vars = vec![
                ("name".to_string(), row.name.clone()),
                ("title".to_string(), title.to_string()),
                ("body".to_string(), body.to_string()),
            ];
            crate::handlers::email_templates::send_template(
                env,
                &row.email,
                "notification",
                &vars,
                title,
                &text,
            )
            .await;
        }
    }
}

fn config_str(config: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = config.get(*key).and_then(|v| v.as_str()) {
            if !value.trim().is_empty() {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

async fn post_json(url: &str, payload: Value) {
    let body = payload.to_string();
    let mut headers = Headers::new();
    let _ = headers.set("content-type", "application/json");
    let _ = headers.set("user-agent", "itsaplan-worker/0.1");
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(JsValue::from_str(&body)));
    if let Ok(request) = Request::new_with_init(url, &init) {
        let _ = Fetch::Request(request).send().await;
    }
}

pub async fn send_integration_message(provider: &str, config: &Value, text: &str) -> bool {
    let provider = provider.to_lowercase();
    if provider.contains("slack")
        || provider.contains("discord")
        || provider.contains("mattermost")
        || provider.contains("webhook")
    {
        if let Some(url) = config_str(config, &["webhookUrl", "webhook_url", "url"]) {
            if provider.contains("discord") {
                post_json(&url, json!({ "content": text })).await;
            } else {
                post_json(&url, json!({ "text": text })).await;
            }
            return true;
        }
        return false;
    }
    if provider.contains("telegram") {
        let token = config_str(config, &["botToken", "bot_token", "token"]);
        let chat = config_str(config, &["chatId", "chat_id"]);
        if let (Some(token), Some(chat)) = (token, chat) {
            let url = format!("https://api.telegram.org/bot{token}/sendMessage");
            post_json(
                &url,
                json!({ "chat_id": chat, "text": text, "disable_web_page_preview": true }),
            )
            .await;
            return true;
        }
    }
    false
}

async fn deliver_integrations(env: &Env, project_id: i64, title: &str, body: &str) {
    #[derive(Deserialize)]
    struct TeamRow {
        team_id: i64,
    }
    let team: Option<TeamRow> = first(
        env,
        "SELECT team_id FROM project WHERE id = ?",
        &[project_id.into()],
    )
    .await
    .ok()
    .flatten();
    let Some(team) = team else { return };
    #[derive(Deserialize)]
    struct Row {
        provider: String,
        config: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT provider, config FROM integration WHERE team_id = ?",
        &[team.team_id.into()],
    )
    .await
    .unwrap_or_default();
    let text = if body.is_empty() {
        title.to_string()
    } else {
        format!("{title}\n{body}")
    };
    for row in rows {
        let config: Value = serde_json::from_str(&row.config).unwrap_or_else(|_| json!({}));
        send_integration_message(&row.provider, &config, &text).await;
    }
}

pub async fn on_issue_assigned(
    env: &Env,
    access: &ProjectAccess,
    issue_id: i64,
    actor: &AuthUser,
    issue_label: &str,
    assignee: &str,
) {
    auto_watch(env, access.project.id, issue_id, &[assignee.to_string()]).await;
    if assignee == actor.id {
        return;
    }
    let title = format!("{} assigned you {}", actor.name, issue_label);
    create_rows(
        env,
        access.project.id,
        issue_id,
        actor,
        "assigned",
        &title,
        "",
        &[assignee.to_string()],
    )
    .await;
}

pub async fn on_issue_status_changed(
    env: &Env,
    access: &ProjectAccess,
    issue_id: i64,
    actor: &AuthUser,
    issue_label: &str,
    new_column: &str,
) {
    let watchers = watcher_ids(env, access.project.id, issue_id).await;
    let title = format!("{} moved {} to {}", actor.name, issue_label, new_column);
    create_rows(
        env,
        access.project.id,
        issue_id,
        actor,
        "state_changed",
        &title,
        "",
        &watchers,
    )
    .await;
}

pub async fn on_issue_mentions(
    env: &Env,
    access: &ProjectAccess,
    issue_id: i64,
    actor: &AuthUser,
    text: &str,
) {
    let mentions = resolve_mentions(env, access.project.id, text).await;
    if mentions.is_empty() {
        return;
    }
    auto_watch(env, access.project.id, issue_id, &mentions).await;
    let title = format!("{} mentioned you", actor.name);
    create_rows(
        env,
        access.project.id,
        issue_id,
        actor,
        "mentioned",
        &title,
        &text.chars().take(200).collect::<String>(),
        &mentions,
    )
    .await;
}

pub async fn on_comment(
    env: &Env,
    access: &ProjectAccess,
    issue_id: i64,
    issue_label: &str,
    actor: &AuthUser,
    text: &str,
) {
    let mentions = resolve_mentions(env, access.project.id, text).await;
    let mut subscribe = mentions.clone();
    subscribe.push(actor.id.clone());
    auto_watch(env, access.project.id, issue_id, &subscribe).await;

    let preview: String = text.chars().take(200).collect();
    if !mentions.is_empty() {
        let title = format!("{} mentioned you in {}", actor.name, issue_label);
        create_rows(
            env,
            access.project.id,
            issue_id,
            actor,
            "mentioned",
            &title,
            &preview,
            &mentions,
        )
        .await;
    }

    let watchers = watcher_ids(env, access.project.id, issue_id).await;
    let others: Vec<String> = watchers
        .into_iter()
        .filter(|id| !mentions.contains(id))
        .collect();
    if !others.is_empty() {
        let title = format!("{} commented on {}", actor.name, issue_label);
        create_rows(
            env,
            access.project.id,
            issue_id,
            actor,
            "commented",
            &title,
            &preview,
            &others,
        )
        .await;
    }
}
