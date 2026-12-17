use serde_json::{json, Map, Value};

use crate::util::ApiResponse;

const ROUTES: &[(&str, &str, &str, &str)] = &[
    ("get", "/health", "Health check", "System"),
    ("get", "/auth-config", "Sign-in configuration", "Auth"),
    (
        "post",
        "/api/auth/sign-up/email",
        "Create an account",
        "Auth",
    ),
    (
        "post",
        "/api/auth/sign-in/email",
        "Sign in with email and password",
        "Auth",
    ),
    ("post", "/api/auth/sign-out", "Sign out", "Auth"),
    ("get", "/api/auth/get-session", "Current session", "Auth"),
    (
        "post",
        "/api/auth/magic-link",
        "Send a magic sign-in link",
        "Auth",
    ),
    (
        "post",
        "/api/auth/magic-link/verify",
        "Verify a magic sign-in link",
        "Auth",
    ),
    (
        "post",
        "/api/auth/forgot-password",
        "Request a password reset",
        "Auth",
    ),
    (
        "post",
        "/api/auth/reset-password",
        "Reset a password",
        "Auth",
    ),
    (
        "post",
        "/api/auth/send-verification-email",
        "Send a verification email",
        "Auth",
    ),
    (
        "get",
        "/api/auth/verify-email",
        "Verify an email address",
        "Auth",
    ),
    (
        "post",
        "/api/auth/passkey/login/options",
        "Start passkey sign-in",
        "Auth",
    ),
    (
        "post",
        "/api/auth/passkey/login/verify",
        "Finish passkey sign-in",
        "Auth",
    ),
    ("get", "/me", "Current user", "Account"),
    ("get", "/account/api-keys", "List API keys", "Account"),
    ("post", "/account/api-keys", "Create an API key", "Account"),
    (
        "delete",
        "/account/api-keys/{id}",
        "Revoke an API key",
        "Account",
    ),
    ("get", "/account/passkeys", "List passkeys", "Account"),
    (
        "delete",
        "/account/passkeys/{id}",
        "Remove a passkey",
        "Account",
    ),
    ("get", "/account/preferences", "Get preferences", "Account"),
    (
        "patch",
        "/account/preferences",
        "Update preferences",
        "Account",
    ),
    (
        "get",
        "/account/connected-apps",
        "List connected applications",
        "Account",
    ),
    (
        "delete",
        "/account/connected-apps/{clientId}",
        "Disconnect an application",
        "Account",
    ),
    (
        "get",
        "/account/notification-preferences",
        "Get notification preferences",
        "Account",
    ),
    (
        "patch",
        "/account/notification-preferences",
        "Update notification preferences",
        "Account",
    ),
    ("get", "/workspaces", "List workspaces", "Workspaces"),
    ("post", "/workspaces", "Create a workspace", "Workspaces"),
    ("get", "/workspaces/{id}", "Get a workspace", "Workspaces"),
    (
        "patch",
        "/workspaces/{id}",
        "Update a workspace",
        "Workspaces",
    ),
    (
        "get",
        "/workspaces/{id}/teams",
        "List workspace teams",
        "Workspaces",
    ),
    (
        "post",
        "/workspaces/{id}/teams",
        "Create a team",
        "Workspaces",
    ),
    (
        "get",
        "/workspaces/{id}/initiatives",
        "List workspace initiatives",
        "Workspaces",
    ),
    (
        "post",
        "/workspaces/{id}/initiatives",
        "Create an initiative",
        "Workspaces",
    ),
    ("get", "/teams", "List teams", "Teams"),
    ("get", "/teams/{id}", "Get a team", "Teams"),
    ("patch", "/teams/{id}", "Update a team", "Teams"),
    ("get", "/teams/{id}/members", "List team members", "Teams"),
    ("post", "/teams/{id}/members", "Add a team member", "Teams"),
    (
        "get",
        "/teams/{id}/notification-settings",
        "Get team notification settings",
        "Teams",
    ),
    (
        "patch",
        "/teams/{id}/notification-settings",
        "Update team notification settings",
        "Teams",
    ),
    (
        "get",
        "/teams/{id}/integrations",
        "List team integrations",
        "Teams",
    ),
    (
        "post",
        "/teams/{id}/integrations",
        "Create a team integration",
        "Teams",
    ),
    ("get", "/teams/{id}/ai-agents", "List team agents", "Agents"),
    ("post", "/teams/{id}/ai-agents", "Create an agent", "Agents"),
    ("get", "/projects", "List projects", "Projects"),
    ("get", "/projects/{projectKey}", "Get a project", "Projects"),
    (
        "patch",
        "/projects/{projectKey}",
        "Update a project",
        "Projects",
    ),
    (
        "delete",
        "/projects/{projectKey}",
        "Delete a project",
        "Projects",
    ),
    (
        "get",
        "/projects/{projectKey}/issues",
        "List issues",
        "Issues",
    ),
    (
        "post",
        "/projects/{projectKey}/issues",
        "Create an issue",
        "Issues",
    ),
    (
        "get",
        "/projects/{projectKey}/issues/board",
        "Board view",
        "Issues",
    ),
    (
        "get",
        "/projects/{projectKey}/issues/search",
        "Search issues",
        "Issues",
    ),
    ("get", "/issues/{id}", "Get an issue", "Issues"),
    ("patch", "/issues/{id}", "Update an issue", "Issues"),
    ("delete", "/issues/{id}", "Delete an issue", "Issues"),
    ("post", "/issues/{id}/move", "Move an issue", "Issues"),
    ("get", "/issues/{id}/comments", "List comments", "Issues"),
    ("post", "/issues/{id}/comments", "Add a comment", "Issues"),
    ("get", "/issues/{id}/activity", "Issue activity", "Issues"),
    (
        "get",
        "/projects/{projectKey}/cycles",
        "List cycles",
        "Planning",
    ),
    (
        "post",
        "/projects/{projectKey}/cycles",
        "Create a cycle",
        "Planning",
    ),
    (
        "get",
        "/projects/{projectKey}/labels",
        "List labels",
        "Projects",
    ),
    (
        "post",
        "/projects/{projectKey}/labels",
        "Create a label",
        "Projects",
    ),
    (
        "get",
        "/projects/{projectKey}/views",
        "List views",
        "Projects",
    ),
    (
        "post",
        "/projects/{projectKey}/views",
        "Create a view",
        "Projects",
    ),
    (
        "get",
        "/projects/{projectKey}/dashboards",
        "List dashboards",
        "Projects",
    ),
    (
        "post",
        "/projects/{projectKey}/dashboards",
        "Create a dashboard",
        "Projects",
    ),
    (
        "get",
        "/projects/{projectKey}/documents",
        "List documents",
        "Documents",
    ),
    (
        "post",
        "/projects/{projectKey}/documents",
        "Create a document",
        "Documents",
    ),
    ("get", "/documents/{id}", "Get a document", "Documents"),
    ("patch", "/documents/{id}", "Update a document", "Documents"),
    (
        "get",
        "/documents/{id}/revisions",
        "Document revisions",
        "Documents",
    ),
    (
        "get",
        "/documents/{id}/comments",
        "Document comments",
        "Documents",
    ),
    (
        "get",
        "/projects/{projectKey}/note-boards",
        "List note boards",
        "Documents",
    ),
    (
        "post",
        "/projects/{projectKey}/note-boards",
        "Create a note board",
        "Documents",
    ),
    (
        "get",
        "/projects/{projectKey}/analytics/stats",
        "Project statistics",
        "Analytics",
    ),
    (
        "get",
        "/projects/{projectKey}/analytics/breakdown",
        "Issue breakdown",
        "Analytics",
    ),
    (
        "get",
        "/notifications",
        "List notifications",
        "Notifications",
    ),
    (
        "get",
        "/notifications/unread",
        "Unread notification count",
        "Notifications",
    ),
    (
        "post",
        "/notifications/read-all",
        "Mark all notifications read",
        "Notifications",
    ),
    (
        "get",
        "/projects/{projectKey}/agent-schedules",
        "List agent schedules",
        "Agents",
    ),
    (
        "post",
        "/projects/{projectKey}/agent-schedules",
        "Create an agent schedule",
        "Agents",
    ),
    (
        "post",
        "/projects/{projectKey}/ai-agents/{id}/chat",
        "Send an agent chat message",
        "Agents",
    ),
    (
        "get",
        "/projects/{projectKey}/ai-agents/{id}/chat/{messageId}/stream",
        "Stream an agent reply",
        "Agents",
    ),
    (
        "get",
        "/projects/{projectKey}/repositories",
        "List project repositories",
        "Git",
    ),
    (
        "post",
        "/projects/{projectKey}/repositories",
        "Connect a repository",
        "Git",
    ),
    ("get", "/sync/rev", "Revision counters", "System"),
    ("post", "/mcp", "MCP JSON-RPC endpoint", "MCP"),
    ("get", "/god/users", "List all users", "Owner"),
    ("get", "/god/users/{id}", "Get a user", "Owner"),
    ("patch", "/god/users/{id}", "Update a user", "Owner"),
    ("delete", "/god/users/{id}", "Delete a user", "Owner"),
    ("get", "/god/stats", "Instance statistics", "Owner"),
    ("get", "/god/roles", "List roles", "Owner"),
    ("get", "/admin/tenants", "List tenants", "Owner"),
    ("post", "/admin/tenants", "Create a tenant", "Owner"),
];

pub fn spec() -> ApiResponse {
    let mut paths = Map::new();
    for (method, path, summary, tag) in ROUTES {
        let entry = paths
            .entry(path.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(obj) = entry.as_object_mut() {
            obj.insert(
                method.to_string(),
                json!({
                    "summary": summary,
                    "tags": [tag],
                    "responses": { "200": { "description": "OK" } },
                }),
            );
        }
    }
    ApiResponse::ok(json!({
        "openapi": "3.1.0",
        "info": {
            "title": "It's a Plan API",
            "version": "0.1.0",
            "description": "HTTP API of the Cloudflare Workers Rust port. Session cookies, API keys (x-api-key or Authorization: Bearer) and MCP OAuth tokens are accepted.",
        },
        "components": {
            "securitySchemes": {
                "apiKey": { "type": "apiKey", "in": "header", "name": "x-api-key" },
                "bearer": { "type": "http", "scheme": "bearer" },
            }
        },
        "paths": paths,
    }))
    .header("cache-control", "public, max-age=300")
}

pub fn docs() -> ApiResponse {
    let html = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>It's a Plan API docs</title>
<style>body{font:15px/1.5 system-ui,sans-serif;max-width:900px;margin:2rem auto;padding:0 1rem;color:#1c2333}code{background:#eef1f7;padding:.15rem .35rem;border-radius:4px}pre{background:#eef1f7;padding:1rem;border-radius:8px;overflow:auto}h1{margin-bottom:.25rem}</style>
</head><body>
<h1>It's a Plan API</h1>
<p>The OpenAPI 3.1 document is at <a href="/openapi.json"><code>/openapi.json</code></a>.</p>
<h2>Authentication</h2>
<p>Use a session cookie from sign-in, an API key in <code>x-api-key</code> or <code>Authorization: Bearer</code>, or an MCP OAuth token. Create API keys under Account and security.</p>
<h2>MCP</h2>
<p>Point an MCP client at <code>/mcp</code> with OAuth 2.1 discovery at <code>/.well-known/oauth-protected-resource/mcp</code>.</p>
<h2>Project keys</h2>
<p><code>projectKey</code> is <code>KEY</code> when unique among your projects, or <code>&lt;team&gt;.&lt;KEY&gt;</code>.</p>
</body></html>"#;
    ApiResponse::text(200, "text/html; charset=utf-8", html)
}
