use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use worker::wasm_bindgen::JsValue;
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::util::{
    current_tenant_route, set_tenant_route, shared_all, shared_first, shared_rows, shared_run, var,
    ApiResponse, TenantRoute, Val,
};
use crate::HttpReq;

const DEFAULT_LIMIT_BYTES: i64 = 10 * 1024 * 1024 * 1024;

const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_init.sql",
        include_str!("../../migrations/0001_init.sql"),
    ),
    (
        "0002_features.sql",
        include_str!("../../migrations/0002_features.sql"),
    ),
    (
        "0003_runtime.sql",
        include_str!("../../migrations/0003_runtime.sql"),
    ),
    (
        "0004_jobs.sql",
        include_str!("../../migrations/0004_jobs.sql"),
    ),
    (
        "0005_oauth.sql",
        include_str!("../../migrations/0005_oauth.sql"),
    ),
    (
        "0006_delivery.sql",
        include_str!("../../migrations/0006_delivery.sql"),
    ),
    (
        "0007_auth.sql",
        include_str!("../../migrations/0007_auth.sql"),
    ),
    (
        "0008_import.sql",
        include_str!("../../migrations/0008_import.sql"),
    ),
    (
        "0009_tenants.sql",
        include_str!("../../migrations/0009_tenants.sql"),
    ),
    (
        "0010_docs_collab.sql",
        include_str!("../../migrations/0010_docs_collab.sql"),
    ),
    (
        "0011_account.sql",
        include_str!("../../migrations/0011_account.sql"),
    ),
    (
        "0012_webhooks_templates.sql",
        include_str!("../../migrations/0012_webhooks_templates.sql"),
    ),
];

const TENANT_SELECT: &str = "SELECT id, name, mode, binding_name, database_id, storage_used_bytes, storage_limit_bytes, storage_status, storage_checked_at, created_at, updated_at FROM tenant";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all(serialize = "camelCase", deserialize = "snake_case"))]
pub struct TenantRow {
    pub id: String,
    pub name: String,
    pub mode: String,
    pub binding_name: Option<String>,
    pub database_id: Option<String>,
    pub storage_used_bytes: i64,
    pub storage_limit_bytes: i64,
    pub storage_status: String,
    pub storage_checked_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Deserialize)]
struct TenantHostRow {
    tenant_id: String,
}

#[derive(Deserialize)]
struct TableRow {
    name: String,
}

pub struct ResolvedTenant {
    pub id: String,
    pub route: TenantRoute,
    pub storage_status: String,
    pub storage_used_bytes: i64,
    pub storage_limit_bytes: i64,
}

pub fn require_god(user: &AuthUser) -> Result<(), ApiError> {
    if user.role != "god" {
        return Err(ApiError::forbidden(
            "Only the instance owner can manage tenants",
        ));
    }
    Ok(())
}

fn normalize_host(host: &str) -> String {
    let lower = host.trim().to_ascii_lowercase();
    let lower = lower.trim_end_matches('.');
    lower.split(':').next().unwrap_or(lower).to_string()
}

fn route_for(env: &Env, row: &TenantRow) -> Result<TenantRoute, ApiError> {
    match row.mode.as_str() {
        "shared" => Ok(TenantRoute::Shared),
        "binding" => {
            let name = row
                .binding_name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .ok_or_else(|| {
                    ApiError::internal(format!("Tenant {} has no binding name", row.id))
                })?;
            Ok(TenantRoute::Binding(name))
        }
        "remote" => {
            let account_id = var(env, "CF_ACCOUNT_ID")
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| ApiError::internal("CF_ACCOUNT_ID is not configured"))?;
            let api_token = var(env, "CF_API_TOKEN")
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| ApiError::internal("CF_API_TOKEN is not configured"))?;
            let database_id = row
                .database_id
                .clone()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| {
                    ApiError::internal(format!("Tenant {} has no database id", row.id))
                })?;
            Ok(TenantRoute::Remote {
                account_id,
                database_id,
                api_token,
            })
        }
        other => Err(ApiError::internal(format!(
            "Tenant {} has unknown mode {other}",
            row.id
        ))),
    }
}

fn default_tenant() -> ResolvedTenant {
    ResolvedTenant {
        id: "default".into(),
        route: TenantRoute::Shared,
        storage_status: "ok".into(),
        storage_used_bytes: 0,
        storage_limit_bytes: DEFAULT_LIMIT_BYTES,
    }
}

/// Resolves the tenant for a request from the tenant header, a registered host
/// name, or an optional subdomain. Falls back to the shared database.
pub async fn resolve_request_tenant(env: &Env, req: &HttpReq) -> Result<ResolvedTenant, ApiError> {
    let header_name = var(env, "TENANT_HEADER").unwrap_or_else(|| "x-tenant-id".into());
    let explicit = req
        .header(&header_name)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from);
    if let Some(id) = &explicit {
        if id.len() > 64
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(ApiError::bad_request("Invalid tenant id"));
        }
    }
    let host = req.header("host").map(normalize_host);
    let mut tenant_id = explicit.clone();
    if tenant_id.is_none() {
        if let Some(h) = &host {
            if let Ok(Some(mapping)) = shared_first::<TenantHostRow>(
                env,
                "SELECT tenant_id FROM tenant_host WHERE host = ?",
                &[h.clone().into()],
            )
            .await
            {
                tenant_id = Some(mapping.tenant_id);
            }
        }
    }
    if tenant_id.is_none() {
        let subdomain_enabled = var(env, "TENANT_SUBDOMAIN")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        if subdomain_enabled {
            if let Some(h) = &host {
                let parts: Vec<&str> = h.split('.').collect();
                if parts.len() >= 3 {
                    let candidate = parts[0];
                    if candidate
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    {
                        tenant_id = Some(candidate.to_string());
                    }
                }
            }
        }
    }
    let id = tenant_id.clone().unwrap_or_else(|| "default".into());
    let row = match shared_first::<TenantRow>(
        env,
        &format!("{TENANT_SELECT} WHERE id = ?"),
        &[id.clone().into()],
    )
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            if explicit.is_some() || tenant_id.is_some() {
                return Err(ApiError::not_found("Tenant"));
            }
            return Ok(default_tenant());
        }
        Err(e) => {
            if explicit.is_some() || tenant_id.is_some() {
                return Err(e);
            }
            return Ok(default_tenant());
        }
    };
    let route = route_for(env, &row)?;
    Ok(ResolvedTenant {
        id: row.id,
        route,
        storage_status: row.storage_status,
        storage_used_bytes: row.storage_used_bytes,
        storage_limit_bytes: row.storage_limit_bytes,
    })
}

/// Returns every tenant route for scheduled jobs, always including the default
/// shared database when the registry has no rows yet.
pub async fn tenant_routes(env: &Env) -> Vec<(String, TenantRoute)> {
    let rows: Vec<TenantRow> =
        match shared_all(env, &format!("{TENANT_SELECT} ORDER BY id"), &[]).await {
            Ok(rows) if !rows.is_empty() => rows,
            _ => vec![],
        };
    let mut out: Vec<(String, TenantRoute)> = Vec::new();
    for row in rows {
        match route_for(env, &row) {
            Ok(route) => out.push((row.id, route)),
            Err(e) => worker::console_error!("tenant {} route failed: {}", row.id, e.message),
        }
    }
    if !out.iter().any(|(id, _)| id == "default") {
        out.insert(0, ("default".into(), TenantRoute::Shared));
    }
    out
}

// ---------- Cloudflare API helpers ----------

async fn cf_api(
    env: &Env,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, ApiError> {
    let account_id = var(env, "CF_ACCOUNT_ID")
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("CF_ACCOUNT_ID is not configured"))?;
    let token = var(env, "CF_API_TOKEN")
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("CF_API_TOKEN is not configured"))?;
    let url = format!("https://api.cloudflare.com/client/v4/accounts/{account_id}{path}");
    let mut headers = Headers::new();
    let _ = headers.set("authorization", &format!("Bearer {}", token.trim()));
    if body.is_some() {
        let _ = headers.set("content-type", "application/json");
    }
    let mut init = RequestInit::new();
    init.with_method(method).with_headers(headers);
    if let Some(body) = body {
        init.with_body(Some(JsValue::from_str(&body.to_string())));
    }
    let request = Request::new_with_init(&url, &init)
        .map_err(|e| ApiError::internal(format!("Cloudflare API request: {e}")))?;
    let mut resp = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("Cloudflare API fetch: {e}")))?;
    let status = resp.status_code();
    let text = resp.text().await.unwrap_or_default();
    let value: Value = serde_json::from_str(&text).unwrap_or_else(
        |_| json!({ "success": false, "errors": [{ "message": format!("HTTP {status}") }] }),
    );
    if !(200..300).contains(&status) || value.get("success").and_then(Value::as_bool) == Some(false)
    {
        let message = value
            .get("errors")
            .and_then(|errors| errors.get(0))
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(ApiError::new(
            502,
            format!("Cloudflare API error: {message}"),
        ));
    }
    Ok(value)
}

fn ignorable_migration_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("duplicate column name") || lower.contains("already exists")
}

async fn create_d1_database(env: &Env, name: &str) -> Result<String, ApiError> {
    let res = cf_api(
        env,
        Method::Post,
        "/d1/database",
        Some(json!({ "name": name })),
    )
    .await?;
    res.pointer("/result/uuid")
        .or_else(|| res.pointer("/result/database_id"))
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| ApiError::new(502, "Cloudflare API returned no database id"))
}

async fn delete_d1_database(env: &Env, database_id: &str) {
    let _ = cf_api(
        env,
        Method::Delete,
        &format!("/d1/database/{database_id}"),
        None,
    )
    .await;
}

async fn apply_migrations_remote(env: &Env, database_id: &str) -> Result<(), ApiError> {
    for (name, sql) in MIGRATIONS {
        for statement in split_sql(sql) {
            let statement = statement.trim();
            if statement.is_empty() {
                continue;
            }
            let path = format!("/d1/database/{database_id}/query");
            match cf_api(env, Method::Post, &path, Some(json!({ "sql": statement }))).await {
                Ok(value) => {
                    if value.pointer("/result/0/success").and_then(Value::as_bool) == Some(false) {
                        let msg = value
                            .pointer("/result/0/error")
                            .and_then(Value::as_str)
                            .unwrap_or("statement failed");
                        if !ignorable_migration_error(msg) {
                            return Err(ApiError::new(
                                502,
                                format!("Migration {name} failed: {msg}"),
                            ));
                        }
                    }
                }
                Err(e) => {
                    if !ignorable_migration_error(&e.message) {
                        return Err(ApiError::new(
                            502,
                            format!("Migration {name} failed: {}", e.message),
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

async fn apply_migrations_binding(env: &Env, binding_name: &str) -> Result<(), ApiError> {
    let db = env.d1(binding_name).map_err(|e| {
        ApiError::bad_request(format!("D1 binding {binding_name} is not configured: {e}"))
    })?;
    for (name, sql) in MIGRATIONS {
        for statement in split_sql(sql) {
            let statement = statement.trim();
            if statement.is_empty() {
                continue;
            }
            if let Err(e) = db.prepare(statement).run().await {
                let msg = e.to_string();
                if !ignorable_migration_error(&msg) {
                    return Err(ApiError::new(
                        502,
                        format!("Migration {name} failed: {msg}"),
                    ));
                }
            }
        }
    }
    Ok(())
}

async fn provision_remote(env: &Env, tenant_id: &str) -> Result<String, ApiError> {
    let database_id = create_d1_database(env, &format!("itsaplan-tenant-{tenant_id}")).await?;
    if let Err(e) = apply_migrations_remote(env, &database_id).await {
        delete_d1_database(env, &database_id).await;
        return Err(e);
    }
    Ok(database_id)
}

/// Splits a migration file into statements. Semicolons inside trigger bodies,
/// quoted strings and comments do not end a statement.
pub fn split_sql(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = sql.chars().peekable();
    let mut in_trigger = false;
    let mut trigger_end = false;
    let mut word = String::new();
    let mut flush_word =
        |w: &mut String, in_trigger: &mut bool, trigger_end: &mut bool, current: &str| {
            if w.is_empty() {
                return;
            }
            let upper = w.to_ascii_uppercase();
            let trimmed = current.trim_start().to_ascii_uppercase();
            let starts_create = trimmed.starts_with("CREATE");
            if starts_create && upper == "TRIGGER" {
                *in_trigger = true;
            } else if *in_trigger && upper == "END" {
                *trigger_end = true;
            }
            w.clear();
        };
    while let Some(c) = chars.next() {
        if c == '\'' {
            current.push(c);
            while let Some(n) = chars.next() {
                current.push(n);
                if n == '\'' {
                    if chars.peek() == Some(&'\'') {
                        current.push(chars.next().unwrap());
                    } else {
                        break;
                    }
                }
            }
            flush_word(&mut word, &mut in_trigger, &mut trigger_end, &current);
            continue;
        }
        if c == '"' {
            current.push(c);
            while let Some(n) = chars.next() {
                current.push(n);
                if n == '"' {
                    if chars.peek() == Some(&'"') {
                        current.push(chars.next().unwrap());
                    } else {
                        break;
                    }
                }
            }
            flush_word(&mut word, &mut in_trigger, &mut trigger_end, &current);
            continue;
        }
        if c == '-' && chars.peek() == Some(&'-') {
            chars.next();
            while let Some(&n) = chars.peek() {
                chars.next();
                if n == '\n' {
                    current.push('\n');
                    break;
                }
            }
            flush_word(&mut word, &mut in_trigger, &mut trigger_end, &current);
            continue;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev = ' ';
            for n in chars.by_ref() {
                if prev == '*' && n == '/' {
                    break;
                }
                prev = n;
            }
            current.push(' ');
            flush_word(&mut word, &mut in_trigger, &mut trigger_end, &current);
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
            current.push(c);
            continue;
        }
        flush_word(&mut word, &mut in_trigger, &mut trigger_end, &current);
        if c == ';' {
            if in_trigger && !trigger_end {
                current.push(';');
                continue;
            }
            let stmt = current.trim().to_string();
            if !stmt.is_empty() {
                out.push(stmt);
            }
            current.clear();
            in_trigger = false;
            trigger_end = false;
            continue;
        }
        current.push(c);
    }
    flush_word(&mut word, &mut in_trigger, &mut trigger_end, &current);
    let stmt = current.trim().to_string();
    if !stmt.is_empty() {
        out.push(stmt);
    }
    out
}

fn json_to_val(value: &Value) -> Val {
    match value {
        Value::Null => Val::Null,
        Value::Bool(b) => Val::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Val::Int(i)
            } else {
                Val::Real(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => Val::Text(s.clone()),
        other => Val::Text(other.to_string()),
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Copies every application table from the shared database into the current
/// tenant route. Returns the number of rows written.
async fn copy_shared_to_target(env: &Env) -> Result<u64, ApiError> {
    let tables: Vec<TableRow> = shared_all(
        env,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_cf_%' ORDER BY rowid",
        &[],
    )
    .await?;
    let mut copied = 0u64;
    for table in tables {
        if matches!(
            table.name.as_str(),
            "tenant" | "tenant_host" | "d1_migrations"
        ) {
            continue;
        }
        let rows = shared_rows(env, &format!("SELECT * FROM {}", quote_ident(&table.name))).await?;
        for row in rows {
            let Some(obj) = row.as_object() else {
                continue;
            };
            if obj.is_empty() {
                continue;
            }
            let columns: Vec<String> = obj.keys().map(|k| quote_ident(k)).collect();
            let placeholders = vec!["?"; columns.len()].join(", ");
            let vals: Vec<Val> = obj.values().map(json_to_val).collect();
            let sql = format!(
                "INSERT OR REPLACE INTO {} ({}) VALUES ({})",
                quote_ident(&table.name),
                columns.join(", "),
                placeholders
            );
            crate::util::run(env, &sql, &vals).await?;
            copied += 1;
        }
    }
    Ok(copied)
}

fn validate_tenant_id(id: &str) -> Result<(), ApiError> {
    if id.is_empty()
        || id.len() > 40
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(ApiError::bad_request(
            "\"id\" must be 1-40 lowercase letters, digits, dashes or underscores",
        ));
    }
    Ok(())
}

async fn load_tenant(env: &Env, id: &str) -> Result<TenantRow, ApiError> {
    shared_first::<TenantRow>(env, &format!("{TENANT_SELECT} WHERE id = ?"), &[id.into()])
        .await?
        .ok_or_else(|| ApiError::not_found("Tenant"))
}

async fn set_host(env: &Env, tenant_id: &str, host: &str) -> Result<(), ApiError> {
    let host = normalize_host(host);
    if host.is_empty() {
        return Ok(());
    }
    shared_run(
        env,
        "DELETE FROM tenant_host WHERE tenant_id = ?",
        &[tenant_id.into()],
    )
    .await?;
    shared_run(
        env,
        "INSERT INTO tenant_host (host, tenant_id) VALUES (?, ?)",
        &[host.into(), tenant_id.into()],
    )
    .await?;
    Ok(())
}

// ---------- Route handlers ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTenantBody {
    id: String,
    name: String,
    mode: Option<String>,
    binding_name: Option<String>,
    database_id: Option<String>,
    host: Option<String>,
    #[serde(default)]
    auto_create: bool,
}

pub async fn list(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let rows: Vec<TenantRow> =
        shared_all(env, &format!("{TENANT_SELECT} ORDER BY id"), &[]).await?;
    Ok(ApiResponse::ok(json!({ "tenants": rows })))
}

pub async fn get(env: &Env, user: &AuthUser, id: &str) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let row = load_tenant(env, id).await?;
    let hosts: Vec<Value> = shared_all::<serde_json::Value>(
        env,
        "SELECT host FROM tenant_host WHERE tenant_id = ? ORDER BY host",
        &[id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(json!({ "tenant": row, "hosts": hosts })))
}

pub async fn create(env: &Env, user: &AuthUser, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let body: CreateTenantBody = crate::util::parse_json(&req.body)?;
    validate_tenant_id(&body.id)?;
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("\"name\" is required"));
    }
    if let Some(mode) = &body.mode {
        if !matches!(mode.as_str(), "shared" | "binding" | "remote") {
            return Err(ApiError::bad_request(
                "\"mode\" must be shared, binding or remote",
            ));
        }
    }
    if load_tenant_if_exists(env, &body.id).await?.is_some() {
        return Err(ApiError::conflict("A tenant with this id already exists"));
    }
    let binding_name = body.binding_name.clone().filter(|v| !v.trim().is_empty());
    let database_id = body.database_id.clone().filter(|v| !v.trim().is_empty());
    let mode = if let Some(mode) = body.mode.clone() {
        if mode == "binding" && binding_name.is_none() {
            return Err(ApiError::bad_request(
                "bindingName is required for binding mode",
            ));
        }
        mode
    } else if binding_name.is_some() {
        "binding".into()
    } else if database_id.is_some() || body.auto_create {
        "remote".into()
    } else {
        "shared".into()
    };
    let mut database_id = database_id;
    let mut provision_error: Option<ApiError> = None;
    if mode == "remote" && database_id.is_none() {
        match provision_remote(env, &body.id).await {
            Ok(id) => database_id = Some(id),
            Err(e) => provision_error = Some(e),
        }
    } else if mode == "remote" {
        if let Some(db_id) = &database_id {
            apply_migrations_remote(env, db_id).await?;
        }
    } else if mode == "binding" {
        if let Some(name) = &binding_name {
            apply_migrations_binding(env, name).await?;
        }
    }
    if let Some(e) = provision_error {
        return Err(e);
    }
    shared_run(
        env,
        "INSERT INTO tenant (id, name, mode, binding_name, database_id) VALUES (?, ?, ?, ?, ?)",
        &[
            body.id.clone().into(),
            name.into(),
            mode.into(),
            binding_name.into(),
            database_id.into(),
        ],
    )
    .await?;
    if let Some(host) = &body.host {
        set_host(env, &body.id, host).await?;
    }
    let row = load_tenant(env, &body.id).await?;
    Ok(ApiResponse::created(json!({ "tenant": row })))
}

async fn load_tenant_if_exists(env: &Env, id: &str) -> Result<Option<TenantRow>, ApiError> {
    shared_first::<TenantRow>(env, &format!("{TENANT_SELECT} WHERE id = ?"), &[id.into()]).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTenantBody {
    name: Option<String>,
    mode: Option<String>,
    binding_name: Option<String>,
    database_id: Option<String>,
    host: Option<String>,
    #[serde(default)]
    auto_create: bool,
}

pub async fn update(
    env: &Env,
    user: &AuthUser,
    id: &str,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let existing = load_tenant(env, id).await?;
    let body: UpdateTenantBody = crate::util::parse_json(&req.body)?;
    let mut mode = body.mode.clone().unwrap_or_else(|| existing.mode.clone());
    if !matches!(mode.as_str(), "shared" | "binding" | "remote") {
        return Err(ApiError::bad_request(
            "\"mode\" must be shared, binding or remote",
        ));
    }
    let mut binding_name = body
        .binding_name
        .clone()
        .or_else(|| existing.binding_name.clone());
    let mut database_id = body
        .database_id
        .clone()
        .or_else(|| existing.database_id.clone());
    if body.binding_name.as_deref() == Some("") {
        binding_name = None;
    }
    if body.database_id.as_deref() == Some("") {
        database_id = None;
    }
    if mode == "binding" && binding_name.is_none() {
        return Err(ApiError::bad_request(
            "bindingName is required for binding mode",
        ));
    }
    if mode == "remote" && database_id.is_none() {
        if body.auto_create {
            database_id = Some(provision_remote(env, id).await?);
        } else {
            return Err(ApiError::bad_request(
                "databaseId is required for remote mode",
            ));
        }
    }
    let name = body
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or(existing.name);
    shared_run(
        env,
        "UPDATE tenant SET name = ?, mode = ?, binding_name = ?, database_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[
            name.into(),
            mode.clone().into(),
            binding_name.into(),
            database_id.into(),
            id.into(),
        ],
    )
    .await?;
    if let Some(host) = &body.host {
        set_host(env, id, host).await?;
    }
    let row = load_tenant(env, id).await?;
    Ok(ApiResponse::ok(json!({ "tenant": row })))
}

pub async fn delete(env: &Env, user: &AuthUser, id: &str) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    if id == "default" {
        return Err(ApiError::bad_request(
            "The default tenant cannot be deleted",
        ));
    }
    let row = load_tenant(env, id).await?;
    shared_run(env, "DELETE FROM tenant WHERE id = ?", &[id.into()]).await?;
    // The remote database itself is kept so its data can be exported or reattached.
    Ok(ApiResponse::ok(json!({ "tenant": row, "deleted": true })))
}

pub async fn provision(env: &Env, user: &AuthUser, id: &str) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let existing = load_tenant(env, id).await?;
    if existing.database_id.is_some() && existing.mode == "remote" {
        return Err(ApiError::conflict("Tenant already has a remote database"));
    }
    let database_id = provision_remote(env, id).await?;
    shared_run(
        env,
        "UPDATE tenant SET mode = 'remote', binding_name = NULL, database_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[database_id.into(), id.into()],
    )
    .await?;
    let row = load_tenant(env, id).await?;
    Ok(ApiResponse::created(json!({ "tenant": row })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrateBody {
    mode: String,
    binding_name: Option<String>,
    database_id: Option<String>,
    #[serde(default = "default_true")]
    copy_data: bool,
}

fn default_true() -> bool {
    true
}

/// Moves a tenant to a dedicated D1 database: a named binding or a remote
/// database reached through the Cloudflare API. The target is migrated and,
/// when copyData is true, receives a copy of the shared database contents.
pub async fn migrate(
    env: &Env,
    user: &AuthUser,
    id: &str,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let existing = load_tenant(env, id).await?;
    let body: MigrateBody = crate::util::parse_json(&req.body)?;
    let (route, binding_name, database_id) = match body.mode.as_str() {
        "binding" => {
            let name = body
                .binding_name
                .clone()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| ApiError::bad_request("bindingName is required for binding mode"))?;
            env.d1(&name).map_err(|e| {
                ApiError::bad_request(format!("D1 binding {name} is not configured: {e}"))
            })?;
            apply_migrations_binding(env, &name).await?;
            (TenantRoute::Binding(name.clone()), Some(name), None)
        }
        "remote" => {
            let db_id = match body.database_id.clone().filter(|v| !v.trim().is_empty()) {
                Some(db_id) => {
                    apply_migrations_remote(env, &db_id).await?;
                    db_id
                }
                None => provision_remote(env, id).await?,
            };
            let account_id = var(env, "CF_ACCOUNT_ID")
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| ApiError::bad_request("CF_ACCOUNT_ID is not configured"))?;
            let api_token = var(env, "CF_API_TOKEN")
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| ApiError::bad_request("CF_API_TOKEN is not configured"))?;
            (
                TenantRoute::Remote {
                    account_id,
                    database_id: db_id.clone(),
                    api_token,
                },
                None,
                Some(db_id),
            )
        }
        _ => return Err(ApiError::bad_request("\"mode\" must be binding or remote")),
    };
    let previous = current_tenant_route();
    set_tenant_route(route);
    let copied = if body.copy_data {
        copy_shared_to_target(env).await
    } else {
        Ok(0)
    };
    set_tenant_route(previous);
    let copied = copied?;
    let mode = if database_id.is_some() {
        "remote"
    } else {
        "binding"
    };
    shared_run(
        env,
        "UPDATE tenant SET mode = ?, binding_name = ?, database_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[
            mode.into(),
            binding_name.into(),
            database_id.into(),
            id.into(),
        ],
    )
    .await?;
    let row = load_tenant(env, id).await?;
    Ok(ApiResponse::ok(json!({
        "tenant": row,
        "copiedRows": copied,
        "previousMode": existing.mode,
    })))
}

pub async fn usage(env: &Env, user: &AuthUser, id: &str) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let row = load_tenant(env, id).await?;
    let limit = if row.storage_limit_bytes > 0 {
        row.storage_limit_bytes
    } else {
        DEFAULT_LIMIT_BYTES
    };
    let percent = if limit > 0 {
        ((row.storage_used_bytes as f64) / (limit as f64) * 100.0 * 10.0).round() / 10.0
    } else {
        0.0
    };
    Ok(ApiResponse::ok(json!({
        "tenant": row,
        "usedBytes": row.storage_used_bytes,
        "limitBytes": limit,
        "usedPercent": percent,
        "storageStatus": row.storage_status,
    })))
}

// ---------- Storage tracking ----------

fn storage_status(used: i64, limit: i64) -> &'static str {
    if limit <= 0 || used <= 0 {
        return "ok";
    }
    if used >= limit {
        "full"
    } else if used.saturating_mul(100) >= limit.saturating_mul(95) {
        "critical"
    } else if used.saturating_mul(100) >= limit.saturating_mul(80) {
        "warning"
    } else {
        "ok"
    }
}

pub async fn refresh_storage_for(env: &Env, tenant_id: &str) -> Result<(), ApiError> {
    let row = match load_tenant_if_exists(env, tenant_id).await? {
        Some(row) => row,
        None => return Ok(()),
    };
    let env_limit = var(env, "D1_MAX_BYTES")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_LIMIT_BYTES);
    let limit = if row.storage_limit_bytes == DEFAULT_LIMIT_BYTES {
        env_limit
    } else {
        row.storage_limit_bytes
    };
    let database_id = row.database_id.clone().or_else(|| {
        if row.mode == "shared" {
            var(env, "SHARED_DATABASE_ID").filter(|v| !v.trim().is_empty())
        } else {
            None
        }
    });
    let mut used = row.storage_used_bytes;
    let mut checked = false;
    if let Some(db_id) = database_id {
        if var(env, "CF_API_TOKEN").is_some() && var(env, "CF_ACCOUNT_ID").is_some() {
            if let Ok(value) =
                cf_api(env, Method::Get, &format!("/d1/database/{db_id}"), None).await
            {
                if let Some(size) = value
                    .pointer("/result/file_size")
                    .or_else(|| value.pointer("/result/database_size"))
                    .or_else(|| value.pointer("/result/size"))
                    .and_then(Value::as_i64)
                {
                    used = size;
                    checked = true;
                }
            }
        }
    }
    let status = if checked {
        storage_status(used, limit).to_string()
    } else {
        row.storage_status.clone()
    };
    shared_run(
        env,
        "UPDATE tenant SET storage_used_bytes = ?, storage_limit_bytes = ?, storage_status = ?, storage_checked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[
            used.into(),
            limit.into(),
            status.clone().into(),
            row.id.clone().into(),
        ],
    )
    .await?;
    if status != row.storage_status && status != "ok" {
        worker::console_warn!(
            "tenant {} database storage is {} ({} of {} bytes)",
            row.id,
            status,
            used,
            limit
        );
    }
    Ok(())
}
