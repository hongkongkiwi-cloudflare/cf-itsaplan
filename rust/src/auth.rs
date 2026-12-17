use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use worker::Env;

use crate::error::ApiError;
use crate::util::{
    all, changes, first, insert, new_id, new_token, normalize_email, parse_json, random_bytes,
    require_text, run, slugify, ApiResponse,
};
use crate::HttpReq;

#[derive(Debug, Clone, Deserialize)]
struct AuthRow {
    id: String,
    name: String,
    email: String,
    username: Option<String>,
    role: String,
    #[serde(default)]
    email_verified: Option<i64>,
    #[serde(default)]
    deactivated: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub id: String,
    pub name: String,
    pub email: String,
    pub username: Option<String>,
    pub role: String,
    pub email_verified: bool,
}

impl From<AuthRow> for AuthUser {
    fn from(row: AuthRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            email: row.email,
            username: row.username,
            role: row.role,
            email_verified: row.email_verified.unwrap_or(0) != 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDto {
    pub id: String,
    pub name: String,
    pub email: String,
    pub email_verified: bool,
    pub image: Option<String>,
    pub username: Option<String>,
    pub role: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
struct UserDtoRow {
    id: String,
    name: String,
    email: String,
    email_verified: i64,
    image: Option<String>,
    username: Option<String>,
    role: String,
    created_at: String,
    updated_at: String,
}

pub async fn load_user_dto(env: &Env, user_id: &str) -> Result<Option<UserDto>, ApiError> {
    let row: Option<UserDtoRow> = first(
        env,
        "SELECT id, name, email, email_verified, image, username, role, created_at, updated_at FROM \"user\" WHERE id = ?",
        &[user_id.into()],
    )
    .await?;
    Ok(row.map(|r| UserDto {
        id: r.id,
        name: r.name,
        email: r.email,
        email_verified: r.email_verified != 0,
        image: r.image,
        username: r.username,
        role: r.role,
        created_at: r.created_at,
        updated_at: r.updated_at,
    }))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn hash_password(password: &str) -> Result<String, ApiError> {
    let salt = random_bytes(16)?;
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, 100_000, &mut out);
    Ok(format!(
        "pbkdf2_sha256$100000${}${}",
        hex::encode(salt),
        hex::encode(out)
    ))
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2_sha256" {
        return false;
    }
    let iterations: u32 = match parts[1].parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let salt = match hex::decode(parts[2]) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let expected = match hex::decode(parts[3]) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let mut out = vec![0u8; expected.len()];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, iterations, &mut out);
    constant_time_eq(&out, &expected)
}

fn session_token_from_cookie(header: &str) -> Option<String> {
    for part in header.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("session_token=") {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn session_cookie(token: &str, secure: bool) -> String {
    format!(
        "session_token={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000{}",
        if secure { "; Secure" } else { "" }
    )
}

fn clear_cookie() -> String {
    "session_token=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0".to_string()
}

pub async fn create_session(env: &Env, user_id: &str) -> Result<String, ApiError> {
    let token = new_token(24)?;
    let hash = sha256_hex(token.as_bytes());
    let session_id = new_id("s")?;
    run(
        env,
        "INSERT INTO session (id, token_hash, user_id, expires_at) VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+30 days'))",
        &[session_id.into(), hash.into(), user_id.into()],
    )
    .await?;
    Ok(token)
}

const AUTH_SELECT: &str = "SELECT u.id AS id, u.name AS name, u.email AS email, u.username AS username, u.role AS role, u.email_verified AS email_verified, u.deactivated AS deactivated";

pub async fn authenticate(env: &Env, req: &HttpReq) -> Result<Option<AuthUser>, ApiError> {
    let api_key = req
        .header("x-api-key")
        .map(|s| s.trim().to_string())
        .or_else(|| {
            req.header("authorization").and_then(|h| {
                let h = h.trim();
                h.strip_prefix("Bearer ")
                    .or_else(|| h.strip_prefix("bearer "))
                    .map(|t| t.trim().to_string())
            })
        })
        .filter(|key| key.starts_with("sk_"));

    if let Some(key) = api_key {
        let hash = sha256_hex(key.as_bytes());
        let sql = format!(
            "{AUTH_SELECT} FROM api_key k JOIN \"user\" u ON u.id = k.user_id WHERE k.key_hash = ? AND (k.expires_at IS NULL OR k.expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))"
        );
        let row: Option<AuthRow> = first(env, &sql, &[hash.clone().into()]).await?;
        if let Some(row) = row {
            if row.deactivated.unwrap_or(0) != 0 {
                return Ok(None);
            }
            let _ = run(
                env,
                "UPDATE api_key SET last_used_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE key_hash = ?",
                &[hash.into()],
            )
            .await;
            return Ok(Some(AuthUser::from(row)));
        }
        return Ok(None);
    }

    let oauth_token = req
        .header("authorization")
        .and_then(|h| {
            let h = h.trim();
            h.strip_prefix("Bearer ")
                .or_else(|| h.strip_prefix("bearer "))
                .map(|t| t.trim().to_string())
        })
        .filter(|t| t.starts_with("oa_"));
    if let Some(token) = oauth_token {
        let hash = sha256_hex(token.as_bytes());
        let sql = format!(
            "{AUTH_SELECT} FROM oauth_token t JOIN \"user\" u ON u.id = t.user_id WHERE t.token_hash = ? AND t.expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"
        );
        let row: Option<AuthRow> = first(env, &sql, &[hash.into()]).await?;
        return Ok(row
            .filter(|r| r.deactivated.unwrap_or(0) == 0)
            .map(AuthUser::from));
    }

    let Some(cookie) = req.header("cookie") else {
        return Ok(None);
    };
    let Some(token) = session_token_from_cookie(cookie) else {
        return Ok(None);
    };
    let hash = sha256_hex(token.as_bytes());
    let sql = format!(
        "{AUTH_SELECT} FROM session s JOIN \"user\" u ON u.id = s.user_id WHERE s.token_hash = ? AND s.expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"
    );
    let row: Option<AuthRow> = first(env, &sql, &[hash.into()]).await?;
    Ok(row
        .filter(|r| r.deactivated.unwrap_or(0) == 0)
        .map(AuthUser::from))
}

pub async fn require_auth(env: &Env, req: &HttpReq) -> Result<AuthUser, ApiError> {
    authenticate(env, req)
        .await?
        .ok_or_else(ApiError::unauthorized)
}

#[derive(Debug, Deserialize)]
struct IdRow {
    id: i64,
}

async fn unique_workspace_slug(env: &Env, base: &str) -> Result<String, ApiError> {
    let base = slugify(base);
    let mut candidate = base.clone();
    let mut n = 2;
    loop {
        let exists: Option<IdRow> = first(
            env,
            "SELECT id FROM workspace WHERE slug = ?",
            &[candidate.clone().into()],
        )
        .await?;
        if exists.is_none() {
            return Ok(candidate);
        }
        candidate = format!("{base}-{n}");
        n += 1;
        if n > 10_000 {
            return Ok(format!("{base}-{}", new_token(3)?));
        }
    }
}

#[derive(Debug, Deserialize)]
struct SignUpBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
}

#[derive(Debug, Deserialize)]
struct SignInBody {
    #[serde(default)]
    email: String,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: String,
}

#[derive(Debug, Deserialize)]
struct PasswordRow {
    id: String,
    password_hash: String,
    deactivated: i64,
}

pub async fn sign_up(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let body: SignUpBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 120)?;
    let email = normalize_email(&body.email)?;
    if body.password.len() < 8 || body.password.len() > 200 {
        return Err(ApiError::bad_request(
            "\"password\" must be between 8 and 200 characters",
        ));
    }

    let existing: Option<IdRow> = first(
        env,
        "SELECT id FROM \"user\" WHERE email = ?",
        &[email.clone().into()],
    )
    .await?;
    if existing.is_some() {
        return Err(ApiError::conflict(
            "An account with this email already exists",
        ));
    }

    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let count: i64 = first::<CountRow>(env, "SELECT COUNT(*) AS n FROM \"user\"", &[])
        .await?
        .map(|r| r.n)
        .unwrap_or(0);

    let role = if count == 0 { "god" } else { "user" };
    let id = new_id("u")?;
    let password_hash = hash_password(&body.password)?;
    let local = email.split('@').next().unwrap_or("user").to_string();
    let username = format!("{local}-{}", &hex::encode(random_bytes(2)?)[..4]);

    run(
        env,
        "INSERT INTO \"user\" (id, name, email, username, role, password_hash) VALUES (?, ?, ?, ?, ?, ?)",
        &[
            id.clone().into(),
            name.clone().into(),
            email.clone().into(),
            username.into(),
            role.into(),
            password_hash.into(),
        ],
    )
    .await?;

    // Every new account gets a personal workspace and one team.
    let ws_slug = unique_workspace_slug(env, &format!("{name}-workspace")).await?;
    let ws_id = insert(
        env,
        "INSERT INTO workspace (name, slug) VALUES (?, ?)",
        &[format!("{name}'s workspace").into(), ws_slug.into()],
    )
    .await?;
    run(
        env,
        "INSERT INTO workspace_manager (workspace_id, user_id, role) VALUES (?, ?, 'owner')",
        &[ws_id.into(), id.clone().into()],
    )
    .await?;
    let team_id = insert(
        env,
        "INSERT INTO team (workspace_id, name) VALUES (?, ?)",
        &[ws_id.into(), "General".into()],
    )
    .await?;
    run(
        env,
        "INSERT INTO team_member (team_id, user_id, role) VALUES (?, ?, 'owner')",
        &[team_id.into(), id.clone().into()],
    )
    .await?;

    let token = create_session(env, &id).await?;
    let user = load_user_dto(env, &id)
        .await?
        .ok_or_else(|| ApiError::internal("created user missing"))?;
    let cookie = session_cookie(&token, req.secure);
    Ok(ApiResponse::ok(json!({ "user": user })).header("set-cookie", &cookie))
}

pub async fn sign_in(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let body: SignInBody = parse_json(&req.body)?;
    let identifier = if !body.email.trim().is_empty() {
        normalize_email(&body.email)?
    } else {
        body.username.unwrap_or_default().trim().to_lowercase()
    };
    if identifier.is_empty() {
        return Err(ApiError::bad_request("Email or username is required"));
    }

    let row: Option<PasswordRow> = first(
        env,
        "SELECT id, password_hash, deactivated FROM \"user\" WHERE email = ? OR lower(username) = ?",
        &[identifier.clone().into(), identifier.into()],
    )
    .await?;
    let row = match row {
        Some(r) => r,
        None => return Err(ApiError::new(401, "Invalid email or password")),
    };
    if row.deactivated != 0 {
        return Err(ApiError::forbidden("This account is deactivated"));
    }
    if !verify_password(&body.password, &row.password_hash) {
        return Err(ApiError::new(401, "Invalid email or password"));
    }

    let token = create_session(env, &row.id).await?;
    let user = load_user_dto(env, &row.id)
        .await?
        .ok_or_else(|| ApiError::internal("signed-in user missing"))?;
    let cookie = session_cookie(&token, req.secure);
    Ok(ApiResponse::ok(json!({ "user": user })).header("set-cookie", &cookie))
}

pub async fn sign_out(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    if let Some(cookie) = req.header("cookie") {
        if let Some(token) = session_token_from_cookie(cookie) {
            let hash = sha256_hex(token.as_bytes());
            let _ = run(
                env,
                "DELETE FROM session WHERE token_hash = ?",
                &[hash.into()],
            )
            .await;
        }
    }
    Ok(ApiResponse::no_content().header("set-cookie", &clear_cookie()))
}

pub async fn get_session(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let Some(user) = authenticate(env, req).await? else {
        return Ok(ApiResponse::json(200, &serde_json::Value::Null));
    };
    let dto = load_user_dto(env, &user.id)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    Ok(ApiResponse::ok(json!({
        "user": dto,
        "session": { "userId": dto.id }
    })))
}

pub async fn me(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let user = require_auth(env, req).await?;
    let dto = load_user_dto(env, &user.id)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    Ok(ApiResponse::ok(dto))
}

#[derive(Debug, Deserialize)]
struct ApiKeyRow {
    id: String,
    name: String,
    key_prefix: String,
    created_at: String,
    last_used_at: Option<String>,
    expires_at: Option<String>,
}

pub async fn list_api_keys(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    let rows: Vec<ApiKeyRow> = all(
        env,
        "SELECT id, name, key_prefix, created_at, last_used_at, expires_at FROM api_key WHERE user_id = ? ORDER BY created_at DESC",
        &[user.id.clone().into()],
    )
    .await?;
    let items: Vec<_> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "keyPrefix": r.key_prefix,
                "createdAt": r.created_at,
                "lastUsedAt": r.last_used_at,
                "expiresAt": r.expires_at,
            })
        })
        .collect();
    Ok(ApiResponse::ok(items))
}

#[derive(Debug, Deserialize)]
struct CreateApiKeyBody {
    #[serde(default)]
    name: String,
}

pub async fn create_api_key(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body: CreateApiKeyBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 80)?;
    let key = format!("sk_{}", new_token(24)?);
    let prefix: String = key.chars().take(11).collect();
    let hash = sha256_hex(key.as_bytes());
    let id = new_id("key")?;
    run(
        env,
        "INSERT INTO api_key (id, user_id, name, key_prefix, key_hash) VALUES (?, ?, ?, ?, ?)",
        &[
            id.clone().into(),
            user.id.clone().into(),
            name.clone().into(),
            format!("{prefix}…").into(),
            hash.into(),
        ],
    )
    .await?;
    let row: Option<ApiKeyRow> = first(
        env,
        "SELECT id, name, key_prefix, created_at, last_used_at, expires_at FROM api_key WHERE id = ?",
        &[id.clone().into()],
    )
    .await?;
    let created_at = row.map(|r| r.created_at).unwrap_or_default();
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "key": key,
        "keyPrefix": format!("{prefix}…"),
        "createdAt": created_at,
    })))
}

pub async fn delete_api_key(
    env: &Env,
    user: &AuthUser,
    key_id: &str,
) -> Result<ApiResponse, ApiError> {
    let result = run(
        env,
        "DELETE FROM api_key WHERE id = ? AND user_id = ?",
        &[key_id.into(), user.id.clone().into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("API key"));
    }
    Ok(ApiResponse::no_content())
}
