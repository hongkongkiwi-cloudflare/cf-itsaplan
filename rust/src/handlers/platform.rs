use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use worker::wasm_bindgen::JsValue;
use worker::{Env, Fetch, Headers, Method, Request as WorkerRequest, RequestInit};

use crate::error::ApiError;
use crate::util::{all, first, insert, new_id, new_token, normalize_email, run, ApiResponse};
use crate::HttpReq;

type HmacSha256 = Hmac<Sha256>;

fn sign(secret: &str, body: &str) -> String {
    let mut mac = match HmacSha256::new_from_slice(secret.as_bytes()) {
        Ok(m) => m,
        Err(_) => return String::new(),
    };
    mac.update(body.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

// ---------- Webhooks ----------

#[derive(Deserialize)]
struct WebhookRow {
    id: i64,
    url: String,
    secret: String,
    events: String,
}

async fn send_hook(url: &str, secret: &str, event: &str, body: &str) -> Result<i64, String> {
    let signature = sign(secret, body);
    let mut headers = Headers::new();
    let _ = headers.set("content-type", "application/json");
    let _ = headers.set("x-itsaplan-event", event);
    let _ = headers.set("x-itsaplan-signature", &format!("sha256={signature}"));
    let _ = headers.set("user-agent", "itsaplan-webhooks/0.1");
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(JsValue::from_str(body)));
    let request = WorkerRequest::new_with_init(url, &init).map_err(|e| e.to_string())?;
    let resp = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    Ok(resp.status_code() as i64)
}

fn retry_minutes(attempts: i64) -> i64 {
    match attempts {
        1 => 1,
        2 => 5,
        3 => 15,
        _ => 60,
    }
}

async fn record_attempt(
    env: &Env,
    id: i64,
    attempts: i64,
    response_code: Option<i64>,
    error: Option<String>,
) {
    let ok = matches!(response_code, Some(code) if (200..300).contains(&code));
    if ok {
        let _ = run(
            env,
            "UPDATE webhook_delivery SET status = 'delivered', attempts = ?, response_code = ?, error = NULL, next_retry_at = NULL WHERE id = ?",
            &[attempts.into(), response_code.unwrap_or(0).into(), id.into()],
        )
        .await;
        return;
    }
    let exhausted = attempts >= 5;
    let status = if exhausted { "failed" } else { "pending" };
    let delay = format!("+{} minutes", retry_minutes(attempts));
    let _ = run(
        env,
        "UPDATE webhook_delivery SET status = ?, attempts = ?, response_code = ?, error = ?, next_retry_at = CASE WHEN ? >= 5 THEN NULL ELSE strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?) END WHERE id = ?",
        &[
            status.into(),
            attempts.into(),
            response_code.into(),
            error.into(),
            attempts.into(),
            delay.into(),
            id.into(),
        ],
    )
    .await;
}

#[derive(Deserialize)]
struct DeliveryRow {
    id: i64,
    url: String,
    secret: String,
    event: String,
    payload: Option<String>,
    attempts: i64,
    status: String,
}

pub async fn attempt_delivery(env: &Env, id: i64) {
    let row: Option<DeliveryRow> = match first(
        env,
        "SELECT d.id, w.url, w.secret, d.event, d.payload, d.attempts, d.status FROM webhook_delivery d JOIN webhook w ON w.id = d.webhook_id WHERE d.id = ?",
        &[id.into()],
    )
    .await
    {
        Ok(row) => row,
        Err(_) => None,
    };
    let Some(row) = row else { return };
    if row.status == "delivered" || row.status == "failed" {
        return;
    }
    let body = row.payload.unwrap_or_default();
    let attempts = row.attempts + 1;
    match send_hook(&row.url, &row.secret, &row.event, &body).await {
        Ok(code) => record_attempt(env, row.id, attempts, Some(code), None).await,
        Err(err) => record_attempt(env, row.id, attempts, None, Some(err)).await,
    }
}

async fn dispatch_webhooks(env: &Env, project_id: i64, event: &str, data: Value) {
    let hooks: Vec<WebhookRow> = match all(
        env,
        "SELECT id, url, secret, events FROM webhook WHERE project_id = ? AND enabled = 1",
        &[project_id.into()],
    )
    .await
    {
        Ok(rows) => rows,
        Err(_) => return,
    };
    for hook in hooks {
        let listed = serde_json::from_str::<Vec<String>>(&hook.events)
            .map(|items| items.iter().any(|e| e == event || e == "*"))
            .unwrap_or_else(|_| hook.events.contains(event));
        if !listed {
            continue;
        }
        let body = json!({
            "event": event,
            "data": data,
            "createdAt": chrono_like_now(),
        })
        .to_string();
        let id = match insert(
            env,
            "INSERT INTO webhook_delivery (webhook_id, event, status, payload, attempts) VALUES (?, ?, 'pending', ?, 0)",
            &[hook.id.into(), event.into(), body.into()],
        )
        .await
        {
            Ok(id) => id,
            Err(_) => continue,
        };
        attempt_delivery(env, id).await;
    }
}

pub async fn retry_due_webhooks(env: &Env) -> Result<(), ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id FROM webhook_delivery WHERE status = 'pending' AND next_retry_at IS NOT NULL AND next_retry_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now') ORDER BY id LIMIT 50",
        &[],
    )
    .await?;
    for row in rows {
        attempt_delivery(env, row.id).await;
    }
    Ok(())
}

fn chrono_like_now() -> String {
    worker::Date::now().to_string()
}

pub async fn emit_issue_event(env: &Env, project_id: i64, event: &str, issue_id: i64) {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        project_id: i64,
        sequence_number: i64,
        title: String,
        description: String,
        priority: Option<String>,
        column_id: i64,
        assignee_user_id: Option<String>,
        updated_at: String,
    }
    let row: Option<Row> = match first(
        env,
        "SELECT id, project_id, sequence_number, title, description, priority, column_id, assignee_user_id, updated_at FROM issue WHERE id = ?",
        &[issue_id.into()],
    )
    .await
    {
        Ok(row) => row,
        Err(_) => None,
    };
    let Some(row) = row else { return };
    #[derive(Deserialize)]
    struct ProjectRow {
        key: String,
    }
    let project: Option<ProjectRow> = first(
        env,
        "SELECT key FROM project WHERE id = ?",
        &[project_id.into()],
    )
    .await
    .ok()
    .flatten();
    let key = project.map(|p| p.key).unwrap_or_default();
    dispatch_webhooks(
        env,
        project_id,
        event,
        json!({
            "issue": {
                "id": row.id,
                "projectId": row.project_id,
                "identifier": format!("{key}-{}", row.sequence_number),
                "sequenceNumber": row.sequence_number,
                "title": row.title,
                "description": row.description,
                "priority": row.priority,
                "columnId": row.column_id,
                "assigneeUserId": row.assignee_user_id,
                "updatedAt": row.updated_at,
            }
        }),
    )
    .await;
}

pub async fn handle_webhook_event(env: &Env, project_id: i64, event: &str, issue_id: i64) {
    emit_issue_event(env, project_id, event, issue_id).await;
}

// ---------- Link previews ----------

pub fn is_private_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost"
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h == "::1"
        || h == "0.0.0.0"
    {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
        return ip.is_private()
            || ip.is_loopback()
            || ip.is_link_local()
            || ip.is_broadcast()
            || ip.is_unspecified()
            || ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]);
    }
    if h.contains(':') {
        return h.starts_with("fc") || h.starts_with("fd") || h.starts_with("fe80") || h == "::";
    }
    false
}

fn meta_content<'a>(html: &'a str, keys: &[&str]) -> Option<&'a str> {
    let lower = html.to_ascii_lowercase();
    for key in keys {
        let needle = format!("{key}");
        let mut from = 0usize;
        while let Some(pos) = lower[from..].find(&needle) {
            let start = from + pos;
            let tag_end = lower[start..].find('>')? + start;
            let tag = &html[start..tag_end];
            let tag_lower = tag.to_ascii_lowercase();
            if tag_lower.contains("content=") {
                if let Some(cpos) = tag_lower.find("content=") {
                    let rest = &tag[cpos + 8..];
                    let quote = rest.chars().next()?;
                    if quote == '"' || quote == '\'' {
                        let value = &rest[1..];
                        if let Some(end) = value.find(quote) {
                            let cleaned = value[..end].trim();
                            if !cleaned.is_empty() {
                                return Some(cleaned);
                            }
                        }
                    } else if let Some(end) = rest.find(|c: char| c.is_whitespace() || c == '>') {
                        let cleaned = rest[..end].trim();
                        if !cleaned.is_empty() {
                            return Some(cleaned);
                        }
                    }
                }
            }
            from = start + needle.len();
        }
    }
    None
}

fn extract_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = lower[start..].find('>')? + start + 1;
    let end = lower[open_end..].find("</title>")? + open_end;
    let title = html[open_end..end].trim();
    if title.is_empty() {
        None
    } else {
        Some(title.chars().take(300).collect())
    }
}

pub async fn link_preview_fetch(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let url = req
        .query
        .get("url")
        .cloned()
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .ok_or_else(|| ApiError::bad_request("A http(s) \"url\" is required"))?;
    if url.chars().count() > 2000 {
        return Err(ApiError::bad_request("\"url\" is too long"));
    }
    let parsed = worker::Url::parse(&url).map_err(|_| ApiError::bad_request("Invalid URL"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ApiError::bad_request("Invalid URL scheme"));
    }
    let host = parsed.host_str().unwrap_or("");
    if host.is_empty() || is_private_host(host) {
        return Err(ApiError::bad_request(
            "Private or local addresses are not allowed",
        ));
    }
    #[derive(Deserialize)]
    struct Row {
        url: String,
        title: Option<String>,
        description: Option<String>,
        site_name: Option<String>,
        image: Option<String>,
        fetched_at: String,
    }
    let cached: Option<Row> = first(
        env,
        "SELECT url, title, description, site_name, image, fetched_at FROM link_preview WHERE url = ?",
        &[url.clone().into()],
    )
    .await?;
    if let Some(r) = cached {
        return Ok(ApiResponse::ok(json!({
            "url": r.url, "title": r.title, "description": r.description,
            "siteName": r.site_name, "image": r.image, "fetchedAt": r.fetched_at,
        })));
    }
    let mut title: Option<String> = None;
    let mut description: Option<String> = None;
    let mut site_name: Option<String> = None;
    let mut image: Option<String> = None;
    let target_url = parsed.clone();
    if let Ok(resp) = Fetch::Url(target_url).send().await {
        let mut resp = resp;
        let content_type = resp
            .headers()
            .get("content-type")
            .ok()
            .flatten()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if content_type.contains("text/html") {
            if let Ok(text) = resp.text().await {
                let html: String = text.chars().take(200_000).collect();
                title = meta_content(&html, &["property=\"og:title\"", "name=\"twitter:title\""])
                    .map(String::from)
                    .or_else(|| extract_title(&html));
                description = meta_content(
                    &html,
                    &[
                        "property=\"og:description\"",
                        "name=\"twitter:description\"",
                        "name=\"description\"",
                    ],
                )
                .map(String::from);
                site_name = meta_content(&html, &["property=\"og:site_name\""])
                    .map(String::from)
                    .or_else(|| Some(host.to_string()));
                image = meta_content(&html, &["property=\"og:image\"", "name=\"twitter:image\""])
                    .map(String::from);
            }
        }
    }
    if site_name.is_none() {
        site_name = Some(host.to_string());
    }
    let _ = run(
        env,
        "INSERT INTO link_preview (url, title, description, site_name, image, fetched_at) VALUES (?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(url) DO UPDATE SET title = excluded.title, description = excluded.description, site_name = excluded.site_name, image = excluded.image, fetched_at = excluded.fetched_at",
        &[
            url.clone().into(),
            title.clone().into(),
            description.clone().into(),
            site_name.clone().into(),
            image.clone().into(),
        ],
    )
    .await;
    Ok(ApiResponse::ok(json!({
        "url": url, "title": title, "description": description,
        "siteName": site_name, "image": image,
    })))
}

// ---------- SCIM 2.0 ----------

fn scim_json(status: u16, value: &Value) -> ApiResponse {
    ApiResponse::json(status, value).header("content-type", "application/scim+json")
}

fn scim_error(status: u16, detail: &str, scim_type: &str) -> ApiResponse {
    scim_json(
        status,
        &json!({
            "schemas": ["urn:ietf:params:scim:api:messages:2.0:Error"],
            "status": status.to_string(),
            "scimType": scim_type,
            "detail": detail,
        }),
    )
}

fn check_scim_auth(env: &Env, req: &HttpReq) -> bool {
    let Some(expected) = crate::util::var(env, "SCIM_TOKEN").filter(|v| !v.is_empty()) else {
        return false;
    };
    let provided = req
        .header("authorization")
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .unwrap_or("");
    if provided.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in provided.bytes().zip(expected.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[derive(Deserialize)]
struct ScimUserRow {
    id: String,
    name: String,
    email: String,
    username: Option<String>,
    deactivated: i64,
    created_at: String,
    updated_at: String,
}

fn scim_user_json(r: &ScimUserRow) -> Value {
    let username = r.username.clone().unwrap_or_else(|| r.email.clone());
    let mut parts = r.name.splitn(2, ' ');
    let given = parts.next().unwrap_or("");
    let family = parts.next().unwrap_or("");
    json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
        "id": r.id,
        "userName": username,
        "displayName": r.name,
        "name": { "formatted": r.name, "givenName": given, "familyName": family },
        "emails": [{ "value": r.email, "primary": true }],
        "active": r.deactivated == 0,
        "meta": {
            "resourceType": "User",
            "created": r.created_at,
            "lastModified": r.updated_at,
            "location": format!("/scim/v2/Users/{}", r.id),
        }
    })
}

#[derive(Deserialize)]
struct ScimGroupRow {
    id: i64,
    name: String,
    created_at: String,
}

async fn scim_group_json(env: &Env, g: &ScimGroupRow) -> Value {
    #[derive(Deserialize)]
    struct MemberRow {
        id: String,
        display: String,
    }
    let members: Vec<MemberRow> = all(
        env,
        "SELECT u.id AS id, u.name AS display FROM team_member tm JOIN \"user\" u ON u.id = tm.user_id WHERE tm.team_id = ?",
        &[g.id.into()],
    )
    .await
    .unwrap_or_default();
    json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Group"],
        "id": g.id.to_string(),
        "displayName": g.name,
        "members": members.into_iter().map(|m| json!({
            "value": m.id, "display": m.display, "$ref": format!("/scim/v2/Users/{}", m.id)
        })).collect::<Vec<_>>(),
        "meta": {
            "resourceType": "Group",
            "created": g.created_at,
            "location": format!("/scim/v2/Groups/{}", g.id),
        }
    })
}

fn scim_string(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(|v| v.as_str()).map(String::from)
}

fn scim_user_email(body: &Value) -> Option<String> {
    if let Some(emails) = body.get("emails").and_then(|v| v.as_array()) {
        for email in emails {
            if let Some(v) = email.get("value").and_then(|v| v.as_str()) {
                return Some(v.to_string());
            }
        }
    }
    if let Some(v) = body.get("userName").and_then(|v| v.as_str()) {
        if v.contains('@') {
            return Some(v.to_string());
        }
        let emails = body.get("emails").and_then(|v| v.as_array())?;
        return emails
            .first()
            .and_then(|e| e.get("value"))
            .and_then(|v| v.as_str())
            .map(String::from);
    }
    None
}

fn scim_name(body: &Value) -> Option<String> {
    if let Some(name) = body.get("name") {
        if let Some(formatted) = name.get("formatted").and_then(|v| v.as_str()) {
            return Some(formatted.to_string());
        }
        let given = name.get("givenName").and_then(|v| v.as_str()).unwrap_or("");
        let family = name
            .get("familyName")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let joined = format!("{given} {family}").trim().to_string();
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    body.get("displayName")
        .and_then(|v| v.as_str())
        .map(String::from)
}

async fn first_workspace(env: &Env) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
    }
    let row: Option<Row> = first(env, "SELECT id FROM workspace ORDER BY id LIMIT 1", &[]).await?;
    row.map(|r| r.id)
        .ok_or_else(|| ApiError::not_found("Workspace"))
}

/// Routes under `/scim/v2/...`. Returns None when the path is not a SCIM path.
pub async fn handle_scim(env: &Env, req: &HttpReq) -> Option<Result<ApiResponse, ApiError>> {
    let segs: Vec<&str> = req.segments.iter().map(String::as_str).collect();
    if segs.len() < 2 || segs[0] != "scim" || segs[1] != "v2" {
        return None;
    }
    if !check_scim_auth(env, req) {
        return Some(Ok(scim_error(
            401,
            "Invalid SCIM bearer token",
            "invalidFilter",
        )));
    }
    let tail = &segs[2..];
    Some(scim_dispatch(env, req, tail).await)
}

async fn scim_dispatch(env: &Env, req: &HttpReq, tail: &[&str]) -> Result<ApiResponse, ApiError> {
    let method = req.method.as_str();
    match (method, tail) {
        ("GET", ["ServiceProviderConfig"]) => Ok(scim_json(
            200,
            &json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
                "patch": { "supported": true },
                "bulk": { "supported": false, "maxOperations": 0, "maxPayloadSize": 0 },
                "filter": { "supported": true, "maxResults": 200 },
                "changePassword": { "supported": false },
                "sort": { "supported": false },
                "etag": { "supported": false },
                "authenticationSchemes": [{ "type": "oauthbearertoken", "name": "Bearer token", "description": "Instance SCIM token", "primary": true }],
                "meta": { "resourceType": "ServiceProviderConfig" }
            }),
        )),
        ("GET", ["ResourceTypes"]) => Ok(scim_json(
            200,
            &json!({
                "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
                "totalResults": 2,
                "startIndex": 1,
                "itemsPerPage": 2,
                "Resources": [
                    { "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"], "id": "User", "name": "User", "endpoint": "/Users", "schema": "urn:ietf:params:scim:schemas:core:2.0:User", "meta": { "resourceType": "ResourceType" } },
                    { "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"], "id": "Group", "name": "Group", "endpoint": "/Groups", "schema": "urn:ietf:params:scim:schemas:core:2.0:Group", "meta": { "resourceType": "ResourceType" } }
                ]
            }),
        )),
        ("GET", ["ResourceTypes", id]) => Ok(scim_json(
            200,
            &json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"],
                "id": id, "name": id,
                "endpoint": if *id == "User" { "/Users" } else { "/Groups" },
                "schema": if *id == "User" { "urn:ietf:params:scim:schemas:core:2.0:User" } else { "urn:ietf:params:scim:schemas:core:2.0:Group" },
                "meta": { "resourceType": "ResourceType" }
            }),
        )),
        ("GET", ["Schemas"]) => Ok(scim_json(
            200,
            &json!({
                "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
                "totalResults": 2,
                "startIndex": 1,
                "itemsPerPage": 2,
                "Resources": [
                    { "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Schema"], "id": "urn:ietf:params:scim:schemas:core:2.0:User", "name": "User", "description": "User" },
                    { "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Schema"], "id": "urn:ietf:params:scim:schemas:core:2.0:Group", "name": "Group", "description": "Group" }
                ]
            }),
        )),
        ("GET", ["Schemas", id]) => Ok(scim_json(
            200,
            &json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Schema"],
                "id": id, "name": if id.ends_with("Group") { "Group" } else { "User" },
                "description": "SCIM schema"
            }),
        )),
        ("GET", ["Users"]) => {
            let rows: Vec<ScimUserRow> = all(
                env,
                "SELECT id, name, email, username, deactivated, created_at, updated_at FROM \"user\" ORDER BY created_at DESC LIMIT 200",
                &[],
            )
            .await?;
            let total = rows.len();
            Ok(scim_json(
                200,
                &json!({
                    "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
                    "totalResults": total,
                    "startIndex": 1,
                    "itemsPerPage": total,
                    "Resources": rows.iter().map(scim_user_json).collect::<Vec<_>>(),
                }),
            ))
        }
        ("POST", ["Users"]) => {
            let body: Value = crate::util::parse_json(&req.body)?;
            let email = match scim_user_email(&body) {
                Some(e) => match normalize_email(&e) {
                    Ok(e) => e,
                    Err(err) => return Ok(scim_error(400, &err.message, "invalidValue")),
                },
                None => {
                    return Ok(scim_error(
                        400,
                        "userName or emails is required",
                        "invalidValue",
                    ))
                }
            };
            let name = scim_name(&body).unwrap_or_else(|| email.clone());
            let username = scim_string(&body, "userName");
            let id = new_id("u")?;
            let active = body.get("active").and_then(|v| v.as_bool()).unwrap_or(true);
            run(
                env,
                "INSERT INTO \"user\" (id, name, email, username, deactivated) VALUES (?, ?, ?, ?, ?)",
                &[id.clone().into(), name.into(), email.into(), username.into(), (!active).into()],
            )
            .await?;
            let row: Option<ScimUserRow> = first(
                env,
                "SELECT id, name, email, username, deactivated, created_at, updated_at FROM \"user\" WHERE id = ?",
                &[id.into()],
            )
            .await?;
            match row {
                Some(r) => Ok(scim_json(201, &scim_user_json(&r))),
                None => Ok(scim_error(500, "User was not stored", "invalidValue")),
            }
        }
        ("GET", ["Users", id])
        | ("PUT", ["Users", id])
        | ("PATCH", ["Users", id])
        | ("DELETE", ["Users", id]) => {
            let row: Option<ScimUserRow> = first(
                env,
                "SELECT id, name, email, username, deactivated, created_at, updated_at FROM \"user\" WHERE id = ?",
                &[(*id).into()],
            )
            .await?;
            let Some(row) = row else {
                return Ok(scim_error(404, "User not found", "invalidFilter"));
            };
            match method {
                "GET" => Ok(scim_json(200, &scim_user_json(&row))),
                "DELETE" => {
                    run(
                        env,
                        "DELETE FROM \"user\" WHERE id = ?",
                        &[row.id.clone().into()],
                    )
                    .await?;
                    Ok(ApiResponse::no_content())
                }
                "PUT" => {
                    let body: Value = crate::util::parse_json(&req.body)?;
                    let email = scim_user_email(&body)
                        .and_then(|e| normalize_email(&e).ok())
                        .unwrap_or_else(|| row.email.clone());
                    let name = scim_name(&body).unwrap_or_else(|| row.name.clone());
                    let username = scim_string(&body, "userName").or(row.username.clone());
                    let active = body
                        .get("active")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(row.deactivated == 0);
                    run(
                        env,
                        "UPDATE \"user\" SET name = ?, email = ?, username = ?, deactivated = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                        &[name.into(), email.into(), username.into(), (!active).into(), row.id.clone().into()],
                    )
                    .await?;
                    let updated: ScimUserRow = first(env, "SELECT id, name, email, username, deactivated, created_at, updated_at FROM \"user\" WHERE id = ?", &[row.id.clone().into()]).await?.ok_or_else(|| ApiError::internal("user missing"))?;
                    Ok(scim_json(200, &scim_user_json(&updated)))
                }
                "PATCH" => {
                    let body: Value = crate::util::parse_json(&req.body)?;
                    let mut name = row.name.clone();
                    let mut email = row.email.clone();
                    let mut active = row.deactivated == 0;
                    let mut username = row.username.clone();
                    if let Some(s) = scim_string(&body, "userName") {
                        username = Some(s);
                    }
                    if let Some(s) = body.get("displayName").and_then(|v| v.as_str()) {
                        name = s.to_string();
                    }
                    if let Some(s) = scim_name(&body) {
                        if body.get("name").is_some() {
                            name = s;
                        }
                    }
                    if let Some(s) = scim_user_email(&body) {
                        if body.get("emails").is_some() {
                            if let Ok(e) = normalize_email(&s) {
                                email = e;
                            }
                        }
                    }
                    if let Some(a) = body.get("active").and_then(|v| v.as_bool()) {
                        active = a;
                    }
                    if let Some(ops) = body.get("Operations").and_then(|v| v.as_array()) {
                        for op in ops {
                            let path = op
                                .get("path")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let value = op.get("value").cloned().unwrap_or(Value::Null);
                            match path.as_str() {
                                "active" => {
                                    if let Some(a) = value.as_bool() {
                                        active = a;
                                    }
                                }
                                "displayname" | "name.formatted" => {
                                    if let Some(s) = value.as_str() {
                                        name = s.to_string();
                                    }
                                }
                                "username" => {
                                    if let Some(s) = value.as_str() {
                                        username = Some(s.to_string());
                                    }
                                }
                                "emails" => {
                                    if let Some(s) = value
                                        .as_array()
                                        .and_then(|a| a.first())
                                        .and_then(|e| e.get("value"))
                                        .and_then(|v| v.as_str())
                                    {
                                        if let Ok(e) = normalize_email(s) {
                                            email = e;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    run(
                        env,
                        "UPDATE \"user\" SET name = ?, email = ?, username = ?, deactivated = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                        &[name.into(), email.into(), username.into(), (!active).into(), row.id.clone().into()],
                    )
                    .await?;
                    let updated: ScimUserRow = first(env, "SELECT id, name, email, username, deactivated, created_at, updated_at FROM \"user\" WHERE id = ?", &[row.id.clone().into()]).await?.ok_or_else(|| ApiError::internal("user missing"))?;
                    Ok(scim_json(200, &scim_user_json(&updated)))
                }
                _ => unreachable!(),
            }
        }
        ("GET", ["Groups"]) => {
            let rows: Vec<ScimGroupRow> = all(
                env,
                "SELECT id, name, created_at FROM team ORDER BY id",
                &[],
            )
            .await?;
            let mut resources = Vec::new();
            for g in &rows {
                resources.push(scim_group_json(env, g).await);
            }
            Ok(scim_json(
                200,
                &json!({
                    "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
                    "totalResults": resources.len(),
                    "startIndex": 1,
                    "itemsPerPage": resources.len(),
                    "Resources": resources,
                }),
            ))
        }
        ("POST", ["Groups"]) => {
            let body: Value = crate::util::parse_json(&req.body)?;
            let Some(display) = scim_string(&body, "displayName") else {
                return Ok(scim_error(400, "displayName is required", "invalidValue"));
            };
            let workspace_id = first_workspace(env).await?;
            let id = insert(
                env,
                "INSERT INTO team (workspace_id, name, slug) VALUES (?, ?, ?)",
                &[workspace_id.into(), display.into(), new_token(6)?.into()],
            )
            .await?;
            if let Some(members) = body.get("members").and_then(|v| v.as_array()) {
                for m in members {
                    if let Some(uid) = m.get("value").and_then(|v| v.as_str()) {
                        let _ = run(
                            env,
                            "INSERT OR IGNORE INTO team_member (team_id, user_id, role) VALUES (?, ?, 'member')",
                            &[id.into(), uid.into()],
                        )
                        .await;
                    }
                }
            }
            let g: ScimGroupRow = first(
                env,
                "SELECT id, name, created_at FROM team WHERE id = ?",
                &[id.into()],
            )
            .await?
            .ok_or_else(|| ApiError::internal("team missing"))?;
            Ok(scim_json(201, &scim_group_json(env, &g).await))
        }
        ("GET", ["Groups", id])
        | ("PUT", ["Groups", id])
        | ("PATCH", ["Groups", id])
        | ("DELETE", ["Groups", id]) => {
            let gid = match id.parse::<i64>() {
                Ok(v) => v,
                Err(_) => return Ok(scim_error(404, "Group not found", "invalidFilter")),
            };
            let g: Option<ScimGroupRow> = first(
                env,
                "SELECT id, name, created_at FROM team WHERE id = ?",
                &[gid.into()],
            )
            .await?;
            let Some(g) = g else {
                return Ok(scim_error(404, "Group not found", "invalidFilter"));
            };
            match method {
                "GET" => Ok(scim_json(200, &scim_group_json(env, &g).await)),
                "DELETE" => {
                    run(env, "DELETE FROM team WHERE id = ?", &[gid.into()]).await?;
                    Ok(ApiResponse::no_content())
                }
                "PUT" | "PATCH" => {
                    let body: Value = crate::util::parse_json(&req.body)?;
                    if let Some(display) =
                        scim_string(&body, "displayName").or_else(|| scim_string(&body, "name"))
                    {
                        run(
                            env,
                            "UPDATE team SET name = ? WHERE id = ?",
                            &[display.clone().into(), gid.into()],
                        )
                        .await?;
                        let _ = display;
                    }
                    let replace_members = method == "PUT";
                    let members = body.get("members").and_then(|v| v.as_array()).cloned();
                    if let Some(members) = members {
                        if replace_members {
                            run(
                                env,
                                "DELETE FROM team_member WHERE team_id = ?",
                                &[gid.into()],
                            )
                            .await?;
                        }
                        for m in members {
                            let uid = m.get("value").and_then(|v| v.as_str()).unwrap_or("");
                            if uid.is_empty() {
                                continue;
                            }
                            run(
                                env,
                                "INSERT OR IGNORE INTO team_member (team_id, user_id, role, source) VALUES (?, ?, 'member', 'scim')",
                                &[gid.into(), uid.into()],
                            )
                            .await?;
                        }
                    }
                    if let Some(ops) = body.get("Operations").and_then(|v| v.as_array()) {
                        for op in ops {
                            let op_name = op
                                .get("op")
                                .and_then(|v| v.as_str())
                                .unwrap_or("replace")
                                .to_ascii_lowercase();
                            let path = op.get("path").and_then(|v| v.as_str()).unwrap_or("");
                            let value = op.get("value").cloned().unwrap_or(Value::Null);
                            if path.eq_ignore_ascii_case("displayName") {
                                if let Some(name) = value.as_str() {
                                    run(
                                        env,
                                        "UPDATE team SET name = ? WHERE id = ?",
                                        &[name.into(), gid.into()],
                                    )
                                    .await?;
                                }
                            } else if path.eq_ignore_ascii_case("members")
                                || path.starts_with("members[")
                            {
                                if op_name == "remove" {
                                    let uid = path
                                        .split('"')
                                        .nth(3)
                                        .map(String::from)
                                        .or_else(|| {
                                            value
                                                .get("value")
                                                .and_then(|v| v.as_str())
                                                .map(String::from)
                                        })
                                        .or_else(|| path.rsplit('/').next().map(String::from));
                                    if let Some(uid) = uid {
                                        run(env, "DELETE FROM team_member WHERE team_id = ? AND user_id = ?", &[gid.into(), uid.into()]).await?;
                                    }
                                } else if let Some(items) = value.as_array() {
                                    for m in items {
                                        if let Some(uid) = m.get("value").and_then(|v| v.as_str()) {
                                            run(env, "INSERT OR IGNORE INTO team_member (team_id, user_id, role, source) VALUES (?, ?, 'member', 'scim')", &[gid.into(), uid.into()]).await?;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let g: ScimGroupRow = first(
                        env,
                        "SELECT id, name, created_at FROM team WHERE id = ?",
                        &[gid.into()],
                    )
                    .await?
                    .ok_or_else(|| ApiError::internal("team missing"))?;
                    Ok(scim_json(200, &scim_group_json(env, &g).await))
                }
                _ => unreachable!(),
            }
        }
        _ => Ok(scim_error(404, "Resource not found", "invalidFilter")),
    }
}
