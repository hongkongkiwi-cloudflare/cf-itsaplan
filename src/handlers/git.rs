use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use worker::wasm_bindgen::JsValue;
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

use crate::access::ProjectAccess;
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::util::{all, changes, first, insert, new_token, parse_json, run, ApiResponse};
use crate::HttpReq;

type HmacSha256 = Hmac<Sha256>;

fn github_client(env: &Env) -> Option<(String, String)> {
    let id = crate::util::var(env, "GITHUB_CLIENT_ID")?;
    let secret = crate::util::var(env, "GITHUB_CLIENT_SECRET")?;
    if id.trim().is_empty() || secret.trim().is_empty() {
        return None;
    }
    Some((id, secret))
}

fn gitlab_base(env: &Env) -> String {
    crate::util::var(env, "GITLAB_BASE_URL")
        .unwrap_or_else(|| "https://gitlab.com".into())
        .trim_end_matches('/')
        .to_string()
}

fn gitlab_client(env: &Env) -> Option<(String, String)> {
    let id = crate::util::var(env, "GITLAB_CLIENT_ID")?;
    let secret = crate::util::var(env, "GITLAB_CLIENT_SECRET")?;
    if id.trim().is_empty() || secret.trim().is_empty() {
        return None;
    }
    Some((id, secret))
}

async fn require_team_manager(env: &Env, user: &AuthUser, team_id: i64) -> Result<(), ApiError> {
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
    Err(ApiError::forbidden("Team manager permission required"))
}

async fn require_team_reader(env: &Env, user: &AuthUser, team_id: i64) -> Result<(), ApiError> {
    let team = crate::access::team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    if crate::access::workspace_role(env, user, team.workspace_id)
        .await?
        .is_some()
    {
        return Ok(());
    }
    if crate::access::team_role(env, user, team_id)
        .await?
        .is_some()
    {
        return Ok(());
    }
    Err(ApiError::forbidden("Team access required"))
}

fn redact_config(raw: &str) -> Value {
    let mut value: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!({}));
    if let Some(map) = value.as_object_mut() {
        for key in map.keys().cloned().collect::<Vec<_>>() {
            let lower = key.to_lowercase();
            if lower.contains("token") || lower.contains("secret") || lower.contains("password") {
                map.insert(key, json!("[redacted]"));
            }
        }
    }
    value
}

async fn http_json(
    method: Method,
    url: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> Result<(u16, Value), String> {
    let mut headers = Headers::new();
    let _ = headers.set("user-agent", "itsaplan-worker/0.1");
    let _ = headers.set("accept", "application/json");
    if let Some(token) = bearer {
        let _ = headers.set("authorization", &format!("Bearer {token}"));
    }
    let mut init = RequestInit::new();
    match method {
        Method::Post => {
            let _ = headers.set("content-type", "application/json");
            let text = body.map(|b| b.to_string()).unwrap_or_else(|| "{}".into());
            init.with_method(Method::Post)
                .with_body(Some(JsValue::from_str(&text)));
        }
        _ => {
            init.with_method(Method::Get);
        }
    }
    init.with_headers(headers);
    let request = Request::new_with_init(url, &init).map_err(|e| e.to_string())?;
    let mut resp = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status_code();
    let text = resp.text().await.unwrap_or_default();
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        return Err(format!(
            "GitHub HTTP {status}: {}",
            text.chars().take(200).collect::<String>()
        ));
    }
    Ok((status, value))
}

async fn http_form(url: &str, form: &str) -> Result<Value, String> {
    let mut headers = Headers::new();
    let _ = headers.set("user-agent", "itsaplan-worker/0.1");
    let _ = headers.set("accept", "application/json");
    let _ = headers.set("content-type", "application/x-www-form-urlencoded");
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(JsValue::from_str(form)));
    let request = Request::new_with_init(url, &init).map_err(|e| e.to_string())?;
    let mut resp = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status_code();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!(
            "GitLab HTTP {status}: {}",
            text.chars().take(200).collect::<String>()
        ));
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

pub async fn oauth_start(
    env: &Env,
    req: &HttpReq,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let provider = req
        .query
        .get("provider")
        .map(|p| p.to_lowercase())
        .unwrap_or_else(|| "github".into());
    if provider != "github" && provider != "gitlab" {
        return Err(ApiError::bad_request("provider must be github or gitlab"));
    }
    let (client_id, _) = if provider == "gitlab" {
        gitlab_client(env).ok_or_else(|| {
            ApiError::bad_request(
                "GitLab sign-in is not configured (GITLAB_CLIENT_ID, GITLAB_CLIENT_SECRET)",
            )
        })?
    } else {
        github_client(env).ok_or_else(|| {
            ApiError::bad_request(
                "GitHub sign-in is not configured (GITHUB_CLIENT_ID, GITHUB_CLIENT_SECRET)",
            )
        })?
    };
    let state = new_token(24)?;
    let state_hash = crate::auth::sha256_hex(state.as_bytes());
    let redirect_to = req
        .query
        .get("redirect")
        .or_else(|| req.query.get("next"))
        .cloned()
        .unwrap_or_else(|| "/".into());
    let redirect_to = if redirect_to.starts_with('/') && !redirect_to.starts_with("//") {
        redirect_to
    } else {
        "/".into()
    };
    run(
        env,
        "INSERT INTO oauth_state (state_hash, provider, nonce, redirect_to, expires_at) VALUES (?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+10 minutes'))",
        &[
            state_hash.into(),
            format!("git:{provider}").into(),
            team_id.to_string().into(),
            redirect_to.into(),
        ],
    )
    .await?;
    let redirect_uri = format!("{}/git/oauth/callback", req.origin);
    let url = if provider == "gitlab" {
        format!(
            "{}/oauth/authorize?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}",
            gitlab_base(env),
            url_encode(&client_id),
            url_encode(&redirect_uri),
            url_encode("read_user api"),
            url_encode(&state)
        )
    } else {
        format!(
            "https://github.com/login/oauth/authorize?client_id={}&redirect_uri={}&scope=read%3Auser%20repo&state={}",
            url_encode(&client_id),
            url_encode(&redirect_uri),
            url_encode(&state)
        )
    };
    Ok(ApiResponse::bytes(302, "text/plain", Vec::new()).header("location", &url))
}

fn url_encode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Deserialize)]
struct StateRow {
    id: i64,
    nonce: String,
    redirect_to: String,
    provider: String,
}

pub async fn oauth_callback(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    if let Some(error) = req.query.get("error") {
        return Err(ApiError::bad_request(&format!(
            "Git provider sign-in failed: {error}"
        )));
    }
    let state = req
        .query
        .get("state")
        .cloned()
        .ok_or_else(|| ApiError::bad_request("state is required"))?;
    let code = req
        .query
        .get("code")
        .cloned()
        .ok_or_else(|| ApiError::bad_request("code is required"))?;
    let hash = crate::auth::sha256_hex(state.as_bytes());
    let saved: Option<StateRow> = first(
        env,
        "SELECT id, nonce, redirect_to, provider FROM oauth_state WHERE state_hash = ? AND provider IN ('git:github', 'git:gitlab') AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        &[hash.into()],
    )
    .await?;
    let Some(saved) = saved else {
        return Err(ApiError::bad_request(
            "The sign-in state is invalid or expired",
        ));
    };
    let _ = run(
        env,
        "DELETE FROM oauth_state WHERE id = ?",
        &[saved.id.into()],
    )
    .await;
    let team_id: i64 = saved
        .nonce
        .parse()
        .map_err(|_| ApiError::bad_request("Invalid team state"))?;
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let team_exists: Option<CountRow> = first(
        env,
        "SELECT COUNT(*) AS n FROM team WHERE id = ?",
        &[team_id.into()],
    )
    .await?;
    if team_exists.map(|r| r.n).unwrap_or(0) == 0 {
        return Err(ApiError::not_found("Team"));
    }
    let redirect_uri = format!("{}/git/oauth/callback", req.origin);
    let is_gitlab = saved.provider == "git:gitlab";
    let (access_token, scope, login, avatar, provider_name, base_url) = if is_gitlab {
        let (client_id, client_secret) = gitlab_client(env)
            .ok_or_else(|| ApiError::bad_request("GitLab sign-in is not configured"))?;
        let base = gitlab_base(env);
        let form = format!(
            "client_id={}&client_secret={}&code={}&grant_type=authorization_code&redirect_uri={}",
            url_encode(&client_id),
            url_encode(&client_secret),
            url_encode(&code),
            url_encode(&redirect_uri)
        );
        let token_body = http_form(&format!("{base}/oauth/token"), &form)
            .await
            .map_err(|e| ApiError::bad_request(&e))?;
        let access_token = token_body
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::internal("GitLab did not return an access token"))?
            .to_string();
        let (_, profile) = http_json(
            Method::Get,
            &format!("{base}/api/v4/user"),
            Some(&access_token),
            None,
        )
        .await
        .map_err(|e| ApiError::bad_request(&e))?;
        let login = profile
            .get("username")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::internal("GitLab profile has no username"))?
            .to_string();
        let avatar = profile.get("avatar_url").cloned().unwrap_or(Value::Null);
        (
            access_token,
            "api".to_string(),
            login,
            avatar,
            "gitlab",
            base,
        )
    } else {
        let (client_id, client_secret) = github_client(env)
            .ok_or_else(|| ApiError::bad_request("GitHub sign-in is not configured"))?;
        let (_, token_body) = http_json(
            Method::Post,
            "https://github.com/login/oauth/access_token",
            None,
            Some(json!({
                "client_id": client_id,
                "client_secret": client_secret,
                "code": code,
                "redirect_uri": redirect_uri,
            })),
        )
        .await
        .map_err(|e| ApiError::bad_request(&e))?;
        let access_token = token_body
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::internal("GitHub did not return an access token"))?
            .to_string();
        let scope = token_body
            .get("scope")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let (_, profile) = http_json(
            Method::Get,
            "https://api.github.com/user",
            Some(&access_token),
            None,
        )
        .await
        .map_err(|e| ApiError::bad_request(&e))?;
        let login = profile
            .get("login")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::internal("GitHub profile has no login"))?
            .to_string();
        let avatar = profile.get("avatar_url").cloned().unwrap_or(Value::Null);
        (
            access_token,
            scope,
            login,
            avatar,
            "github",
            "https://api.github.com".to_string(),
        )
    };
    let label = if is_gitlab { "GitLab" } else { "GitHub" };
    let name = format!("{login} ({label})");
    let config = json!({
        "accessToken": access_token,
        "login": login,
        "scope": scope,
        "avatarUrl": avatar,
        "baseUrl": base_url,
    })
    .to_string();
    #[derive(Deserialize)]
    struct Existing {
        id: i64,
    }
    let existing: Option<Existing> = first(
        env,
        "SELECT id FROM git_connection WHERE team_id = ? AND provider = ? AND name = ?",
        &[team_id.into(), provider_name.into(), name.clone().into()],
    )
    .await?;
    match existing {
        Some(row) => {
            run(
                env,
                "UPDATE git_connection SET config = ? WHERE id = ?",
                &[config.into(), row.id.into()],
            )
            .await?;
        }
        None => {
            run(
                env,
                "INSERT INTO git_connection (team_id, provider, name, config) VALUES (?, ?, ?, ?)",
                &[
                    team_id.into(),
                    provider_name.into(),
                    name.into(),
                    config.into(),
                ],
            )
            .await?;
        }
    }
    Ok(ApiResponse::bytes(302, "text/plain", Vec::new()).header("location", &saved.redirect_to))
}

pub async fn list_connections(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_reader(env, user, team_id).await?;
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
        "SELECT id, provider, name, config, created_at FROM git_connection WHERE team_id = ? ORDER BY id",
        &[team_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "provider": r.provider,
                    "name": r.name,
                    "config": redact_config(&r.config),
                    "createdAt": r.created_at,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

pub async fn delete_connection(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    connection_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let result = run(
        env,
        "DELETE FROM git_connection WHERE id = ? AND team_id = ?",
        &[connection_id.into(), team_id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Git connection"));
    }
    Ok(ApiResponse::no_content())
}

// ---------- Pull request sync ----------

fn extract_issue_number(text: &str, key: &str) -> Option<i64> {
    let upper = text.to_uppercase();
    let prefix = format!("{}-", key.to_uppercase());
    let mut search_from = 0;
    while let Some(idx) = upper[search_from..].find(&prefix) {
        let start = search_from + idx;
        let boundary_ok = start == 0
            || !upper.as_bytes()[start - 1].is_ascii_alphanumeric()
                && upper.as_bytes()[start - 1] != b'_';
        let digits_start = start + prefix.len();
        let mut end = digits_start;
        while end < upper.len() && upper.as_bytes()[end].is_ascii_digit() {
            end += 1;
        }
        if boundary_ok && end > digits_start {
            if let Ok(number) = upper[digits_start..end].parse::<i64>() {
                return Some(number);
            }
        }
        search_from = start + prefix.len();
    }
    None
}

async fn record_pr(
    env: &Env,
    project_id: i64,
    key: &str,
    pr: &Value,
    source: &str,
) -> Result<bool, ApiError> {
    let title = pr.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let body = pr.get("body").and_then(|v| v.as_str()).unwrap_or("");
    let branch = pr
        .get("head")
        .and_then(|h| h.get("ref"))
        .and_then(|v| v.as_str())
        .or_else(|| pr.get("source_branch").and_then(|v| v.as_str()))
        .unwrap_or("");
    let text = format!("{title}\n{body}\n{branch}");
    let Some(number) = extract_issue_number(&text, key) else {
        return Ok(false);
    };
    #[derive(Deserialize)]
    struct IssueRow {
        id: i64,
    }
    let issue: Option<IssueRow> = first(
        env,
        "SELECT id FROM issue WHERE project_id = ? AND sequence_number = ?",
        &[project_id.into(), number.into()],
    )
    .await?;
    let Some(issue) = issue else { return Ok(false) };
    let url = pr
        .get("html_url")
        .or_else(|| pr.get("web_url"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if url.is_empty() {
        return Ok(false);
    }
    #[derive(Deserialize)]
    struct Existing {
        id: i64,
    }
    let existing: Option<Existing> = first(
        env,
        "SELECT id FROM issue_activity WHERE issue_id = ? AND action = 'github_pr' AND subject = ?",
        &[issue.id.into(), url.clone().into()],
    )
    .await?;
    if existing.is_some() {
        return Ok(false);
    }
    let merged = pr.get("merged_at").map(|v| !v.is_null()).unwrap_or(false)
        || pr.get("state").and_then(|v| v.as_str()) == Some("merged");
    let author = pr
        .get("user")
        .and_then(|u| u.get("login"))
        .or_else(|| pr.get("author").and_then(|u| u.get("username")))
        .cloned()
        .unwrap_or(Value::Null);
    let payload = json!({
        "number": pr.get("number").or_else(|| pr.get("iid")).cloned().unwrap_or(Value::Null),
        "title": title,
        "state": pr.get("state").cloned().unwrap_or(Value::Null),
        "merged": merged,
        "url": url,
        "branch": branch,
        "author": author,
        "updatedAt": pr.get("updated_at").cloned().unwrap_or(Value::Null),
        "source": source,
    });
    insert(
        env,
        "INSERT INTO issue_activity (issue_id, actor_user_id, action, subject, payload) VALUES (?, NULL, 'github_pr', ?, ?)",
        &[issue.id.into(), url.into(), payload.to_string().into()],
    )
    .await?;
    Ok(true)
}

async fn git_tokens_for_team(env: &Env, team_id: i64) -> Vec<(String, String, String)> {
    #[derive(Deserialize)]
    struct Row {
        provider: String,
        config: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT provider, config FROM git_connection WHERE team_id = ? ORDER BY id DESC",
        &[team_id.into()],
    )
    .await
    .unwrap_or_default();
    let mut out = Vec::new();
    for row in rows {
        let config: Value = serde_json::from_str(&row.config).unwrap_or(Value::Null);
        let Some(token) = config
            .get("accessToken")
            .and_then(|v| v.as_str())
            .filter(|t| !t.trim().is_empty())
        else {
            continue;
        };
        let base = config
            .get("baseUrl")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                if row.provider == "gitlab" {
                    gitlab_base(env)
                } else {
                    "https://api.github.com".into()
                }
            });
        out.push((row.provider, token.to_string(), base));
    }
    out
}

pub async fn sync_repository(
    env: &Env,
    access: &ProjectAccess,
    repo_id: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("repositories", "edit")?;
    #[derive(Deserialize)]
    struct RepoRow {
        repository: String,
    }
    let repo: Option<RepoRow> = first(
        env,
        "SELECT repository FROM project_repository WHERE id = ? AND project_id = ?",
        &[repo_id.into(), access.project.id.into()],
    )
    .await?;
    let Some(repo) = repo else {
        return Err(ApiError::not_found("Repository"));
    };
    let (owner, name) = repo
        .repository
        .split_once('/')
        .ok_or_else(|| ApiError::bad_request("Repository must be in owner/name form"))?;
    let connections = git_tokens_for_team(env, access.project.team_id).await;
    if connections.is_empty() {
        return Err(ApiError::bad_request(
            "Connect GitHub or GitLab for this team first",
        ));
    }
    let mut last_error = String::new();
    for (provider, token, base) in connections {
        let url = if provider == "gitlab" {
            format!(
                "{}/api/v4/projects/{}/merge_requests?state=all&per_page=50&order_by=updated_at",
                base,
                url_encode(&repo.repository)
            )
        } else {
            format!(
                "{}/repos/{}/{}/pulls?state=all&per_page=50&sort=updated&direction=desc",
                base,
                url_encode(owner),
                url_encode(name)
            )
        };
        match http_json(Method::Get, &url, Some(&token), None).await {
            Ok((_, pulls)) => {
                let items = pulls.as_array().cloned().unwrap_or_default();
                let mut linked = 0;
                let mut matched = 0;
                for pr in &items {
                    if record_pr(env, access.project.id, &access.project.key, pr, "sync").await? {
                        linked += 1;
                    }
                    matched += 1;
                }
                return Ok(ApiResponse::ok(json!({
                    "repository": repo.repository,
                    "provider": provider,
                    "pulls": matched,
                    "linked": linked,
                })));
            }
            Err(e) => last_error = e,
        }
    }
    Err(ApiError::bad_request(&last_error))
}

fn verify_github_signature(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(header) = header else { return false };
    let Some(expected) = header.strip_prefix("sha256=") else {
        return false;
    };
    let mut mac = match HmacSha256::new_from_slice(secret.as_bytes()) {
        Ok(m) => m,
        Err(_) => return false,
    };
    mac.update(body);
    let actual = hex::encode(mac.finalize().into_bytes());
    actual.len() == expected.len()
        && actual
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

pub async fn github_webhook(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    if let Some(secret) = crate::util::var(env, "GITHUB_WEBHOOK_SECRET") {
        if !secret.trim().is_empty()
            && !verify_github_signature(secret.trim(), &req.body, req.header("x-hub-signature-256"))
        {
            return Err(ApiError::unauthorized());
        }
    }
    let event = req.header("x-github-event").unwrap_or("").to_string();
    let body: Value = parse_json(&req.body).unwrap_or(Value::Null);
    if event != "pull_request" {
        return Ok(ApiResponse::ok(json!({ "ignored": true })));
    }
    let Some(pr) = body.get("pull_request") else {
        return Err(ApiError::bad_request("pull_request is missing"));
    };
    let full_name = body
        .get("repository")
        .and_then(|r| r.get("full_name"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("repository.full_name is missing"))?;
    #[derive(Deserialize)]
    struct RepoRow {
        project_id: i64,
        key: String,
    }
    let repos: Vec<RepoRow> = all(
        env,
        "SELECT pr.project_id, p.key FROM project_repository pr JOIN project p ON p.id = pr.project_id WHERE lower(pr.repository) = lower(?)",
        &[full_name.into()],
    )
    .await?;
    let mut linked = 0;
    for repo in repos {
        if record_pr(env, repo.project_id, &repo.key, pr, "webhook").await? {
            linked += 1;
        }
    }
    Ok(ApiResponse::ok(json!({ "linked": linked })))
}

pub async fn gitlab_webhook(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    if let Some(secret) = crate::util::var(env, "GITLAB_WEBHOOK_SECRET") {
        let expected = secret.trim();
        if !expected.is_empty() && req.header("x-gitlab-token").unwrap_or("") != expected {
            return Err(ApiError::unauthorized());
        }
    }
    let event = req.header("x-gitlab-event").unwrap_or("").to_string();
    let body: Value = parse_json(&req.body).unwrap_or(Value::Null);
    if !event.to_lowercase().contains("merge request") {
        return Ok(ApiResponse::ok(json!({ "ignored": true })));
    }
    let Some(mr) = body.get("object_attributes") else {
        return Err(ApiError::bad_request("object_attributes is missing"));
    };
    let Some(full_name) = body
        .get("project")
        .and_then(|p| p.get("path_with_namespace"))
        .and_then(|v| v.as_str())
    else {
        return Err(ApiError::bad_request(
            "project.path_with_namespace is missing",
        ));
    };
    #[derive(Deserialize)]
    struct RepoRow {
        project_id: i64,
        key: String,
    }
    let repos: Vec<RepoRow> = all(
        env,
        "SELECT pr.project_id, p.key FROM project_repository pr JOIN project p ON p.id = pr.project_id WHERE lower(pr.repository) = lower(?)",
        &[full_name.into()],
    )
    .await?;
    let mut linked = 0;
    for repo in repos {
        if record_pr(env, repo.project_id, &repo.key, mr, "webhook").await? {
            linked += 1;
        }
    }
    Ok(ApiResponse::ok(json!({ "linked": linked })))
}
