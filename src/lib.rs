mod access;
mod auth;
mod error;
mod handlers;
mod secrets;
mod util;

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::json;
use worker::{
    event, Context, Env, Headers, Request, Response, ResponseBuilder, ScheduleContext,
    ScheduledEvent,
};

use crate::access::{accessible_projects, resolve_project_key};
use crate::error::ApiError;
use crate::handlers::{
    account, background, docs, email_templates, extras, fields, git, god, issues, oauth, openapi,
    passkey, platform, projects, runtime, sync, tenants, workspaces,
};
use crate::util::{clear_tenant_route, first, parse_id, set_tenant_route, var, ApiResponse};

pub struct HttpReq {
    pub method: String,
    pub path: String,
    pub segments: Vec<String>,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub origin: String,
    pub secure: bool,
}

impl HttpReq {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

fn trusted_origins(env: &Env, http: &HttpReq) -> Vec<String> {
    let mut allowed: Vec<String> = var(env, "ALLOWED_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if !allowed.iter().any(|o| o == &http.origin) {
        allowed.push(http.origin.clone());
    }
    allowed
}

fn csrf_rejected(env: &Env, http: &HttpReq) -> bool {
    if matches!(http.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
        return false;
    }
    if http.path.starts_with("/api/auth/")
        || http.path.starts_with("/scim/")
        || http.path.starts_with("/oauth/")
        || http.path.starts_with("/.well-known/")
    {
        return false;
    }
    let has_session_cookie = http
        .header("cookie")
        .map(|c| c.contains("session_token="))
        .unwrap_or(false);
    if !has_session_cookie {
        return false;
    }
    if http.headers.contains_key("authorization") || http.headers.contains_key("x-api-key") {
        return false;
    }
    let allowed = trusted_origins(env, http);
    if let Some(origin) = http.header("origin") {
        return !allowed.iter().any(|o| o == origin);
    }
    if let Some(site) = http.header("sec-fetch-site") {
        return site != "same-origin" && site != "none";
    }
    false
}

fn into_worker_response(resp: ApiResponse) -> worker::Result<Response> {
    if let Some(mut stream) = resp.stream {
        let headers = stream.headers_mut();
        for (name, value) in &resp.headers {
            if name != "content-type" {
                headers.set(name, value)?;
            }
        }
        return Ok(stream);
    }
    let headers = Headers::new();
    for (name, value) in &resp.headers {
        headers.append(name, value)?;
    }
    let builder = ResponseBuilder::new()
        .with_status(resp.status)
        .with_headers(headers);
    if resp.status == 204 || resp.body.is_empty() {
        Ok(builder.fixed(Vec::new()))
    } else {
        Ok(builder.fixed(resp.body))
    }
}

fn is_api_path(path: &str) -> bool {
    let first = path.trim_start_matches('/').split('/').next().unwrap_or("");
    matches!(
        first,
        "api"
            | "health"
            | "me"
            | "account"
            | "workspaces"
            | "teams"
            | "projects"
            | "issues"
            | "columns"
            | "labels"
            | "issue-types"
            | "roles"
            | "views"
            | "cycles"
            | "initiatives"
            | "webhooks"
            | "invites"
            | "share"
            | "attachments"
            | "comments"
            | "sync"
            | "auth-config"
            | "embed-sites"
            | "checklists"
            | "worklogs"
            | "documents"
            | "note-boards"
            | "notifications"
            | "actions"
            | "dashboards"
            | "favorites"
            | "boards"
            | "import-jobs"
            | "push"
            | "link-preview"
            | "ai-agents"
            | "agent-skills"
            | "agent-schedules"
            | "avatars"
            | "oauth"
            | "jobs"
            | "admin"
            | "god"
            | "openapi.json"
            | ".well-known"
    )
}

async fn dispatch(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    if let Some(result) = platform::handle_scim(env, req).await {
        return result;
    }
    if let Some(result) = oauth::handle_oauth(env, req).await {
        return result;
    }
    let segs: Vec<&str> = req.segments.iter().map(String::as_str).collect();
    let seg = segs.as_slice();

    match (req.method.as_str(), seg) {
        // Multi-tenant administration (instance owner only)
        ("GET", ["admin", "tenants"]) => {
            let user = auth::require_auth(env, req).await?;
            return tenants::list(env, &user).await;
        }
        ("POST", ["admin", "tenants"]) => {
            let user = auth::require_auth(env, req).await?;
            return tenants::create(env, &user, req).await;
        }
        ("GET", ["admin", "tenants", id]) => {
            let user = auth::require_auth(env, req).await?;
            return tenants::get(env, &user, id).await;
        }
        ("PATCH", ["admin", "tenants", id]) => {
            let user = auth::require_auth(env, req).await?;
            return tenants::update(env, &user, id, req).await;
        }
        ("DELETE", ["admin", "tenants", id]) => {
            let user = auth::require_auth(env, req).await?;
            return tenants::delete(env, &user, id).await;
        }
        ("POST", ["admin", "tenants", id, "provision"]) => {
            let user = auth::require_auth(env, req).await?;
            return tenants::provision(env, &user, id).await;
        }
        ("POST", ["admin", "tenants", id, "migrate"]) => {
            let user = auth::require_auth(env, req).await?;
            return tenants::migrate(env, &user, id, req).await;
        }
        ("GET", ["admin", "tenants", id, "usage"]) => {
            let user = auth::require_auth(env, req).await?;
            return tenants::usage(env, &user, id).await;
        }
        ("GET", ["admin", "email-templates"]) => {
            let user = auth::require_auth(env, req).await?;
            return email_templates::list_templates(env, &user).await;
        }
        ("POST", ["admin", "email-templates"]) => {
            let user = auth::require_auth(env, req).await?;
            return email_templates::create_template(env, &user, req).await;
        }
        ("PUT", ["admin", "email-templates", key]) => {
            let user = auth::require_auth(env, req).await?;
            return email_templates::update_template(env, &user, key, req).await;
        }
        ("DELETE", ["admin", "email-templates", key]) => {
            let user = auth::require_auth(env, req).await?;
            return email_templates::delete_template(env, &user, key).await;
        }
        ("POST", ["mcp"]) => return runtime::handle_mcp(env, req).await,
        ("POST", ["jobs", "run"]) => {
            let user = auth::require_auth(env, req).await?;
            if user.role != "god" {
                return Err(ApiError::forbidden("Only the instance owner can run jobs"));
            }
            background::run_scheduled(env).await;
            return Ok(ApiResponse::ok(json!({ "status": "ok" })));
        }
        ("GET", ["projects", project_key, "settings"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::get_project_settings(env, &access).await;
        }
        ("PUT", ["projects", project_key, "settings"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::set_project_settings(env, &access, req).await;
        }
        // Agent runner protocol (agent API key auth)
        ("POST", ["agent-chats", "claim"]) => return runtime::agent_claim(env, req).await,
        ("POST", ["agent-chats", "invoke"]) => return runtime::agent_invoke(env, req).await,
        ("POST", ["agent-chats", id, "heartbeat"]) => {
            let message_id = parse_id(id, "chat message")?;
            return runtime::agent_heartbeat(env, req, message_id).await;
        }
        ("POST", ["agent-chats", id, "events"]) => {
            let message_id = parse_id(id, "chat message")?;
            return runtime::agent_event(env, req, message_id).await;
        }
        ("POST", ["agent-chats", id, "result"]) => {
            let message_id = parse_id(id, "chat message")?;
            return runtime::agent_result(env, req, message_id).await;
        }
        // Team integrations
        ("GET", ["teams", id, "integrations"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return runtime::list_integrations(env, &user, team_id).await;
        }
        ("POST", ["teams", id, "integrations"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return runtime::create_integration(env, &user, team_id, req).await;
        }
        ("GET", ["teams", _id, "integrations", "catalog"]) => {
            let _user = auth::require_auth(env, req).await?;
            return Ok(ApiResponse::ok(runtime::integrations_catalog()));
        }
        ("GET", ["teams", id, "integrations", "options"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return runtime::list_integrations(env, &user, team_id).await;
        }
        ("PATCH", ["teams", id, "integrations", item_id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let integration_id = parse_id(item_id, "integration")?;
            return runtime::update_integration(env, &user, team_id, integration_id, req).await;
        }
        ("DELETE", ["teams", id, "integrations", item_id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let integration_id = parse_id(item_id, "integration")?;
            return runtime::delete_integration(env, &user, team_id, integration_id).await;
        }
        ("POST", ["teams", id, "integrations", item_id, "test"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let integration_id = parse_id(item_id, "integration")?;
            return runtime::test_integration(env, &user, team_id, integration_id).await;
        }
        ("GET", ["health"]) | ("GET", ["api"]) => {
            return Ok(ApiResponse::ok(json!({
                "name": "It's a Plan",
                "status": "ok",
                "runtime": "cloudflare-workers-rust",
            })));
        }
        ("GET", ["auth-config"]) => {
            #[derive(Deserialize)]
            struct CountRow {
                n: i64,
            }
            let has_users = first::<CountRow>(env, "SELECT COUNT(*) AS n FROM \"user\"", &[])
                .await?
                .map(|r| r.n)
                .unwrap_or(0)
                > 0;
            let google = auth::oidc_enabled(env, "google");
            let oidc = auth::oidc_enabled(env, "oidc");
            return Ok(ApiResponse::ok(json!({
                "registration": "open",
                "magicLink": true,
                "requireEmailVerification": matches!(
                    var(env, "REQUIRE_EMAIL_VERIFICATION")
                        .map(|v| v.trim().to_lowercase())
                        .as_deref(),
                    Some("1") | Some("true") | Some("yes")
                ),
                "emailEnabled": worker::Env::var(env, "EMAIL_API_KEY").is_ok(),
                "emailPassword": true,
                "google": google,
                "oidc": oidc,
                "oidcLabel": var(env, "OIDC_LABEL").unwrap_or_else(|| "OIDC".into()),
                "passkeys": true,
                "hasUsers": has_users,
            })));
        }
        ("GET", ["embed-sites"]) => return Ok(ApiResponse::ok(json!([]))),
        ("GET", ["openapi.json"]) => return Ok(openapi::spec()),
        ("GET", ["api", "docs"]) => return Ok(openapi::docs()),

        // Owner admin
        ("GET", ["god", "users"]) => {
            let user = auth::require_auth(env, req).await?;
            return god::list_users(env, &user, req).await;
        }
        ("GET", ["god", "users", id]) => {
            let user = auth::require_auth(env, req).await?;
            return god::get_user(env, &user, id).await;
        }
        ("PATCH", ["god", "users", id]) => {
            let user = auth::require_auth(env, req).await?;
            return god::update_user(env, &user, id, req).await;
        }
        ("DELETE", ["god", "users", id]) => {
            let user = auth::require_auth(env, req).await?;
            return god::delete_user(env, &user, id).await;
        }
        ("GET", ["god", "stats"]) => {
            let user = auth::require_auth(env, req).await?;
            return god::stats(env, &user).await;
        }
        ("GET", ["god", "roles"]) => {
            let user = auth::require_auth(env, req).await?;
            return god::list_roles(env, &user).await;
        }

        // Auth
        ("POST", ["api", "auth", "sign-up", "email"]) => return auth::sign_up(env, req).await,
        ("POST", ["api", "auth", "sign-in", "email"]) => return auth::sign_in(env, req).await,
        ("POST", ["api", "auth", "send-verification-email"]) => {
            return auth::send_verification_email(env, req).await;
        }
        ("GET", ["api", "auth", "verify-email"]) | ("POST", ["api", "auth", "verify-email"]) => {
            return auth::verify_email(env, req).await;
        }
        ("POST", ["api", "auth", "magic-link"]) => return auth::magic_link_request(env, req).await,
        ("GET", ["api", "auth", "magic-link", "verify"]) => {
            return auth::magic_link_verify(env, req).await
        }
        ("POST", ["api", "auth", "magic-link", "verify"]) => {
            return auth::magic_link_verify(env, req).await
        }
        ("POST", ["api", "auth", "forgot-password"]) => {
            return auth::forgot_password(env, req).await;
        }
        ("POST", ["api", "auth", "reset-password"]) => {
            return auth::reset_password(env, req).await;
        }
        ("POST", ["api", "auth", "passkey", "login", "options"]) => {
            return passkey::login_options(env, req).await;
        }
        ("POST", ["api", "auth", "passkey", "login", "verify"]) => {
            return passkey::login_verify(env, req).await;
        }
        ("POST", ["api", "auth", "passkey", "register", "options"]) => {
            let user = auth::require_auth(env, req).await?;
            return passkey::register_options(env, req, &user).await;
        }
        ("POST", ["api", "auth", "passkey", "register", "verify"]) => {
            let user = auth::require_auth(env, req).await?;
            return passkey::register_verify(env, req, &user).await;
        }
        ("GET", ["account", "passkeys"]) => {
            let user = auth::require_auth(env, req).await?;
            return passkey::list_passkeys(env, &user).await;
        }
        ("DELETE", ["account", "passkeys", id]) => {
            let user = auth::require_auth(env, req).await?;
            let passkey_id = parse_id(id, "passkey")?;
            return passkey::delete_passkey(env, &user, passkey_id).await;
        }
        ("GET", ["api", "auth", "oauth", provider]) => {
            return auth::oauth_start(env, req, provider).await;
        }
        ("GET", ["api", "auth", "oauth", provider, "callback"]) => {
            return auth::oauth_callback(env, req, provider).await;
        }
        ("POST", ["api", "auth", "sign-out"]) => return auth::sign_out(env, req).await,
        ("GET", ["api", "auth", "get-session"]) => return auth::get_session(env, req).await,
        ("GET", ["me"]) => return auth::me(env, req).await,

        // Account API keys
        ("GET", ["account", "api-keys"]) => {
            let user = auth::require_auth(env, req).await?;
            return auth::list_api_keys(env, &user).await;
        }
        ("POST", ["account", "api-keys"]) => {
            let user = auth::require_auth(env, req).await?;
            return auth::create_api_key(env, &user, req).await;
        }
        ("DELETE", ["account", "api-keys", id]) => {
            let user = auth::require_auth(env, req).await?;
            return auth::delete_api_key(env, &user, id).await;
        }

        // Public share, invite and attachment routes
        ("GET", ["share", "issue", token]) => return issues::get_shared_issue(env, token).await,
        ("GET", ["attachments", public_id, "raw"]) => {
            return issues::get_attachment_raw(env, public_id).await
        }
        ("GET", ["invites", token]) => return workspaces::get_invite(env, token).await,
        ("POST", ["invites", token, "accept"]) => {
            let user = auth::require_auth(env, req).await?;
            return workspaces::accept_invite(env, &user, token).await;
        }
        ("POST", ["invites", token, "reject"]) => {
            let _user = auth::require_auth(env, req).await?;
            return workspaces::reject_invite(env, token).await;
        }

        // Workspaces
        ("GET", ["workspaces"]) => {
            let user = auth::require_auth(env, req).await?;
            return workspaces::list_workspaces(env, &user).await;
        }
        ("POST", ["workspaces"]) => {
            let user = auth::require_auth(env, req).await?;
            return workspaces::create_workspace(env, &user, req).await;
        }
        ("GET", ["workspaces", ws]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return workspaces::get_workspace(env, &user, ws_id).await;
        }
        ("PATCH", ["workspaces", ws]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return workspaces::update_workspace(env, &user, ws_id, req).await;
        }
        ("POST", ["workspaces", ws, "managers"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return workspaces::add_workspace_manager(env, &user, ws_id, req).await;
        }
        ("DELETE", ["workspaces", ws, "managers", user_id]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return workspaces::remove_workspace_manager(env, &user, ws_id, user_id).await;
        }
        ("POST", ["workspaces", ws, "teams"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return workspaces::create_team(env, &user, ws_id, req).await;
        }
        ("GET", ["workspaces", ws, "teams"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            let _ = crate::access::require_workspace(env, &user, ws_id).await?;
            #[derive(Deserialize)]
            struct TeamListRow {
                id: i64,
                name: String,
                slug: Option<String>,
                created_at: String,
            }
            let rows: Vec<TeamListRow> = crate::util::all(
                env,
                "SELECT id, name, slug, created_at FROM team WHERE workspace_id = ? ORDER BY id",
                &[ws_id.into()],
            )
            .await?;
            let items: Vec<_> = rows
                .into_iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "name": t.name,
                        "slug": t.slug,
                        "createdAt": t.created_at,
                    })
                })
                .collect();
            return Ok(ApiResponse::ok(items));
        }
        ("GET", ["workspaces", ws, "initiatives"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return projects::list_initiatives(env, &user, ws_id).await;
        }
        ("POST", ["workspaces", ws, "initiatives"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return projects::create_initiative(env, &user, ws_id, req).await;
        }
        ("PATCH", ["initiatives", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "initiative")?;
            return projects::update_initiative(env, &user, item_id, req).await;
        }
        ("DELETE", ["initiatives", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "initiative")?;
            return projects::delete_initiative(env, &user, item_id).await;
        }

        // Teams
        ("GET", ["teams"]) => {
            let user = auth::require_auth(env, req).await?;
            return workspaces::list_teams(env, &user).await;
        }
        ("GET", ["teams", id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return workspaces::get_team(env, &user, team_id).await;
        }
        ("PATCH", ["teams", id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return workspaces::update_team(env, &user, team_id, req).await;
        }
        ("DELETE", ["teams", id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return workspaces::delete_team(env, &user, team_id).await;
        }
        ("GET", ["teams", id, "members"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return workspaces::list_team_members(env, &user, team_id).await;
        }
        ("POST", ["teams", id, "members"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return workspaces::add_team_member(env, &user, team_id, req).await;
        }
        ("PATCH", ["teams", id, "members", target]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return workspaces::update_team_member(env, &user, team_id, target, req).await;
        }
        ("DELETE", ["teams", id, "members", target]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return workspaces::remove_team_member(env, &user, team_id, target).await;
        }
        ("GET", ["teams", id, "projects"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            workspaces::require_team_access(env, &user, team_id).await?;
            let items: Vec<_> = accessible_projects(env, &user)
                .await?
                .into_iter()
                .filter(|p| p.project.team_id == team_id)
                .map(|p| projects::project_dto(&p))
                .collect();
            return Ok(ApiResponse::ok(items));
        }
        ("POST", ["teams", id, "projects"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return projects::create_project(env, &user, team_id, req).await;
        }

        // Projects
        ("GET", ["projects"]) => {
            let user = auth::require_auth(env, req).await?;
            return projects::list_projects(env, &user).await;
        }
        ("GET", ["projects", project_key]) => {
            let user = auth::require_auth(env, req).await?;
            if *project_key == "note-boards" {
                return docs::list_all_note_boards(env, &user).await;
            }
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::get_project(&access, env).await;
        }
        ("PATCH", ["projects", project_key]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::update_project(env, &access, req).await;
        }
        ("DELETE", ["projects", project_key]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::delete_project(env, &access).await;
        }
        ("POST", ["projects", project_key, "archive"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::set_project_archived(env, &access, true).await;
        }
        ("POST", ["projects", project_key, "restore"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::set_project_archived(env, &access, false).await;
        }

        ("GET", ["projects", project_key, "settings", "auto-archive"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::get_auto_archive(env, &access).await;
        }
        ("PATCH", ["projects", project_key, "settings", "auto-archive"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::update_auto_archive(env, &access, req).await;
        }

        // Columns
        ("POST", ["projects", project_key, "columns"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::create_column(env, &access, req).await;
        }
        ("GET", ["projects", project_key, "columns"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let scaffold = projects::get_project(&access, env).await?;
            let value: serde_json::Value =
                serde_json::from_slice(&scaffold.body).unwrap_or(json!({}));
            return Ok(ApiResponse::ok(
                value.get("columns").cloned().unwrap_or(json!([])),
            ));
        }
        ("PATCH", ["columns", id]) => {
            let user = auth::require_auth(env, req).await?;
            let column_id = parse_id(id, "column")?;
            return projects::update_column(env, &user, column_id, req).await;
        }
        ("DELETE", ["columns", id]) => {
            let user = auth::require_auth(env, req).await?;
            let column_id = parse_id(id, "column")?;
            return projects::delete_column(env, &user, column_id).await;
        }

        // Issue types
        ("GET", ["projects", project_key, "issue-types"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::list_issue_types(env, &access).await;
        }
        ("POST", ["projects", project_key, "issue-types"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::create_issue_type(env, &access, req).await;
        }
        ("PATCH", ["issue-types", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "issue type")?;
            return projects::update_issue_type(env, &user, item_id, req).await;
        }
        ("DELETE", ["issue-types", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "issue type")?;
            return projects::delete_issue_type(env, &user, item_id).await;
        }

        // Labels
        ("GET", ["projects", project_key, "labels"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::list_labels(env, &access).await;
        }
        ("POST", ["projects", project_key, "labels"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::create_label(env, &access, req).await;
        }
        ("PATCH", ["labels", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "label")?;
            return projects::update_label(env, &user, item_id, req).await;
        }
        ("DELETE", ["labels", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "label")?;
            return projects::delete_label(env, &user, item_id).await;
        }

        // Project members, roles, views, cycles, webhooks, invites
        ("GET", ["projects", project_key, "members"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::list_project_members(env, &access).await;
        }
        ("POST", ["projects", project_key, "members"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::add_project_member(env, &user, &access, req).await;
        }
        ("PATCH", ["projects", project_key, "members", target]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::update_project_member(env, &user, &access, target, req).await;
        }
        ("DELETE", ["projects", project_key, "members", target]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::remove_project_member(env, &user, &access, target).await;
        }
        ("GET", ["projects", project_key, "roles"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::list_roles(env, &access).await;
        }
        ("POST", ["projects", project_key, "roles"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::create_role(env, &access, req).await;
        }
        ("PATCH", ["roles", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "role")?;
            return projects::update_role(env, &user, item_id, req).await;
        }
        ("DELETE", ["roles", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "role")?;
            return projects::delete_role(env, &user, item_id).await;
        }
        ("GET", ["projects", project_key, "views"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::list_views(env, &user, &access).await;
        }
        ("POST", ["projects", project_key, "views"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::create_view(env, &user, &access, req).await;
        }
        ("PATCH", ["views", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "view")?;
            return projects::update_view(env, &user, item_id, req).await;
        }
        ("DELETE", ["views", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "view")?;
            return projects::delete_view(env, &user, item_id).await;
        }
        ("GET", ["projects", project_key, "cycles"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::list_cycles(env, &access).await;
        }
        ("POST", ["projects", project_key, "cycles"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::create_cycle(env, &access, req).await;
        }
        ("PATCH", ["cycles", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "cycle")?;
            return projects::update_cycle(env, &user, item_id, req).await;
        }
        ("DELETE", ["cycles", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "cycle")?;
            return projects::delete_cycle(env, &user, item_id).await;
        }
        ("GET", ["projects", project_key, "webhooks"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::list_webhooks(env, &access).await;
        }
        ("POST", ["projects", project_key, "webhooks"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return projects::create_webhook(env, &access, req).await;
        }
        ("DELETE", ["webhooks", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "webhook")?;
            return projects::delete_webhook(env, &user, item_id).await;
        }
        ("PATCH", ["webhooks", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "webhook")?;
            return projects::update_webhook(env, &user, item_id, req).await;
        }
        ("POST", ["webhooks", id, "test"]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "webhook")?;
            return projects::test_webhook(env, &user, item_id).await;
        }
        ("GET", ["projects", project_key, "webhooks", item_id, "deliveries"]) => {
            let user = auth::require_auth(env, req).await?;
            let _access = resolve_project_key(env, &user, project_key).await?;
            let webhook_id = parse_id(item_id, "webhook")?;
            return projects::list_webhook_deliveries(env, &user, webhook_id).await;
        }
        ("POST", ["projects", project_key, "invites"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return workspaces::create_invite(env, &user, &access, req).await;
        }

        // Project issues
        ("GET", ["projects", project_key, "issues"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return issues::list_issues(env, &access, req).await;
        }
        ("POST", ["projects", project_key, "issues"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return issues::create_issue(env, &user, &access, req).await;
        }
        ("GET", ["projects", project_key, "issues", "board"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return issues::board_issues(env, &access).await;
        }
        ("GET", ["projects", project_key, "issues", "archived"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return issues::archived_issues(env, &access).await;
        }
        ("GET", ["projects", project_key, "issues", "search"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return issues::list_issues(env, &access, req).await;
        }
        ("GET", ["projects", project_key, "issues", sequence]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let seq = parse_id(sequence, "issue number")?;
            return issues::get_issue_by_sequence(env, &access, seq).await;
        }

        // Cross-project issues
        ("GET", ["issues"]) => {
            let user = auth::require_auth(env, req).await?;
            return issues::list_issues_all(env, &user, req).await;
        }
        ("GET", ["issues", "search"]) => {
            let user = auth::require_auth(env, req).await?;
            return issues::search_issues_all(env, &user, req).await;
        }
        ("GET", ["issues", id]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::get_issue(env, &user, issue_id).await;
        }
        ("PATCH", ["issues", id]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::update_issue(env, &user, issue_id, req).await;
        }
        ("DELETE", ["issues", id]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::delete_issue(env, &user, issue_id).await;
        }
        ("POST", ["issues", id, "archive"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::set_issue_archived(env, &user, issue_id, true).await;
        }
        ("POST", ["issues", id, "restore"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::set_issue_archived(env, &user, issue_id, false).await;
        }
        ("GET", ["issues", id, "comments"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::list_comments(env, &user, issue_id).await;
        }
        ("POST", ["issues", id, "comments"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::create_comment(env, &user, issue_id, req).await;
        }
        ("GET", ["issues", id, "activity"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::list_activity(env, &user, issue_id).await;
        }
        ("POST", ["issues", id, "links"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::add_link(env, &user, issue_id, req).await;
        }
        ("DELETE", ["issues", id, "links", link]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            let link_id = parse_id(link, "link")?;
            return issues::remove_link(env, &user, issue_id, link_id).await;
        }
        ("POST", ["issues", id, "share"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::create_share(env, &user, issue_id, req).await;
        }
        ("DELETE", ["issues", id, "share"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::revoke_share(env, &user, issue_id).await;
        }
        ("GET", ["issues", id, "attachments"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::list_attachments(env, &user, issue_id).await;
        }
        ("POST", ["issues", id, "attachments"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return issues::create_attachment(env, &user, issue_id, req).await;
        }
        ("DELETE", ["attachments", id]) => {
            let user = auth::require_auth(env, req).await?;
            let attachment_id = parse_id(id, "attachment")?;
            return issues::delete_attachment(env, &user, attachment_id).await;
        }
        ("PATCH", ["comments", id]) => {
            let user = auth::require_auth(env, req).await?;
            let comment_id = parse_id(id, "comment")?;
            return issues::update_comment(env, &user, comment_id, req).await;
        }
        ("DELETE", ["comments", id]) => {
            let user = auth::require_auth(env, req).await?;
            let comment_id = parse_id(id, "comment")?;
            return issues::delete_comment(env, &user, comment_id).await;
        }
        ("GET", ["sync", "rev"]) => {
            let user = auth::require_auth(env, req).await?;
            return sync::get_revs(env, &user, req).await;
        }

        // Custom fields
        ("GET", ["projects", project_key, "custom-fields"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return fields::list_custom_fields(env, &access, req).await;
        }
        ("POST", ["projects", project_key, "custom-fields"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return fields::create_custom_field(env, &access, req).await;
        }
        ("PATCH", ["projects", project_key, "custom-fields", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let field_id = parse_id(id, "custom field")?;
            return fields::update_custom_field(env, &access, field_id, req).await;
        }
        ("DELETE", ["projects", project_key, "custom-fields", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let field_id = parse_id(id, "custom field")?;
            return fields::delete_custom_field(env, &access, field_id).await;
        }
        ("PUT", ["issues", id, "fields", field_id]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            let field_id = parse_id(field_id, "custom field")?;
            return fields::set_issue_custom_value(env, &user, issue_id, field_id, req).await;
        }
        ("POST", ["issues", id, "move"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::move_issue(env, &user, issue_id, req).await;
        }

        // Checklists
        ("GET", ["issues", id, "checklists"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::list_checklists(env, &user, issue_id).await;
        }
        ("POST", ["issues", id, "checklists"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::create_checklist(env, &user, issue_id, req).await;
        }
        ("PUT", ["issues", id, "checklists", "reorder"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::reorder_checklists(env, &user, issue_id, req).await;
        }
        ("PATCH", ["checklists", id]) => {
            let user = auth::require_auth(env, req).await?;
            let checklist_id = parse_id(id, "checklist")?;
            return fields::update_checklist(env, &user, checklist_id, req).await;
        }
        ("DELETE", ["checklists", id]) => {
            let user = auth::require_auth(env, req).await?;
            let checklist_id = parse_id(id, "checklist")?;
            return fields::delete_checklist(env, &user, checklist_id).await;
        }
        ("POST", ["checklists", id, "items"]) => {
            let user = auth::require_auth(env, req).await?;
            let checklist_id = parse_id(id, "checklist")?;
            return fields::add_checklist_item(env, &user, checklist_id, req).await;
        }
        ("POST", ["checklists", id, "items", "batch"]) => {
            let user = auth::require_auth(env, req).await?;
            let checklist_id = parse_id(id, "checklist")?;
            return fields::batch_checklist_items(env, &user, checklist_id, req).await;
        }
        ("PUT", ["checklists", id, "items", "reorder"]) => {
            let user = auth::require_auth(env, req).await?;
            let checklist_id = parse_id(id, "checklist")?;
            return fields::reorder_checklist_items(env, &user, checklist_id, req).await;
        }
        ("PATCH", ["checklists", "items", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "checklist item")?;
            return fields::update_checklist_item(env, &user, item_id, req).await;
        }
        ("DELETE", ["checklists", "items", id]) => {
            let user = auth::require_auth(env, req).await?;
            let item_id = parse_id(id, "checklist item")?;
            return fields::delete_checklist_item(env, &user, item_id).await;
        }

        // Work logs
        ("GET", ["issues", id, "worklogs"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::list_worklogs(env, &user, issue_id).await;
        }
        ("POST", ["issues", id, "worklogs"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::create_worklog(env, &user, issue_id, req).await;
        }
        ("PATCH", ["worklogs", id]) => {
            let user = auth::require_auth(env, req).await?;
            let worklog_id = parse_id(id, "work log")?;
            return fields::update_worklog(env, &user, worklog_id, req).await;
        }
        ("DELETE", ["worklogs", id]) => {
            let user = auth::require_auth(env, req).await?;
            let worklog_id = parse_id(id, "work log")?;
            return fields::delete_worklog(env, &user, worklog_id).await;
        }

        // Issue templates
        ("GET", ["projects", project_key, "issue-templates"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return fields::list_issue_templates(env, &access).await;
        }
        ("POST", ["projects", project_key, "issue-templates"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return fields::create_issue_template(env, &user, &access, req).await;
        }
        ("PATCH", ["projects", project_key, "issue-templates", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let template_id = parse_id(id, "issue template")?;
            return fields::update_issue_template(env, &access, template_id, req).await;
        }
        ("DELETE", ["projects", project_key, "issue-templates", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let template_id = parse_id(id, "issue template")?;
            return fields::delete_issue_template(env, &access, template_id).await;
        }

        // Issue favorites, watchers and comment reactions
        ("PUT", ["issues", id, "favorite"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::favorite_issue(env, &user, issue_id, true).await;
        }
        ("DELETE", ["issues", id, "favorite"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::favorite_issue(env, &user, issue_id, false).await;
        }
        ("POST", ["issues", id, "watch"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::watch_issue(env, &user, issue_id, true).await;
        }
        ("DELETE", ["issues", id, "watch"]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::watch_issue(env, &user, issue_id, false).await;
        }
        ("PUT", ["issues", id, "watchers", target]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::set_watcher(env, &user, issue_id, target, true).await;
        }
        ("DELETE", ["issues", id, "watchers", target]) => {
            let user = auth::require_auth(env, req).await?;
            let issue_id = parse_id(id, "issue")?;
            return fields::set_watcher(env, &user, issue_id, target, false).await;
        }
        ("POST", ["comments", id, "reactions"]) => {
            let user = auth::require_auth(env, req).await?;
            let comment_id = parse_id(id, "comment")?;
            return fields::add_reaction(env, &user, comment_id, req).await;
        }
        ("DELETE", ["comments", id, "reactions", emoji]) => {
            let user = auth::require_auth(env, req).await?;
            let comment_id = parse_id(id, "comment")?;
            return fields::remove_reaction(env, &user, comment_id, emoji).await;
        }

        // Favorites
        ("GET", ["workspaces", ws, "favorites"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return extras::list_favorites(env, &user, ws_id).await;
        }
        ("PUT", ["workspaces", ws, "favorites", "layout"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return extras::set_favorite_layout(env, &user, ws_id, req).await;
        }
        ("POST", ["workspaces", ws, "favorites", "folders"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return extras::create_favorite_folder(env, &user, ws_id, req).await;
        }
        ("PATCH", ["favorites", "folders", id]) => {
            let user = auth::require_auth(env, req).await?;
            let folder_id = parse_id(id, "favorites folder")?;
            return extras::update_favorite_folder(env, &user, folder_id, req).await;
        }
        ("DELETE", ["favorites", "folders", id]) => {
            let user = auth::require_auth(env, req).await?;
            let folder_id = parse_id(id, "favorites folder")?;
            return extras::delete_favorite_folder(env, &user, folder_id).await;
        }

        // Boards
        ("GET", ["boards"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::list_boards(env, &user, req).await;
        }
        ("POST", ["boards"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::create_board(env, &user, req).await;
        }
        ("PATCH", ["boards", id]) => {
            let user = auth::require_auth(env, req).await?;
            let board_id = parse_id(id, "board")?;
            return extras::update_board(env, &user, board_id, req).await;
        }
        ("DELETE", ["boards", id]) => {
            let user = auth::require_auth(env, req).await?;
            let board_id = parse_id(id, "board")?;
            return extras::delete_board(env, &user, board_id).await;
        }
        ("PUT", ["boards", id, "favorite"]) => {
            let user = auth::require_auth(env, req).await?;
            let board_id = parse_id(id, "board")?;
            return extras::favorite_board(env, &user, board_id, true).await;
        }
        ("DELETE", ["boards", id, "favorite"]) => {
            let user = auth::require_auth(env, req).await?;
            let board_id = parse_id(id, "board")?;
            return extras::favorite_board(env, &user, board_id, false).await;
        }

        // Dashboards
        ("GET", ["projects", project_key, "dashboards"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::list_dashboards(env, &access).await;
        }
        ("POST", ["projects", project_key, "dashboards"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::create_dashboard(env, &user, &access, req).await;
        }
        ("PUT", ["projects", project_key, "dashboards", "reorder"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::reorder_dashboards(env, &access, req).await;
        }
        ("PATCH", ["dashboards", id]) => {
            let user = auth::require_auth(env, req).await?;
            let dashboard_id = parse_id(id, "dashboard")?;
            return extras::update_dashboard(env, &user, dashboard_id, req).await;
        }
        ("DELETE", ["dashboards", id]) => {
            let user = auth::require_auth(env, req).await?;
            let dashboard_id = parse_id(id, "dashboard")?;
            return extras::delete_dashboard(env, &user, dashboard_id).await;
        }

        // Actions
        ("GET", ["projects", project_key, "actions"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::list_actions(env, &access, false).await;
        }
        ("GET", ["projects", project_key, "actions", "quick"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::list_actions(env, &access, true).await;
        }
        ("POST", ["projects", project_key, "actions"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::create_action(env, &access, req).await;
        }
        ("PUT", ["projects", project_key, "actions", "reorder"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::reorder_actions(env, &access, req).await;
        }
        ("PATCH", ["actions", id]) => {
            let user = auth::require_auth(env, req).await?;
            let action_id = parse_id(id, "action")?;
            return extras::update_action(env, &user, action_id, req).await;
        }
        ("DELETE", ["actions", id]) => {
            let user = auth::require_auth(env, req).await?;
            let action_id = parse_id(id, "action")?;
            return extras::delete_action(env, &user, action_id).await;
        }

        // Project templates
        ("GET", ["workspaces", ws, "project-templates"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return extras::list_project_templates(env, &user, ws_id).await;
        }
        ("POST", ["workspaces", _ws, "project-templates", "preview"]) => {
            let _user = auth::require_auth(env, req).await?;
            return extras::template_preview(req).await;
        }
        ("POST", ["workspaces", ws, "project-templates", "import"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return extras::create_project_template(env, &user, ws_id, req).await;
        }
        ("POST", ["workspaces", ws, "project-templates"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return extras::create_project_template(env, &user, ws_id, req).await;
        }
        ("GET", ["workspaces", ws, "project-templates", id]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            let template_id = parse_id(id, "project template")?;
            return extras::get_project_template(env, &user, ws_id, template_id).await;
        }
        ("GET", ["workspaces", ws, "project-templates", id, "export"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            let template_id = parse_id(id, "project template")?;
            return extras::export_project_template(env, &user, ws_id, template_id).await;
        }
        ("PATCH", ["workspaces", ws, "project-templates", id]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            let template_id = parse_id(id, "project template")?;
            return extras::update_project_template(env, &user, ws_id, template_id, req).await;
        }
        ("DELETE", ["workspaces", ws, "project-templates", id]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            let template_id = parse_id(id, "project template")?;
            return extras::delete_project_template(env, &user, ws_id, template_id).await;
        }

        // Notifications, preferences, avatars, push, misc
        ("GET", ["notifications"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::list_notifications(env, &user, req, false).await;
        }
        ("GET", ["notifications", "unread"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::notifications_unread(env, &user).await;
        }
        ("POST", ["notifications", "read-all"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::read_all_notifications(env, &user).await;
        }
        ("DELETE", ["notifications"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::clear_notifications(env, &user).await;
        }
        ("POST", ["notifications", id, "read"]) => {
            let user = auth::require_auth(env, req).await?;
            let nid = parse_id(id, "notification")?;
            return extras::read_notification(env, &user, nid).await;
        }
        ("POST", ["notifications", id, "snooze"]) => {
            let user = auth::require_auth(env, req).await?;
            let nid = parse_id(id, "notification")?;
            return extras::snooze_notification(env, &user, nid, req).await;
        }
        ("DELETE", ["notifications", id]) => {
            let user = auth::require_auth(env, req).await?;
            let nid = parse_id(id, "notification")?;
            return extras::delete_notification(env, &user, nid).await;
        }
        ("GET", ["account", "preferences"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::get_preferences(env, &user).await;
        }
        ("PATCH", ["account", "preferences"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::update_preferences(env, &user, req).await;
        }
        ("GET", ["account", "connected-apps"]) => {
            let user = auth::require_auth(env, req).await?;
            return account::list_connected_apps(env, &user).await;
        }
        ("DELETE", ["account", "connected-apps", client_id]) => {
            let user = auth::require_auth(env, req).await?;
            return account::revoke_connected_app(env, &user, client_id).await;
        }
        ("GET", ["account", "notification-preferences"]) => {
            let user = auth::require_auth(env, req).await?;
            return account::get_notification_preferences(env, &user).await;
        }
        ("PATCH", ["account", "notification-preferences"]) => {
            let user = auth::require_auth(env, req).await?;
            return account::update_notification_preferences(env, &user, req).await;
        }
        ("GET", ["projects", project_key, "notification-preferences"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return account::get_project_notification_preferences(env, &user, &access).await;
        }
        ("PUT", ["projects", project_key, "notification-preferences"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return account::set_project_notification_preferences(env, &user, &access, req).await;
        }
        ("GET", ["teams", id, "notification-settings"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return account::get_team_notification_settings(env, &user, team_id).await;
        }
        ("PATCH", ["teams", id, "notification-settings"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return account::update_team_notification_settings(env, &user, team_id, req).await;
        }
        ("GET", ["me", "home", "counts"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::home_counts(env, &user).await;
        }
        ("POST", ["me", "avatar"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::upload_avatar(env, &user, req).await;
        }
        ("DELETE", ["me", "avatar"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::delete_avatar(env, &user).await;
        }
        ("GET", ["avatars", user_id, "raw"]) => {
            return extras::get_avatar_raw(env, user_id).await;
        }
        ("GET", ["push", "config"]) => return Ok(extras::push_config(env).await),
        ("GET", ["push", "subscriptions"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::list_push_subscriptions(env, &user).await;
        }
        ("POST", ["push", "subscriptions"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::create_push_subscription(env, &user, req).await;
        }
        ("DELETE", ["push", "subscriptions"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::delete_push_subscription(env, &user, req).await;
        }
        ("GET", ["link-preview"]) | ("GET", ["link-previews"]) => {
            let _user = auth::require_auth(env, req).await?;
            return platform::link_preview_fetch(env, req).await;
        }
        ("GET", ["projects", project_key, "import-jobs"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::list_import_jobs(env, &access).await;
        }
        ("POST", ["projects", project_key, "import-jobs"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::create_import_job(env, &user, &access, req).await;
        }
        ("GET", ["projects", project_key, "import-jobs", "export"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::export_project(env, &access).await;
        }
        ("GET", ["import-jobs", id]) => {
            let user = auth::require_auth(env, req).await?;
            let job_id = parse_id(id, "import job")?;
            return extras::get_import_job(env, &user, job_id).await;
        }
        ("POST", ["import-jobs", id, "pause"]) => {
            let user = auth::require_auth(env, req).await?;
            let job_id = parse_id(id, "import job")?;
            return extras::set_import_job_status(env, &user, job_id, "paused").await;
        }
        ("POST", ["import-jobs", id, "resume"]) => {
            let user = auth::require_auth(env, req).await?;
            let job_id = parse_id(id, "import job")?;
            return extras::set_import_job_status(env, &user, job_id, "pending").await;
        }
        ("POST", ["import-jobs", id, "cancel"]) => {
            let user = auth::require_auth(env, req).await?;
            let job_id = parse_id(id, "import job")?;
            return extras::set_import_job_status(env, &user, job_id, "canceled").await;
        }

        // Documents
        ("GET", ["projects", project_key, "documents"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return docs::list_project_documents(env, &user, &access).await;
        }
        ("POST", ["projects", project_key, "documents"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return docs::create_project_document(env, &user, &access, req).await;
        }
        ("GET", ["projects", project_key, "mention-candidates"]) => {
            let user = auth::require_auth(env, req).await?;
            return docs::mention_candidates(env, &user, req, project_key).await;
        }
        ("GET", ["documents", id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::get_document(env, &user, doc_id).await;
        }
        ("PATCH", ["documents", id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::update_document(env, &user, doc_id, req).await;
        }
        ("DELETE", ["documents", id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::delete_document(env, &user, doc_id).await;
        }
        ("POST", ["documents", id, "archive"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::archive_document(env, &user, doc_id, true).await;
        }
        ("POST", ["documents", id, "restore"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::archive_document(env, &user, doc_id, false).await;
        }
        ("POST", ["documents", id, "duplicate"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::duplicate_document(env, &user, doc_id).await;
        }
        ("GET", ["documents", id, "comments"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::list_document_comments(env, &user, doc_id).await;
        }
        ("POST", ["documents", id, "comments"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::create_document_comment(env, &user, doc_id, req).await;
        }
        ("PATCH", ["documents", id, "comments", comment_id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            let cid = parse_id(comment_id, "document comment")?;
            return docs::update_document_comment(env, &user, doc_id, cid, req).await;
        }
        ("DELETE", ["documents", id, "comments", comment_id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            let cid = parse_id(comment_id, "document comment")?;
            return docs::delete_document_comment(env, &user, doc_id, cid).await;
        }
        ("GET", ["documents", id, "issues"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::list_document_issues(env, &user, doc_id).await;
        }
        ("POST", ["documents", id, "issues"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::add_document_issue(env, &user, doc_id, req).await;
        }
        ("DELETE", ["documents", id, "issues", issue_id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            let iid = parse_id(issue_id, "issue")?;
            return docs::remove_document_issue(env, &user, doc_id, iid).await;
        }
        ("GET", ["documents", id, "initiatives"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::list_document_initiatives(env, &user, doc_id).await;
        }
        ("POST", ["documents", id, "initiatives"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::add_document_initiative(env, &user, doc_id, req).await;
        }
        ("DELETE", ["documents", id, "initiatives", initiative_id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            let iid = parse_id(initiative_id, "initiative")?;
            return docs::remove_document_initiative(env, &user, doc_id, iid).await;
        }
        ("POST", ["documents", id, "access"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::set_document_access(env, &user, doc_id, req).await;
        }
        ("GET", ["documents", id, "access-candidates"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::document_access_candidates(env, &user, doc_id).await;
        }
        ("POST", ["documents", id, "lock"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::set_document_locked(env, &user, doc_id, req, true).await;
        }
        ("POST", ["documents", id, "unlock"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::set_document_locked(env, &user, doc_id, req, false).await;
        }
        ("POST", ["documents", id, "session"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::open_document_session(env, &user, doc_id).await;
        }
        ("GET", ["documents", id, "steps"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::get_document_steps(env, &user, doc_id, req).await;
        }
        ("POST", ["documents", id, "steps"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::save_document_steps(env, &user, doc_id, req).await;
        }
        ("GET", ["documents", id, "assets"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::list_document_assets(env, &user, doc_id).await;
        }
        ("POST", ["documents", id, "assets"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::upload_document_asset(env, &user, doc_id, req).await;
        }
        ("POST", ["documents", id, "assets", "import"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::import_document_asset(env, &user, doc_id, req).await;
        }
        ("GET", ["documents", id, "assets", public_id, "view"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::view_document_asset(env, &user, doc_id, public_id).await;
        }
        ("GET", ["documents", id, "assets", public_id, "raw"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::get_document_asset_raw(env, &user, doc_id, public_id).await;
        }
        ("DELETE", ["documents", id, "assets", public_id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::delete_document_asset(env, &user, doc_id, public_id).await;
        }
        ("GET", ["documents", id, "revisions"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::list_document_revisions(env, &user, doc_id).await;
        }
        ("GET", ["documents", id, "revisions", revision_id]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            let rid = parse_id(revision_id, "document revision")?;
            return docs::get_document_revision(env, &user, doc_id, rid).await;
        }
        ("POST", ["documents", id, "revisions", revision_id, "restore"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            let rid = parse_id(revision_id, "document revision")?;
            return docs::restore_document_revision(env, &user, doc_id, rid).await;
        }
        ("GET", ["documents", id, "export"]) => {
            let user = auth::require_auth(env, req).await?;
            let doc_id = parse_id(id, "document")?;
            return docs::export_document(env, &user, doc_id).await;
        }
        ("GET", ["workspaces", ws, "documents"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return docs::list_workspace_documents(env, &user, ws_id, req).await;
        }
        ("POST", ["workspaces", ws, "documents"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return docs::create_workspace_document(env, &user, ws_id, req).await;
        }
        ("GET", ["teams", id, "documents"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return docs::list_team_documents(env, &user, team_id).await;
        }
        ("POST", ["teams", id, "documents"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return docs::create_team_document(env, &user, team_id, req).await;
        }

        // Note boards
        ("GET", ["projects", project_key, "note-boards"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return docs::list_note_boards(env, &access).await;
        }
        ("POST", ["projects", project_key, "note-boards"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return docs::create_note_board(env, &user, &access, req).await;
        }
        ("GET", ["projects", project_key, "note-boards", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let board_id = parse_id(id, "note board")?;
            return docs::get_note_board(env, &access, board_id).await;
        }
        ("PATCH", ["projects", project_key, "note-boards", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let board_id = parse_id(id, "note board")?;
            return docs::update_note_board(env, &user, &access, board_id, req).await;
        }
        ("DELETE", ["projects", project_key, "note-boards", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let board_id = parse_id(id, "note board")?;
            return docs::delete_note_board(env, &access, board_id).await;
        }

        // Analytics
        ("GET", ["projects", project_key, "analytics", "stats"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_stats(env, &access).await;
        }
        ("GET", ["projects", project_key, "analytics", "breakdown"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_breakdown(env, &access).await;
        }
        ("GET", ["projects", project_key, "analytics", "pulse"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_pulse(env, &access, req).await;
        }
        ("GET", ["projects", project_key, "analytics", "activity"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_activity(env, &access, req).await;
        }
        ("GET", ["projects", project_key, "analytics", "throughput"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_throughput(env, &access, req).await;
        }
        ("GET", ["projects", project_key, "analytics", "burnup"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_burnup(env, &access, req).await;
        }
        ("GET", ["projects", project_key, "analytics", "agent-runs"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_agent_runs(env, &access, req).await;
        }
        ("GET", ["projects", project_key, "analytics", "agent-workload"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_agent_workload(env, &access).await;
        }
        ("GET", ["projects", project_key, "analytics", "agent-run-stats"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_agent_run_stats(env, &access).await;
        }
        ("GET", ["projects", project_key, "analytics", "webhook-stats"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::analytics_webhook_stats(env, &access).await;
        }

        // Agents
        ("GET", ["teams", id, "ai-agents"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return extras::list_team_agents(env, &user, team_id).await;
        }
        ("POST", ["teams", id, "ai-agents"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return extras::create_agent(env, &user, team_id, req).await;
        }
        ("GET", ["teams", id, "ai-agents", agent_id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let aid = parse_id(agent_id, "agent")?;
            return extras::get_agent(env, &user, team_id, aid).await;
        }
        ("PATCH", ["teams", id, "ai-agents", agent_id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let aid = parse_id(agent_id, "agent")?;
            return extras::update_agent(env, &user, team_id, aid, req).await;
        }
        ("DELETE", ["teams", id, "ai-agents", agent_id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let aid = parse_id(agent_id, "agent")?;
            return extras::delete_agent(env, &user, team_id, aid).await;
        }
        ("PUT", ["teams", id, "ai-agents", agent_id, "projects"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let aid = parse_id(agent_id, "agent")?;
            return extras::set_agent_projects(env, &user, team_id, aid, req).await;
        }
        ("POST", ["teams", id, "ai-agents", agent_id, "regenerate-key"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let aid = parse_id(agent_id, "agent")?;
            return extras::regenerate_agent_key(env, &user, team_id, aid).await;
        }
        ("GET", ["workspaces", ws, "ai-agents"]) => {
            let user = auth::require_auth(env, req).await?;
            let ws_id = parse_id(ws, "workspace")?;
            return extras::list_workspace_agents(env, &user, ws_id).await;
        }
        ("GET", ["ai-agents"]) => {
            let user = auth::require_auth(env, req).await?;
            return extras::list_accessible_agents(env, &user, req).await;
        }
        ("GET", ["projects", project_key, "ai-agents", "options"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::options_agents_project(env, &access).await;
        }
        ("POST", ["projects", project_key, "ai-agents", agent_id, "chat"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let aid = parse_id(agent_id, "agent")?;
            return extras::send_agent_chat(env, &user, &access, aid, req).await;
        }
        ("GET", ["projects", project_key, "ai-agents", agent_id, "chat"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let aid = parse_id(agent_id, "agent")?;
            return extras::list_agent_chat(env, &user, &access, aid).await;
        }
        ("GET", ["projects", project_key, "ai-agents", agent_id, "chat", message_id, "stream"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let _ = access;
            let aid = parse_id(agent_id, "agent")?;
            let mid = parse_id(message_id, "chat message")?;
            let after = req
                .query
                .get("after")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            return runtime::stream_chat_events(env, &user, project_key, aid, mid, after).await;
        }
        (
            "POST",
            ["projects", project_key, "ai-agents", agent_id, "chat", message_id, "cancel"],
        ) => {
            let user = auth::require_auth(env, req).await?;
            let aid = parse_id(agent_id, "agent")?;
            let mid = parse_id(message_id, "chat message")?;
            return runtime::cancel_chat(env, &user, project_key, aid, mid).await;
        }
        ("GET", ["projects", project_key, "ai-agents", agent_id, "chat", message_id, "events"]) => {
            let user = auth::require_auth(env, req).await?;
            let aid = parse_id(agent_id, "agent")?;
            let mid = parse_id(message_id, "chat message")?;
            return runtime::list_chat_events(env, &user, project_key, aid, mid).await;
        }
        (
            "POST",
            ["projects", project_key, "ai-agents", agent_id, "chat", message_id, "cancel"],
        ) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let aid = parse_id(agent_id, "agent")?;
            let mid = parse_id(message_id, "chat message")?;
            access.require("ai_agents", "read")?;
            let result = crate::util::run(
                env,
                "UPDATE agent_chat_message SET status = 'canceled' WHERE id = ? AND agent_id = ? AND project_id = ?",
                &[mid.into(), aid.into(), access.project.id.into()],
            )
            .await?;
            if crate::util::changes(&result) == 0 {
                return Err(ApiError::not_found("Chat message"));
            }
            return Ok(ApiResponse::no_content());
        }
        ("POST", ["projects", project_key, "ai-agents", agent_id, "run"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let aid = parse_id(agent_id, "agent")?;
            return extras::agent_run_ack(env, &user, &access, aid).await;
        }
        ("GET", ["teams", id, "agent-skills"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return extras::list_team_skills(env, &user, team_id).await;
        }
        ("POST", ["teams", id, "agent-skills"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return extras::create_agent_skill(env, &user, team_id, req).await;
        }
        ("PATCH", ["teams", id, "agent-skills", skill_id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let sid = parse_id(skill_id, "agent skill")?;
            return extras::update_agent_skill(env, &user, team_id, sid, req).await;
        }
        ("DELETE", ["teams", id, "agent-skills", skill_id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let sid = parse_id(skill_id, "agent skill")?;
            return extras::delete_agent_skill(env, &user, team_id, sid).await;
        }
        ("GET", ["projects", project_key, "agent-schedules"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::list_project_schedules(env, &access).await;
        }
        ("POST", ["projects", project_key, "agent-schedules"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::create_project_schedule(env, &access, req).await;
        }
        ("PATCH", ["projects", project_key, "agent-schedules", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let schedule_id = parse_id(id, "schedule")?;
            return extras::update_project_schedule(env, &access, schedule_id, req).await;
        }
        ("DELETE", ["projects", project_key, "agent-schedules", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let schedule_id = parse_id(id, "schedule")?;
            return extras::delete_project_schedule(env, &access, schedule_id).await;
        }

        // Repositories
        ("GET", ["projects", project_key, "repositories"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::list_project_repositories(env, &access).await;
        }
        ("POST", ["projects", project_key, "repositories"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            return extras::connect_project_repository(env, &access, req).await;
        }
        ("DELETE", ["projects", project_key, "repositories", id]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let repo_id = parse_id(id, "repository")?;
            return extras::disconnect_project_repository(env, &access, repo_id).await;
        }
        ("POST", ["projects", project_key, "repositories", id, "sync"]) => {
            let user = auth::require_auth(env, req).await?;
            let access = resolve_project_key(env, &user, project_key).await?;
            let repo_id = parse_id(id, "repository")?;
            return git::sync_repository(env, &access, repo_id).await;
        }

        // Git provider OAuth and webhooks
        ("GET", ["teams", id, "git-connections"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return git::list_connections(env, &user, team_id).await;
        }
        ("GET", ["teams", id, "git-connections", "oauth", "start"]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            return git::oauth_start(env, req, &user, team_id).await;
        }
        ("DELETE", ["teams", id, "git-connections", conn_id]) => {
            let user = auth::require_auth(env, req).await?;
            let team_id = parse_id(id, "team")?;
            let connection_id = parse_id(conn_id, "git connection")?;
            return git::delete_connection(env, &user, team_id, connection_id).await;
        }
        ("GET", ["git", "oauth", "callback"]) => return git::oauth_callback(env, req).await,
        ("POST", ["webhooks", "github"]) => return git::github_webhook(env, req).await,
        ("POST", ["webhooks", "gitlab"]) => return git::gitlab_webhook(env, req).await,

        _ => {}
    }

    if req.method == "GET" {
        if req.path == "/app.js" {
            return Ok(ApiResponse::text(
                200,
                "application/javascript; charset=utf-8",
                include_str!("../web/app.js"),
            ));
        }
        if req.path == "/style.css" {
            return Ok(ApiResponse::text(
                200,
                "text/css; charset=utf-8",
                include_str!("../web/style.css"),
            ));
        }
        if req.path == "/" || req.path == "/index.html" || !is_api_path(&req.path) {
            return Ok(ApiResponse::text(
                200,
                "text/html; charset=utf-8",
                include_str!("../web/index.html"),
            ));
        }
    }
    Err(ApiError::not_found("Route"))
}

#[event(scheduled)]
async fn scheduled(_event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    handlers::background::run_scheduled(&env).await;
}

#[event(fetch)]
async fn fetch(mut req: Request, env: Env, _ctx: Context) -> worker::Result<Response> {
    let url = req.url()?;
    let method = req.method().to_string().to_uppercase();
    let path = url.path().to_string();
    let query: HashMap<String, String> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    let mut headers: HashMap<String, String> = HashMap::new();
    let worker_headers = req.headers();
    for name in [
        "cookie",
        "authorization",
        "x-api-key",
        "origin",
        "sec-fetch-site",
        "host",
        "content-type",
        "x-hub-signature-256",
        "x-github-event",
        "x-tenant-id",
        "x-forwarded-host",
    ] {
        if let Ok(Some(value)) = worker_headers.get(name) {
            headers.insert(name.to_string(), value);
        }
    }
    let secure = url.scheme() == "https";
    let origin = url.origin().ascii_serialization();
    let body = if matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS") {
        Vec::new()
    } else {
        req.bytes().await?
    };
    let segments: Vec<String> = path
        .split('/')
        .filter(|part| !part.is_empty())
        .map(String::from)
        .collect();
    let http = HttpReq {
        method: method.clone(),
        path,
        segments,
        query,
        headers,
        body,
        origin,
        secure,
    };

    if method == "OPTIONS" {
        let mut resp = ApiResponse::no_content();
        if let Some(req_origin) = http.header("origin") {
            let allowed = trusted_origins(&env, &http);
            if allowed.iter().any(|o| o == req_origin) {
                resp = resp
                    .header("access-control-allow-origin", req_origin)
                    .header("access-control-allow-credentials", "true")
                    .header(
                        "access-control-allow-methods",
                        "GET, POST, PUT, PATCH, DELETE, OPTIONS",
                    )
                    .header(
                        "access-control-allow-headers",
                        "Content-Type, Authorization, x-api-key, x-tenant-id",
                    )
                    .header("vary", "Origin")
                    .header("access-control-max-age", "86400");
            }
        }
        return into_worker_response(resp);
    }

    if csrf_rejected(&env, &http) {
        let err = ApiError::new(403, "Cross-site request refused").code("CSRF_ORIGIN_REJECTED");
        let body = json!({ "error": err.message, "code": "CSRF_ORIGIN_REJECTED" }).to_string();
        return into_worker_response(ApiResponse::bytes(
            403,
            "application/json",
            body.into_bytes(),
        ));
    }

    let tenant = match tenants::resolve_request_tenant(&env, &http).await {
        Ok(t) => t,
        Err(e) => {
            return into_worker_response(ApiResponse::bytes(
                e.status,
                "application/json",
                e.to_json().into_bytes(),
            ));
        }
    };
    let is_write = matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE");
    if tenant.storage_status == "full"
        && is_write
        && !http.path.starts_with("/admin/")
        && !http.path.starts_with("/api/auth/")
    {
        let err = ApiError::new(
            507,
            "Tenant database storage is full. Contact the instance owner.",
        )
        .code("TENANT_STORAGE_FULL");
        return into_worker_response(ApiResponse::bytes(
            507,
            "application/json",
            err.to_json().into_bytes(),
        ));
    }
    set_tenant_route(tenant.route.clone());
    let mut resp = match dispatch(&env, &http).await {
        Ok(r) => r,
        Err(e) => ApiResponse::bytes(e.status, "application/json", e.to_json().into_bytes()),
    };
    clear_tenant_route();
    resp = resp.header("x-itsaplan-tenant", &tenant.id);
    if tenant.storage_status != "ok" {
        resp = resp.header("x-itsaplan-storage-warning", &tenant.storage_status);
    }

    if let Some(req_origin) = http.header("origin") {
        let allowed = trusted_origins(&env, &http);
        if allowed.iter().any(|o| o == req_origin) {
            resp = resp
                .header("access-control-allow-origin", req_origin)
                .header("access-control-allow-credentials", "true")
                .header("vary", "Origin");
        }
    }
    resp = resp.header("x-content-type-options", "nosniff");
    if http.path == "/mcp" && resp.status == 401 {
        let metadata = format!("{}/.well-known/oauth-protected-resource/mcp", http.origin);
        resp = resp.header(
            "www-authenticate",
            &format!("Bearer resource_metadata=\"{metadata}\""),
        );
    }
    into_worker_response(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_round_trips() {
        let hash = auth::hash_password("correct horse battery staple").unwrap();
        assert!(auth::verify_password("correct horse battery staple", &hash));
        assert!(!auth::verify_password("wrong password", &hash));
    }

    #[test]
    fn email_normalization_and_validation() {
        assert_eq!(
            util::normalize_email("  User@Example.COM ").unwrap(),
            "user@example.com"
        );
        assert!(util::normalize_email("not-an-email").is_err());
        assert!(util::normalize_email("a @example.com").is_err());
    }

    #[test]
    fn slugify_handles_punctuation() {
        assert_eq!(util::slugify("Hello, World!"), "hello-world");
        assert_eq!(util::slugify("  My Team / 2 "), "my-team-2");
    }

    #[test]
    fn require_text_enforces_bounds() {
        assert_eq!(util::require_text("name", "  abc  ", 1, 10).unwrap(), "abc");
        assert!(util::require_text("name", "", 1, 10).is_err());
        assert!(util::require_text("name", "abcdef", 1, 3).is_err());
    }

    #[test]
    fn b64url_round_trips() {
        let bytes = [0u8, 1, 2, 250, 251, 252, 253, 254, 255];
        let encoded = handlers::push::b64url_encode(&bytes);
        assert_eq!(handlers::push::b64url_decode(&encoded).unwrap(), bytes);
    }

    #[test]
    fn openapi_spec_lists_core_routes() {
        let resp = handlers::openapi::spec();
        assert_eq!(resp.status, 200);
        let doc: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(doc["openapi"], "3.1.0");
        assert!(doc["paths"]["/api/auth/magic-link"]["post"].is_object());
        assert!(doc["paths"]["/account/connected-apps"]["get"].is_object());
        assert!(doc["paths"]["/god/users"]["get"].is_object());
        assert!(doc["paths"]["/mcp"]["post"].is_object());
    }

    #[test]
    fn default_role_permissions_include_core_resources() {
        for permission in [
            "work_items:read",
            "cycles:read",
            "documents:read",
            "members_manage:read",
        ] {
            assert!(access::DEFAULT_ROLE_PERMISSIONS.contains(&permission));
        }
    }
}
