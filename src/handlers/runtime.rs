use std::collections::HashMap;
use std::time::Duration;

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use worker::{Date, Delay, Env, Headers, Response, ResponseBuilder};

use crate::access::{accessible_projects, resolve_project_key};
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::handlers::{docs, extras, fields, issues, projects, UserLookupRow};
use crate::util::{
    all, changes, first, insert, parse_json, require_optional_text, require_text, run, ApiResponse,
};
use crate::HttpReq;

fn body_json(req: &HttpReq) -> Result<Value, ApiError> {
    parse_json::<Value>(&req.body)
}

#[derive(Debug, Deserialize)]
pub struct AgentAuthRow {
    pub id: i64,
    pub team_id: i64,
    pub name: String,
    pub description: String,
    pub provider: String,
    pub model: String,
    pub instructions: String,
    pub enabled: i64,
}

fn bearer(req: &HttpReq) -> Option<String> {
    if let Some(key) = req.header("x-agent-key") {
        return Some(key.trim().to_string());
    }
    req.header("authorization")
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(|s| s.trim().to_string())
}

pub async fn require_agent(env: &Env, req: &HttpReq) -> Result<AgentAuthRow, ApiError> {
    let token = bearer(req).ok_or_else(ApiError::unauthorized)?;
    let hash = crate::auth::sha256_hex(token.as_bytes());
    let agent: Option<AgentAuthRow> = first(
        env,
        "SELECT id, team_id, name, description, provider, model, instructions, enabled FROM agent WHERE api_key_hash = ?",
        &[hash.into()],
    )
    .await?;
    let agent = agent.ok_or_else(ApiError::unauthorized)?;
    if agent.enabled == 0 {
        return Err(ApiError::forbidden("The agent is disabled"));
    }
    Ok(agent)
}

pub async fn agent_claim(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let agent = require_agent(env, req).await?;
    #[derive(Deserialize)]
    struct MsgRow {
        id: i64,
        project_id: Option<i64>,
        user_id: Option<String>,
        content: String,
        created_at: String,
    }
    let msg: Option<MsgRow> = first(
        env,
        "SELECT id, project_id, user_id, content, created_at FROM agent_chat_message WHERE agent_id = ? AND role = 'user' AND status = 'queued' ORDER BY id LIMIT 1",
        &[agent.id.into()],
    )
    .await?;
    let msg = match msg {
        Some(m) => m,
        None => return Ok(ApiResponse::no_content()),
    };
    run(
        env,
        "UPDATE agent_chat_message SET status = 'running' WHERE id = ?",
        &[msg.id.into()],
    )
    .await?;
    #[derive(Deserialize)]
    struct ProjRow {
        key: String,
        name: String,
        description: String,
    }
    let project = match msg.project_id {
        Some(pid) => {
            #[derive(Deserialize)]
            struct Row {
                id: i64,
                key: String,
                name: String,
                description: String,
            }
            let _ = pid;
            None::<ProjRow>
        }
        None => None,
    };
    let _ = project;
    let project_info: Option<Value> = match msg.project_id {
        Some(pid) => {
            #[derive(Deserialize)]
            struct Row {
                id: i64,
                key: String,
                name: String,
                description: String,
            }
            let row: Option<Row> = first(
                env,
                "SELECT id, key, name, description FROM project WHERE id = ?",
                &[pid.into()],
            )
            .await?;
            row.map(|r| json!({ "id": r.id, "key": r.key, "name": r.name, "description": r.description }))
        }
        None => None,
    };
    Ok(ApiResponse::ok(json!({
        "message": {
            "id": msg.id,
            "projectId": msg.project_id,
            "userId": msg.user_id,
            "content": msg.content,
            "createdAt": msg.created_at,
        },
        "agent": {
            "id": agent.id,
            "name": agent.name,
            "description": agent.description,
            "provider": agent.provider,
            "model": agent.model,
            "instructions": agent.instructions,
        },
        "project": project_info,
    })))
}

async fn agent_message(
    env: &Env,
    agent_id: i64,
    message_id: i64,
) -> Result<Option<Value>, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        status: String,
        content: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT id, status, content FROM agent_chat_message WHERE id = ? AND agent_id = ?",
        &[message_id.into(), agent_id.into()],
    )
    .await?;
    Ok(row.map(|r| json!({ "id": r.id, "status": r.status, "content": r.content })))
}

pub async fn agent_heartbeat(
    env: &Env,
    req: &HttpReq,
    message_id: i64,
) -> Result<ApiResponse, ApiError> {
    let agent = require_agent(env, req).await?;
    let result = run(
        env,
        "UPDATE agent_chat_message SET status = 'running' WHERE id = ? AND agent_id = ?",
        &[message_id.into(), agent.id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Chat message"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn agent_event(
    env: &Env,
    req: &HttpReq,
    message_id: i64,
) -> Result<ApiResponse, ApiError> {
    let agent = require_agent(env, req).await?;
    if agent_message(env, agent.id, message_id).await?.is_none() {
        return Err(ApiError::not_found("Chat message"));
    }
    let body = body_json(req)?;
    let kind = body
        .get("kind")
        .or_else(|| body.get("type"))
        .and_then(|v| v.as_str())
        .unwrap_or("event")
        .to_string();
    let data = body.get("data").cloned().unwrap_or(body).to_string();
    let id = insert(
        env,
        "INSERT INTO agent_chat_event (message_id, kind, data) VALUES (?, ?, ?)",
        &[message_id.into(), kind.into(), data.into()],
    )
    .await?;
    Ok(ApiResponse::created(
        json!({ "id": id, "messageId": message_id }),
    ))
}

pub async fn agent_result(
    env: &Env,
    req: &HttpReq,
    message_id: i64,
) -> Result<ApiResponse, ApiError> {
    let agent = require_agent(env, req).await?;
    let msg = agent_message(env, agent.id, message_id).await?;
    if msg.is_none() {
        return Err(ApiError::not_found("Chat message"));
    }
    let body = body_json(req)?;
    let content = require_optional_text(
        "content",
        &body
            .get("content")
            .and_then(|v| v.as_str())
            .map(String::from),
        50_000,
    )?
    .unwrap_or_default();
    let failed = body
        .get("status")
        .and_then(|v| v.as_str())
        .map(|s| s == "failed" || s == "error")
        .unwrap_or(false);
    #[derive(Deserialize)]
    struct Row {
        project_id: Option<i64>,
    }
    let row: Option<Row> = first(
        env,
        "SELECT project_id FROM agent_chat_message WHERE id = ?",
        &[message_id.into()],
    )
    .await?;
    let project_id = row.and_then(|r| r.project_id);
    let assistant_id = insert(
        env,
        "INSERT INTO agent_chat_message (agent_id, project_id, role, content, status, reply_to_id) VALUES (?, ?, 'assistant', ?, ?, ?)",
        &[
            agent.id.into(),
            project_id.into(),
            content.clone().into(),
            if failed { "failed" } else { "done" }.into(),
            message_id.into(),
        ],
    )
    .await?;
    run(
        env,
        "UPDATE agent_chat_message SET status = ? WHERE id = ?",
        &[
            if failed { "failed" } else { "done" }.into(),
            message_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": assistant_id,
        "replyToId": message_id,
        "content": content,
        "status": if failed { "failed" } else { "done" },
    })))
}

// External invocation: an agent API key queues a chat message in a project.
pub async fn agent_invoke(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let agent = require_agent(env, req).await?;
    let body = body_json(req)?;
    let content = require_optional_text(
        "content",
        &body
            .get("content")
            .and_then(|v| v.as_str())
            .map(String::from),
        50_000,
    )?
    .ok_or_else(|| ApiError::bad_request("content is required"))?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
    }
    let project_id = match body.get("projectId").and_then(|v| v.as_i64()).or_else(|| {
        body.get("projectId")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
    }) {
        Some(id) => id,
        None => {
            let key = body
                .get("projectKey")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("projectId or projectKey is required"))?;
            let row: Option<Row> = first(
                env,
                "SELECT p.id FROM project p JOIN team t ON t.id = p.team_id WHERE p.key = ? AND t.id = ? ORDER BY p.id LIMIT 1",
                &[key.into(), agent.team_id.into()],
            )
            .await?;
            row.map(|r| r.id)
                .ok_or_else(|| ApiError::not_found("Project"))?
        }
    };
    #[derive(Deserialize)]
    struct Check {
        n: i64,
    }
    let check: Option<Check> = first(
        env,
        "SELECT COUNT(*) AS n FROM agent_project WHERE agent_id = ? AND project_id = ?",
        &[agent.id.into(), project_id.into()],
    )
    .await?;
    if check.map(|c| c.n == 0).unwrap_or(true) {
        return Err(ApiError::forbidden(
            "The agent is not assigned to this project",
        ));
    }
    let message_id = insert(
        env,
        "INSERT INTO agent_chat_message (agent_id, project_id, user_id, role, content, status) VALUES (?, ?, NULL, 'user', ?, 'queued')",
        &[agent.id.into(), project_id.into(), content.into()],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": message_id,
        "agentId": agent.id,
        "projectId": project_id,
        "status": "queued",
    })))
}

pub async fn list_chat_events(
    env: &Env,
    user: &AuthUser,
    project_key: &str,
    agent_id: i64,
    message_id: i64,
) -> Result<ApiResponse, ApiError> {
    let access = resolve_project_key(env, user, project_key).await?;
    access.require("ai_agents", "read")?;
    #[derive(Deserialize)]
    struct MsgRow {
        id: i64,
        status: String,
        content: String,
        role: String,
    }
    let msg: Option<MsgRow> = first(
        env,
        "SELECT id, status, content, role FROM agent_chat_message WHERE id = ? AND agent_id = ? AND project_id = ?",
        &[message_id.into(), agent_id.into(), access.project.id.into()],
    )
    .await?;
    let msg = msg.ok_or_else(|| ApiError::not_found("Chat message"))?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        kind: String,
        data: String,
        created_at: String,
    }
    let events: Vec<Row> = all(
        env,
        "SELECT id, kind, data, created_at FROM agent_chat_event WHERE message_id = ? ORDER BY id",
        &[message_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "message": { "id": msg.id, "status": msg.status, "content": msg.content, "role": msg.role },
        "events": events.into_iter().map(|e| json!({
            "id": e.id, "kind": e.kind,
            "data": serde_json::from_str::<Value>(&e.data).unwrap_or(Value::Null),
            "createdAt": e.created_at,
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct StreamEventRow {
    id: i64,
    kind: String,
    data: String,
    created_at: String,
}

struct AgentStreamState {
    env: Env,
    message_id: i64,
    last_id: i64,
    started_ms: i64,
    done: bool,
}

fn sse_response<S>(stream: S) -> Result<Response, ApiError>
where
    S: futures_util::Stream<Item = worker::Result<Vec<u8>>> + 'static,
{
    let headers = Headers::new();
    let _ = headers.set("content-type", "text/event-stream; charset=utf-8");
    let _ = headers.set("cache-control", "no-cache");
    let _ = headers.set("connection", "keep-alive");
    let _ = headers.set("x-accel-buffering", "no");
    ResponseBuilder::new()
        .with_headers(headers)
        .from_stream(stream)
        .map_err(|e| ApiError::internal(format!("stream: {e}")))
}

fn agent_event_stream(
    state: AgentStreamState,
) -> impl futures_util::Stream<Item = worker::Result<Vec<u8>>> {
    futures_util::stream::unfold(state, |mut st| async move {
        if st.done {
            return None;
        }
        let now = Date::now().as_millis() as i64;
        if now - st.started_ms > 30 * 60 * 1000 {
            st.done = true;
            return Some((Ok(b": timeout\n\n".to_vec()), st));
        }
        let rows: Vec<StreamEventRow> = all(
            &st.env,
            "SELECT id, kind, data, created_at FROM agent_chat_event WHERE message_id = ? AND id > ? ORDER BY id LIMIT 100",
            &[st.message_id.into(), st.last_id.into()],
        )
        .await
        .unwrap_or_default();
        let mut chunk = String::new();
        for row in rows {
            st.last_id = row.id;
            let payload = json!({
                "id": row.id,
                "messageId": st.message_id,
                "kind": row.kind,
                "data": serde_json::from_str::<Value>(&row.data).unwrap_or(Value::Null),
                "createdAt": row.created_at,
            });
            chunk.push_str(&format!("id: {}\ndata: {}\n\n", row.id, payload));
            if row.kind == "result" || row.kind == "error" {
                st.done = true;
            }
        }
        if !st.done {
            let status: Option<Value> = first(
                &st.env,
                "SELECT status FROM agent_chat_message WHERE id = ?",
                &[st.message_id.into()],
            )
            .await
            .ok()
            .flatten();
            if let Some(status) =
                status.and_then(|v| v.get("status").and_then(|s| s.as_str()).map(String::from))
            {
                if matches!(status.as_str(), "done" | "failed" | "canceled") {
                    st.done = true;
                }
            }
        }
        if chunk.is_empty() && !st.done {
            Delay::from(Duration::from_millis(500)).await;
            return Some((Ok(b": ping\n\n".to_vec()), st));
        }
        if chunk.is_empty() {
            return None;
        }
        Some((Ok(chunk.into_bytes()), st))
    })
}

pub async fn stream_chat_events(
    env: &Env,
    user: &AuthUser,
    project_key: &str,
    agent_id: i64,
    message_id: i64,
    after: i64,
) -> Result<ApiResponse, ApiError> {
    let access = resolve_project_key(env, user, project_key).await?;
    access.require("ai_agents", "read")?;
    #[derive(Deserialize)]
    struct AgentRow {
        id: i64,
    }
    let agent: Option<AgentRow> = first(
        env,
        "SELECT id FROM agent WHERE id = ? AND team_id = ?",
        &[agent_id.into(), access.project.team_id.into()],
    )
    .await?;
    if agent.is_none() {
        return Err(ApiError::not_found("Agent"));
    }
    #[derive(Deserialize)]
    struct MsgRow {
        id: i64,
    }
    let msg: Option<MsgRow> = first(
        env,
        "SELECT id FROM agent_chat_message WHERE id = ? AND agent_id = ? AND project_id = ?",
        &[message_id.into(), agent_id.into(), access.project.id.into()],
    )
    .await?;
    if msg.is_none() {
        return Err(ApiError::not_found("Chat message"));
    }
    let state = AgentStreamState {
        env: env.clone(),
        message_id,
        last_id: after.max(0),
        started_ms: Date::now().as_millis() as i64,
        done: false,
    };
    let response = sse_response(agent_event_stream(state))?;
    Ok(ApiResponse::no_content().streaming(response))
}

pub async fn cancel_chat(
    env: &Env,
    user: &AuthUser,
    project_key: &str,
    agent_id: i64,
    message_id: i64,
) -> Result<ApiResponse, ApiError> {
    let access = resolve_project_key(env, user, project_key).await?;
    access.require("ai_agents", "read")?;
    #[derive(Deserialize)]
    struct AgentRow {
        id: i64,
    }
    let agent: Option<AgentRow> = first(
        env,
        "SELECT id FROM agent WHERE id = ? AND team_id = ?",
        &[agent_id.into(), access.project.team_id.into()],
    )
    .await?;
    if agent.is_none() {
        return Err(ApiError::not_found("Agent"));
    }
    #[derive(Deserialize)]
    struct MsgRow {
        id: i64,
        status: String,
    }
    let msg: Option<MsgRow> = first(
        env,
        "SELECT id, status FROM agent_chat_message WHERE id = ? AND agent_id = ? AND project_id = ?",
        &[message_id.into(), agent_id.into(), access.project.id.into()],
    )
    .await?;
    let msg = msg.ok_or_else(|| ApiError::not_found("Chat message"))?;
    if !matches!(msg.status.as_str(), "queued" | "running") {
        return Ok(ApiResponse::no_content());
    }
    let result = run(
        env,
        "UPDATE agent_chat_message SET status = 'canceled' WHERE id = ? AND agent_id = ? AND project_id = ? AND status IN ('queued', 'running')",
        &[message_id.into(), agent_id.into(), access.project.id.into()],
    )
    .await?;
    if changes(&result) > 0 {
        let _ = insert(
            env,
            "INSERT INTO agent_chat_event (message_id, kind, data) VALUES (?, 'status', ?)",
            &[
                message_id.into(),
                json!({ "status": "canceled" }).to_string().into(),
            ],
        )
        .await;
    }
    Ok(ApiResponse::no_content())
}

// ---------- MCP (JSON-RPC over HTTP) ----------

fn dummy_req_query(body: Value, query: HashMap<String, String>) -> HttpReq {
    let mut req = dummy_req(body);
    req.query = query;
    req
}

fn dummy_req(body: Value) -> HttpReq {
    HttpReq {
        method: "POST".into(),
        path: String::new(),
        segments: Vec::new(),
        query: HashMap::new(),
        headers: HashMap::new(),
        body: body.to_string().into_bytes(),
        origin: String::new(),
        secure: true,
    }
}

fn project_arg(args: &Value) -> Result<&str, ApiError> {
    args.get("projectKey")
        .or_else(|| args.get("project"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("projectKey is required"))
}

fn issue_arg(args: &Value) -> Result<i64, ApiError> {
    args.get("issueId")
        .or_else(|| args.get("id"))
        .and_then(|v| v.as_i64())
        .ok_or_else(|| ApiError::bad_request("issueId is required"))
}

pub async fn mcp_tool(
    env: &Env,
    user: &AuthUser,
    name: &str,
    args: &Value,
) -> Result<Value, ApiError> {
    match name {
        "list_projects" => {
            let projects = accessible_projects(env, user).await?;
            Ok(json!(projects
                .into_iter()
                .map(|p| json!({
                    "id": p.project.id,
                    "key": p.project.key,
                    "pathKey": p.path_key(),
                    "name": p.project.name,
                    "description": p.project.description,
                    "teamId": p.project.team_id,
                }))
                .collect::<Vec<_>>()))
        }
        "list_issues" => {
            let key = args
                .get("projectKey")
                .or_else(|| args.get("project"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("projectKey is required"))?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = issues::list_issues(env, &access, &dummy_req(json!({}))).await?;
            let mut items: Vec<Value> = match serde_json::from_slice(&resp.body) {
                Ok(value) => value,
                Err(_) => Vec::new(),
            };
            if let Some(query) = args
                .get("query")
                .and_then(|v| v.as_str())
                .filter(|q| !q.trim().is_empty())
            {
                let needle = query.to_lowercase();
                items.retain(|item| {
                    let title = item
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_lowercase();
                    let description = item
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_lowercase();
                    title.contains(&needle) || description.contains(&needle)
                });
            }
            if let Some(limit) = args.get("limit").and_then(|v| v.as_i64()) {
                items.truncate(limit.clamp(1, 200) as usize);
            }
            Ok(json!(items))
        }
        "get_issue" => {
            let id = args
                .get("issueId")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("issueId is required"))?;
            let resp = issues::get_issue(env, user, id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "create_issue" => {
            let key = args
                .get("projectKey")
                .or_else(|| args.get("project"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("projectKey is required"))?;
            let access = resolve_project_key(env, user, key).await?;
            let mut payload = args.clone();
            if let Some(map) = payload.as_object_mut() {
                map.remove("projectKey");
                map.remove("project");
            }
            let resp = issues::create_issue(env, user, &access, &dummy_req(payload)).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "update_issue" => {
            let id = args
                .get("issueId")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("issueId is required"))?;
            let mut payload = args.clone();
            if let Some(map) = payload.as_object_mut() {
                map.remove("issueId");
                map.remove("id");
            }
            let resp = issues::update_issue(env, user, id, &dummy_req(payload)).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "add_comment" => {
            let id = args
                .get("issueId")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("issueId is required"))?;
            let body = args.get("body").cloned().unwrap_or(Value::Null);
            let resp =
                issues::create_comment(env, user, id, &dummy_req(json!({ "body": body }))).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_documents" => {
            let key = args
                .get("projectKey")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("projectKey is required"))?;
            let access = resolve_project_key(env, user, key).await?;
            access.require("documents", "read")?;
            #[derive(Deserialize)]
            struct Row {
                id: i64,
                title: String,
                updated_at: String,
            }
            let rows: Vec<Row> = all(
                env,
                "SELECT id, title, updated_at FROM document WHERE project_id = ? AND archived_at IS NULL ORDER BY updated_at DESC",
                &[access.project.id.into()],
            )
            .await?;
            Ok(json!(rows
                .into_iter()
                .map(|r| json!({ "id": r.id, "title": r.title, "updatedAt": r.updated_at }))
                .collect::<Vec<_>>()))
        }
        "mention_candidates" => {
            let key = args
                .get("projectKey")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("projectKey is required"))?;
            let access = resolve_project_key(env, user, key).await?;
            access.require("work_items", "read")?;
            let rows: Vec<UserLookupRow> = all(
                env,
                "SELECT u.id, u.name, u.email, u.username, u.image FROM project_member pm JOIN \"user\" u ON u.id = pm.user_id WHERE pm.project_id = ? ORDER BY u.name",
                &[access.project.id.into()],
            )
            .await?;
            Ok(json!(rows
                .into_iter()
                .map(|u| json!({ "id": u.id, "name": u.name, "username": u.username }))
                .collect::<Vec<_>>()))
        }
        "list_projects_all_issues" => {
            let mut query: HashMap<String, String> = HashMap::new();
            if let Some(limit) = args.get("limit").and_then(|v| v.as_i64()) {
                query.insert("limit".into(), limit.clamp(1, 500).to_string());
            }
            if let Some(assignee) = args.get("assigneeUserId").and_then(|v| v.as_str()) {
                query.insert("assigneeUserId".into(), assignee.to_string());
            }
            if let Some(priority) = args.get("priority").and_then(|v| v.as_str()) {
                query.insert("priority".into(), priority.to_string());
            }
            let resp =
                issues::list_issues_all(env, user, &dummy_req_query(json!({}), query)).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "search_issues" => {
            let query = args
                .get("query")
                .or_else(|| args.get("q"))
                .and_then(|v| v.as_str())
                .filter(|q| !q.trim().is_empty())
                .ok_or_else(|| ApiError::bad_request("query is required"))?;
            let mut map: HashMap<String, String> = HashMap::new();
            map.insert("q".into(), query.to_string());
            let resp =
                issues::search_issues_all(env, user, &dummy_req_query(json!({}), map)).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "get_project" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = projects::get_project(&access, env).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "create_project" => {
            let team_id = args
                .get("teamId")
                .or_else(|| args.get("team_id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("teamId is required"))?;
            let mut payload = args.clone();
            if let Some(map) = payload.as_object_mut() {
                map.remove("teamId");
                map.remove("team_id");
            }
            let resp = projects::create_project(env, user, team_id, &dummy_req(payload)).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_columns" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = projects::get_project(&access, env).await?;
            let value: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
            Ok(value.get("columns").cloned().unwrap_or(json!([])))
        }
        "list_labels" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = projects::list_labels(env, &access).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "list_members" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = projects::list_project_members(env, &access).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "list_cycles" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = projects::list_cycles(env, &access).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "list_board" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = issues::board_issues(env, &access).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_archived_issues" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = issues::archived_issues(env, &access).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "get_issue_by_sequence" => {
            let key = project_arg(args)?;
            let seq = args
                .get("sequenceNumber")
                .or_else(|| args.get("sequence"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("sequenceNumber is required"))?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = issues::get_issue_by_sequence(env, &access, seq).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "archive_issue" => {
            let id = issue_arg(args)?;
            let resp = issues::set_issue_archived(env, user, id, true).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "restore_issue" => {
            let id = issue_arg(args)?;
            let resp = issues::set_issue_archived(env, user, id, false).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "move_issue" => {
            let id = issue_arg(args)?;
            let column_id = args
                .get("columnId")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("columnId is required"))?;
            let resp =
                fields::move_issue(env, user, id, &dummy_req(json!({ "columnId": column_id })))
                    .await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_comments" => {
            let id = issue_arg(args)?;
            let resp = issues::list_comments(env, user, id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "list_activity" => {
            let id = issue_arg(args)?;
            let resp = issues::list_activity(env, user, id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "add_link" => {
            let id = issue_arg(args)?;
            let target = args
                .get("targetIssueId")
                .or_else(|| args.get("targetId"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("targetIssueId is required"))?;
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("relates");
            let resp = issues::add_link(
                env,
                user,
                id,
                &dummy_req(json!({ "targetIssueId": target, "kind": kind })),
            )
            .await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "remove_link" => {
            let id = issue_arg(args)?;
            let link_id = args
                .get("linkId")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("linkId is required"))?;
            let resp = issues::remove_link(env, user, id, link_id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_custom_fields" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let resp = fields::list_custom_fields(env, &access, &dummy_req(json!({}))).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "set_custom_field" => {
            let id = issue_arg(args)?;
            let field_id = args
                .get("fieldId")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("fieldId is required"))?;
            let value = args.get("value").cloned().unwrap_or(Value::Null);
            let resp = fields::set_issue_custom_value(
                env,
                user,
                id,
                field_id,
                &dummy_req(json!({ "value": value })),
            )
            .await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_checklists" => {
            let id = issue_arg(args)?;
            let resp = fields::list_checklists(env, user, id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "create_checklist" => {
            let id = issue_arg(args)?;
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let resp =
                fields::create_checklist(env, user, id, &dummy_req(json!({ "title": title })))
                    .await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "add_checklist_item" => {
            let checklist_id = args
                .get("checklistId")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("checklistId is required"))?;
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("text is required"))?;
            let resp = fields::add_checklist_item(
                env,
                user,
                checklist_id,
                &dummy_req(json!({ "text": text })),
            )
            .await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_worklogs" => {
            let id = issue_arg(args)?;
            let resp = fields::list_worklogs(env, user, id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "add_worklog" => {
            let id = issue_arg(args)?;
            let minutes = args
                .get("minutes")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("minutes is required"))?;
            let mut payload = json!({ "minutes": minutes });
            if let Some(note) = args.get("note").and_then(|v| v.as_str()) {
                payload["note"] = json!(note);
            }
            if let Some(started) = args.get("startedAt").and_then(|v| v.as_str()) {
                payload["startedAt"] = json!(started);
            }
            let resp = fields::create_worklog(env, user, id, &dummy_req(payload)).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "get_document" => {
            let id = args
                .get("documentId")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("documentId is required"))?;
            let resp = docs::get_document(env, user, id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "create_document" => {
            let key = project_arg(args)?;
            let access = resolve_project_key(env, user, key).await?;
            let mut payload = args.clone();
            if let Some(map) = payload.as_object_mut() {
                map.remove("projectKey");
                map.remove("project");
            }
            let resp =
                docs::create_project_document(env, user, &access, &dummy_req(payload)).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "update_document" => {
            let id = args
                .get("documentId")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("documentId is required"))?;
            let mut payload = args.clone();
            if let Some(map) = payload.as_object_mut() {
                map.remove("documentId");
                map.remove("id");
            }
            let resp = docs::update_document(env, user, id, &dummy_req(payload)).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_document_revisions" => {
            let id = args
                .get("documentId")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("documentId is required"))?;
            let resp = docs::list_document_revisions(env, user, id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "list_document_comments" => {
            let id = args
                .get("documentId")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("documentId is required"))?;
            let resp = docs::list_document_comments(env, user, id).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        "add_document_comment" => {
            let id = args
                .get("documentId")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ApiError::bad_request("documentId is required"))?;
            let body = args
                .get("body")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("body is required"))?;
            let resp =
                docs::create_document_comment(env, user, id, &dummy_req(json!({ "body": body })))
                    .await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!({})))
        }
        "list_notifications" => {
            let resp = extras::list_notifications(env, user, &dummy_req(json!({})), false).await?;
            Ok(serde_json::from_slice(&resp.body).unwrap_or(json!([])))
        }
        _ => Err(ApiError::bad_request(format!("Unknown tool: {name}"))),
    }
}

pub fn mcp_tools() -> Value {
    json!([
        {
            "name": "list_projects",
            "description": "List the projects the caller can access.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "list_issues",
            "description": "List issues in a project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "projectKey": { "type": "string" },
                    "query": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["projectKey"]
            }
        },
        {
            "name": "get_issue",
            "description": "Get one issue by id.",
            "inputSchema": {
                "type": "object",
                "properties": { "issueId": { "type": "integer" } },
                "required": ["issueId"]
            }
        },
        {
            "name": "create_issue",
            "description": "Create an issue in a project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "projectKey": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "priority": { "type": "string" },
                    "columnId": { "type": "integer" },
                    "assigneeUserId": { "type": "string" }
                },
                "required": ["projectKey", "title"]
            }
        },
        {
            "name": "update_issue",
            "description": "Update an issue title, description, priority, column or assignee.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "issueId": { "type": "integer" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "priority": { "type": "string" },
                    "columnId": { "type": "integer" },
                    "assigneeUserId": { "type": "string" }
                },
                "required": ["issueId"]
            }
        },
        {
            "name": "add_comment",
            "description": "Add a comment to an issue.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "issueId": { "type": "integer" },
                    "body": { "type": "string" }
                },
                "required": ["issueId", "body"]
            }
        },
        {
            "name": "list_documents",
            "description": "List docs pages in a project.",
            "inputSchema": {
                "type": "object",
                "properties": { "projectKey": { "type": "string" } },
                "required": ["projectKey"]
            }
        },
        {
            "name": "mention_candidates",
            "description": "List project members who can be mentioned.",
            "inputSchema": {
                "type": "object",
                "properties": { "projectKey": { "type": "string" } },
                "required": ["projectKey"]
            }
        },
        project_tool("get_project", "Get a project with its columns, labels and types.", &[]),
        {
            "name": "create_project",
            "description": "Create a project in a team.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "teamId": { "type": "integer" },
                    "key": { "type": "string" },
                    "name": { "type": "string" },
                    "description": { "type": "string" }
                },
                "required": ["teamId", "key", "name"]
            }
        },
        project_tool("list_columns", "List the columns of a project.", &[]),
        project_tool("list_labels", "List the labels of a project.", &[]),
        project_tool("list_members", "List the members of a project.", &[]),
        project_tool("list_cycles", "List the cycles of a project.", &[]),
        project_tool("list_board", "Get the board columns and issues of a project.", &[]),
        project_tool("list_archived_issues", "List archived issues of a project.", &[]),
        {
            "name": "get_issue_by_sequence",
            "description": "Get one issue by project key and sequence number.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "projectKey": { "type": "string" },
                    "sequenceNumber": { "type": "integer" }
                },
                "required": ["projectKey", "sequenceNumber"]
            }
        },
        {
            "name": "search_issues",
            "description": "Search issues the caller can access.",
            "inputSchema": {
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"]
            }
        },
        {
            "name": "list_projects_all_issues",
            "description": "List issues across all accessible projects.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer" },
                    "assigneeUserId": { "type": "string" },
                    "priority": { "type": "string" }
                }
            }
        },
        issue_tool("archive_issue", "Archive an issue."),
        issue_tool("restore_issue", "Restore an archived issue."),
        {
            "name": "move_issue",
            "description": "Move an issue to another column.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "issueId": { "type": "integer" },
                    "columnId": { "type": "integer" }
                },
                "required": ["issueId", "columnId"]
            }
        },
        issue_tool("list_comments", "List the comments of an issue."),
        issue_tool("list_activity", "List the activity of an issue."),
        {
            "name": "add_link",
            "description": "Link two issues in the same project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "issueId": { "type": "integer" },
                    "targetIssueId": { "type": "integer" },
                    "kind": { "type": "string", "enum": ["blocks", "relates", "duplicates"] }
                },
                "required": ["issueId", "targetIssueId"]
            }
        },
        {
            "name": "remove_link",
            "description": "Remove a link from an issue.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "issueId": { "type": "integer" },
                    "linkId": { "type": "integer" }
                },
                "required": ["issueId", "linkId"]
            }
        },
        project_tool("list_custom_fields", "List the custom fields of a project.", &[]),
        {
            "name": "set_custom_field",
            "description": "Set a custom field value on an issue.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "issueId": { "type": "integer" },
                    "fieldId": { "type": "integer" },
                    "value": {}
                },
                "required": ["issueId", "fieldId", "value"]
            }
        },
        issue_tool("list_checklists", "List the checklists of an issue."),
        {
            "name": "create_checklist",
            "description": "Create a checklist on an issue.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "issueId": { "type": "integer" },
                    "title": { "type": "string" }
                },
                "required": ["issueId", "title"]
            }
        },
        {
            "name": "add_checklist_item",
            "description": "Add an item to a checklist.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "checklistId": { "type": "integer" },
                    "text": { "type": "string" }
                },
                "required": ["checklistId", "text"]
            }
        },
        issue_tool("list_worklogs", "List the work logs of an issue."),
        {
            "name": "add_worklog",
            "description": "Add a work log entry to an issue.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "issueId": { "type": "integer" },
                    "minutes": { "type": "integer" },
                    "note": { "type": "string" },
                    "startedAt": { "type": "string" }
                },
                "required": ["issueId", "minutes"]
            }
        },
        {
            "name": "get_document",
            "description": "Get one document by id.",
            "inputSchema": {
                "type": "object",
                "properties": { "documentId": { "type": "integer" } },
                "required": ["documentId"]
            }
        },
        {
            "name": "create_document",
            "description": "Create a document in a project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "projectKey": { "type": "string" },
                    "title": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["projectKey", "title"]
            }
        },
        {
            "name": "update_document",
            "description": "Update a document title or content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "documentId": { "type": "integer" },
                    "title": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["documentId"]
            }
        },
        {
            "name": "list_document_revisions",
            "description": "List the revisions of a document.",
            "inputSchema": {
                "type": "object",
                "properties": { "documentId": { "type": "integer" } },
                "required": ["documentId"]
            }
        },
        {
            "name": "list_document_comments",
            "description": "List the comments of a document.",
            "inputSchema": {
                "type": "object",
                "properties": { "documentId": { "type": "integer" } },
                "required": ["documentId"]
            }
        },
        {
            "name": "add_document_comment",
            "description": "Add a comment to a document.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "documentId": { "type": "integer" },
                    "body": { "type": "string" }
                },
                "required": ["documentId", "body"]
            }
        },
        {
            "name": "list_notifications",
            "description": "List the caller's notifications.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

fn project_tool(name: &str, description: &str, extra: &[(&str, &str)]) -> Value {
    let mut properties = serde_json::Map::new();
    properties.insert("projectKey".into(), json!({ "type": "string" }));
    for (key, kind) in extra {
        properties.insert((*key).into(), json!({ "type": kind }));
    }
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": ["projectKey"]
        }
    })
}

fn issue_tool(name: &str, description: &str) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": { "issueId": { "type": "integer" } },
            "required": ["issueId"]
        }
    })
}

pub async fn handle_mcp(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let user = crate::auth::require_auth(env, req).await?;
    let body = body_json(req)?;
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
    if body.get("id").is_none() {
        // Notification such as notifications/initialized: no response body.
        return Ok(ApiResponse::no_content());
    }
    let result = match method {
        "initialize" => json!({
            "protocolVersion": body.get("params").and_then(|p| p.get("protocolVersion")).and_then(|v| v.as_str()).unwrap_or("2025-03-26"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "itsaplan", "version": "0.1.0" },
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": mcp_tools() }),
        "tools/call" => {
            let params = body.get("params").cloned().unwrap_or(json!({}));
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match mcp_tool(env, &user, name, &args).await {
                Ok(value) => json!({
                    "content": [{ "type": "text", "text": value.to_string() }],
                    "isError": false,
                }),
                Err(err) => json!({
                    "content": [{ "type": "text", "text": json!({ "error": err.message }).to_string() }],
                    "isError": true,
                }),
            }
        }
        _ => {
            return Ok(ApiResponse::json(
                200,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "Method not found" }
                }),
            ));
        }
    };
    Ok(ApiResponse::json(
        200,
        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
    ))
}

// ---------- Integrations ----------

async fn require_integration_manager(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<(), ApiError> {
    let team = crate::access::team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    if crate::access::workspace_role(env, user, team.workspace_id)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let role = crate::access::team_role(env, user, team_id).await?;
    if matches!(role.as_deref(), Some("owner") | Some("manager")) {
        return Ok(());
    }
    Err(ApiError::forbidden(
        "You do not have permission to manage integrations on this team",
    ))
}

fn redact_config(raw: &str) -> Value {
    let value: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!({}));
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let lower = k.to_lowercase();
                    if lower.contains("key")
                        || lower.contains("secret")
                        || lower.contains("token")
                        || lower.contains("password")
                    {
                        (k, json!("***"))
                    } else {
                        (k, v)
                    }
                })
                .collect(),
        ),
        other => other,
    }
}

pub async fn list_integrations(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    let team = crate::access::team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let ws = crate::access::workspace_role(env, user, team.workspace_id).await?;
    let role = crate::access::team_role(env, user, team_id).await?;
    if ws.is_none() && role.is_none() {
        return Err(ApiError::forbidden("You do not have access to this team"));
    }
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        provider: String,
        name: String,
        config: String,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, provider, name, config, created_at FROM integration WHERE team_id = ? ORDER BY id",
        &[team_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id, "teamId": team_id, "provider": r.provider, "name": r.name,
                    "config": redact_config(&r.config), "createdAt": r.created_at,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

pub async fn create_integration(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_integration_manager(env, user, team_id).await?;
    let body = body_json(req)?;
    let provider = require_text(
        "provider",
        &body
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or_default(),
        1,
        60,
    )?;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(&provider)
        .to_string();
    let config = body
        .get("config")
        .or_else(|| body.get("credentials"))
        .cloned()
        .unwrap_or(json!({}))
        .to_string();
    let id = insert(
        env,
        "INSERT INTO integration (team_id, provider, name, config) VALUES (?, ?, ?, ?)",
        &[
            team_id.into(),
            provider.clone().into(),
            name.clone().into(),
            config.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(
        json!({ "id": id, "teamId": team_id, "provider": provider, "name": name }),
    ))
}

pub async fn update_integration(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_integration_manager(env, user, team_id).await?;
    let body = body_json(req)?;
    if let Some(name) = body.get("name").and_then(|v| v.as_str()) {
        run(
            env,
            "UPDATE integration SET name = ? WHERE id = ? AND team_id = ?",
            &[name.into(), id.into(), team_id.into()],
        )
        .await?;
    }
    if let Some(config) = body.get("config").or_else(|| body.get("credentials")) {
        run(
            env,
            "UPDATE integration SET config = ? WHERE id = ? AND team_id = ?",
            &[config.to_string().into(), id.into(), team_id.into()],
        )
        .await?;
    }
    Ok(ApiResponse::ok(json!({ "id": id, "teamId": team_id })))
}

pub async fn delete_integration(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_integration_manager(env, user, team_id).await?;
    let result = run(
        env,
        "DELETE FROM integration WHERE id = ? AND team_id = ?",
        &[id.into(), team_id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Integration"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn test_integration(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_integration_manager(env, user, team_id).await?;
    #[derive(Deserialize)]
    struct Row {
        provider: String,
        name: String,
        config: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT provider, name, config FROM integration WHERE id = ? AND team_id = ?",
        &[id.into(), team_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Integration"))?;
    let config: Value = serde_json::from_str(&row.config).unwrap_or_else(|_| json!({}));
    let text = format!("Test message from It's a Plan ({})", row.name);
    let sent =
        crate::handlers::notify::send_integration_message(&row.provider, &config, &text).await;
    if sent {
        Ok(ApiResponse::ok(json!({ "sent": true })))
    } else {
        Err(ApiError::bad_request(
            "The integration is missing a webhook URL or token",
        ))
    }
}

pub fn integrations_catalog() -> Value {
    json!([
        {
            "provider": "slack", "name": "Slack", "kind": "notify",
            "description": "Post issue updates to a Slack channel with an incoming webhook.",
            "fields": [{ "key": "webhookUrl", "label": "Incoming webhook URL", "placeholder": "https://hooks.slack.com/services/...", "required": true, "secret": true }],
            "help": "Create an incoming webhook in Slack (Apps > Incoming Webhooks), pick a channel, then paste the URL here."
        },
        {
            "provider": "discord", "name": "Discord", "kind": "notify",
            "description": "Post issue updates to a Discord channel with a webhook.",
            "fields": [{ "key": "webhookUrl", "label": "Webhook URL", "placeholder": "https://discord.com/api/webhooks/...", "required": true, "secret": true }],
            "help": "In Discord open Server Settings > Integrations > Webhooks, create a webhook, then copy its URL."
        },
        {
            "provider": "mattermost", "name": "Mattermost", "kind": "notify",
            "description": "Post issue updates to a Mattermost channel with an incoming webhook.",
            "fields": [{ "key": "webhookUrl", "label": "Incoming webhook URL", "placeholder": "https://mattermost.example.com/hooks/...", "required": true, "secret": true }],
            "help": "In Mattermost open Integrations > Incoming Webhooks, add one for a channel, then paste the URL here."
        },
        {
            "provider": "telegram", "name": "Telegram", "kind": "notify",
            "description": "Send issue updates to a Telegram chat through a bot.",
            "fields": [
                { "key": "botToken", "label": "Bot token", "placeholder": "123456:ABC...", "required": true, "secret": true },
                { "key": "chatId", "label": "Chat ID", "placeholder": "-1001234567890", "required": true }
            ],
            "help": "Create a bot with @BotFather, then add the bot to the chat and get the chat ID."
        },
        {
            "provider": "webhook", "name": "Generic webhook", "kind": "notify",
            "description": "Send a JSON body with a text field to any HTTPS URL.",
            "fields": [{ "key": "webhookUrl", "label": "Endpoint URL", "placeholder": "https://example.com/hook", "required": true, "secret": true }],
            "help": "The endpoint receives POST JSON: {\"text\": \"...\"}."
        },
        { "provider": "openai", "name": "OpenAI", "kind": "llm" },
        { "provider": "anthropic", "name": "Anthropic", "kind": "llm" },
        { "provider": "google", "name": "Google Gemini", "kind": "llm" },
        { "provider": "openrouter", "name": "OpenRouter", "kind": "llm" },
        { "provider": "github", "name": "GitHub", "kind": "git" },
    ])
}
