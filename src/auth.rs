use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use worker::wasm_bindgen::JsValue;
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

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
    let password_hash = hash_password(&body.password)?;
    let local = email.split('@').next().unwrap_or("user").to_string();
    let username = format!("{local}-{}", &hex::encode(random_bytes(2)?)[..4]);

    let id = provision_account(
        env,
        &name,
        &email,
        &username,
        &role,
        &password_hash,
        false,
        None,
    )
    .await?;

    if crate::handlers::push::email_configured(env).await {
        if let Ok((_, verify_token)) = create_verification_token(env, &id, &req.origin).await {
            let link = format!(
                "{}/verify-email?token={}",
                base_url(env, &req.origin),
                verify_token
            );
            let text = format!(
                "Hello {name},\n\nVerify your email address: {link}\n\nThe link expires in 24 hours."
            );
            let vars = vec![
                ("name".to_string(), name.clone()),
                ("link".to_string(), link.clone()),
            ];
            let _ = crate::handlers::email_templates::send_template(
                env,
                &email,
                "verify_email",
                &vars,
                "Verify your email",
                &text,
            )
            .await;
        }
    }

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
    if row.password_hash.is_empty() || !verify_password(&body.password, &row.password_hash) {
        return Err(ApiError::new(401, "Invalid email or password"));
    }
    if require_email_verification(env) {
        #[derive(Deserialize)]
        struct VerifyRow {
            email_verified: i64,
        }
        let verified: Option<VerifyRow> = first(
            env,
            "SELECT email_verified FROM \"user\" WHERE id = ?",
            &[row.id.clone().into()],
        )
        .await?;
        if verified.map(|v| v.email_verified == 0).unwrap_or(false) {
            return Err(
                ApiError::new(403, "Verify your email address before signing in")
                    .code("EMAIL_NOT_VERIFIED"),
            );
        }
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

// ---------- Account provisioning ----------

fn require_email_verification(env: &Env) -> bool {
    crate::util::var(env, "REQUIRE_EMAIL_VERIFICATION")
        .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn base_url(env: &Env, origin: &str) -> String {
    crate::util::var(env, "APP_URL")
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| origin.to_string())
        .trim_end_matches('/')
        .to_string()
}

pub async fn provision_account(
    env: &Env,
    name: &str,
    email: &str,
    username: &str,
    role: &str,
    password_hash: &str,
    email_verified: bool,
    image: Option<&str>,
) -> Result<String, ApiError> {
    let id = new_id("u")?;
    run(
        env,
        "INSERT INTO \"user\" (id, name, email, username, role, password_hash, email_verified, image) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            id.clone().into(),
            name.into(),
            email.into(),
            username.into(),
            role.into(),
            password_hash.into(),
            email_verified.into(),
            image.map(String::from).into(),
        ],
    )
    .await?;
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
    Ok(id)
}

// ---------- Email verification and password reset ----------

async fn issue_token(
    env: &Env,
    user_id: &str,
    purpose: &str,
    hours: i64,
) -> Result<String, ApiError> {
    let token = new_token(24)?;
    let hash = sha256_hex(token.as_bytes());
    run(
        env,
        "INSERT INTO email_token (token_hash, user_id, purpose, expires_at) VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?))",
        &[
            hash.into(),
            user_id.into(),
            purpose.into(),
            format!("+{hours} hours").into(),
        ],
    )
    .await?;
    Ok(token)
}

async fn create_verification_token(
    env: &Env,
    user_id: &str,
    origin: &str,
) -> Result<(String, String), ApiError> {
    let token = issue_token(env, user_id, "verify", 24).await?;
    Ok((base_url(env, origin), token))
}

pub async fn send_verification_email(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let user = require_auth(env, req).await?;
    if user.email_verified {
        return Ok(ApiResponse::ok(
            json!({ "sent": false, "alreadyVerified": true }),
        ));
    }
    let token = issue_token(env, &user.id, "verify", 24).await?;
    let link = format!("{}/verify-email?token={token}", base_url(env, &req.origin));
    let text = format!(
        "Hello {},\n\nVerify your email address: {link}\n\nThe link expires in 24 hours.",
        user.name
    );
    let vars = vec![
        ("name".to_string(), user.name.clone()),
        ("link".to_string(), link.clone()),
    ];
    let sent = crate::handlers::email_templates::send_template(
        env,
        &user.email,
        "verify_email",
        &vars,
        "Verify your email",
        &text,
    )
    .await;
    let dev = crate::util::var(env, "AUTH_DEV_TOKENS")
        .map(|v| v == "true")
        .unwrap_or(false);
    if dev && !sent {
        Ok(ApiResponse::ok(json!({ "sent": false, "token": token })))
    } else {
        Ok(ApiResponse::ok(json!({ "sent": sent })))
    }
}

async fn consume_token(
    env: &Env,
    raw_token: &str,
    purpose: &str,
) -> Result<Option<String>, ApiError> {
    let hash = sha256_hex(raw_token.as_bytes());
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        user_id: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT id, user_id FROM email_token WHERE token_hash = ? AND purpose = ? AND used_at IS NULL AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        &[hash.into(), purpose.into()],
    )
    .await?;
    let Some(row) = row else { return Ok(None) };
    run(
        env,
        "UPDATE email_token SET used_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[row.id.into()],
    )
    .await?;
    Ok(Some(row.user_id))
}

pub async fn verify_email(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let token = if let Ok(body) = parse_json::<serde_json::Value>(&req.body) {
        body.get("token").and_then(|v| v.as_str()).map(String::from)
    } else {
        None
    }
    .or_else(|| req.query.get("token").cloned())
    .filter(|t| !t.trim().is_empty())
    .ok_or_else(|| ApiError::bad_request("token is required"))?;
    let Some(user_id) = consume_token(env, &token, "verify").await? else {
        return Err(ApiError::bad_request(
            "The verification link is invalid or expired",
        ));
    };
    run(
        env,
        "UPDATE \"user\" SET email_verified = 1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[user_id.clone().into()],
    )
    .await?;
    let user = load_user_dto(env, &user_id)
        .await?
        .ok_or_else(|| ApiError::not_found("User"))?;
    Ok(ApiResponse::ok(json!({ "user": user })))
}

pub async fn forgot_password(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        email: String,
    }
    let body: Body = parse_json(&req.body)?;
    let email = normalize_email(&body.email)?;
    #[derive(Deserialize)]
    struct UserRow {
        id: String,
        name: String,
    }
    let user: Option<UserRow> = first(
        env,
        "SELECT id, name FROM \"user\" WHERE lower(email) = lower(?)",
        &[email.clone().into()],
    )
    .await?;
    let dev = crate::util::var(env, "AUTH_DEV_TOKENS")
        .map(|v| v == "true")
        .unwrap_or(false);
    let mut token_out: Option<String> = None;
    if let Some(user) = user {
        let token = issue_token(env, &user.id, "reset", 1).await?;
        let link = format!(
            "{}/reset-password?token={token}",
            base_url(env, &req.origin)
        );
        let text = format!(
            "Hello {},\n\nReset your password: {link}\n\nThe link expires in 1 hour.",
            user.name
        );
        let vars = vec![
            ("name".to_string(), user.name.clone()),
            ("link".to_string(), link.clone()),
        ];
        let sent = crate::handlers::email_templates::send_template(
            env,
            &email,
            "password_reset",
            &vars,
            "Reset your password",
            &text,
        )
        .await;
        if dev && !sent {
            token_out = Some(token);
        }
    }
    let mut payload = json!({ "ok": true });
    if let Some(token) = token_out {
        payload["resetToken"] = json!(token);
    }
    Ok(ApiResponse::ok(payload))
}

pub async fn reset_password(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        token: String,
        #[serde(default)]
        password: String,
    }
    let body: Body = parse_json(&req.body)?;
    if body.token.trim().is_empty() {
        return Err(ApiError::bad_request("token is required"));
    }
    if body.password.len() < 8 || body.password.len() > 200 {
        return Err(ApiError::bad_request(
            "\"password\" must be between 8 and 200 characters",
        ));
    }
    let Some(user_id) = consume_token(env, body.token.trim(), "reset").await? else {
        return Err(ApiError::bad_request(
            "The reset link is invalid or expired",
        ));
    };
    let hash = hash_password(&body.password)?;
    run(
        env,
        "UPDATE \"user\" SET password_hash = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[hash.into(), user_id.clone().into()],
    )
    .await?;
    run(
        env,
        "DELETE FROM session WHERE user_id = ?",
        &[user_id.clone().into()],
    )
    .await?;
    let token = create_session(env, &user_id).await?;
    let user = load_user_dto(env, &user_id)
        .await?
        .ok_or_else(|| ApiError::not_found("User"))?;
    let cookie = session_cookie(&token, req.secure);
    Ok(ApiResponse::ok(json!({ "user": user })).header("set-cookie", &cookie))
}

// ---------- Magic link sign-in ----------

pub async fn magic_link_request(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        email: String,
    }
    let body: Body = parse_json(&req.body)?;
    let email = normalize_email(&body.email)?;
    #[derive(Deserialize)]
    struct UserRow {
        id: String,
        name: String,
    }
    let user: Option<UserRow> = first(
        env,
        "SELECT id, name FROM \"user\" WHERE lower(email) = lower(?) AND deactivated = 0",
        &[email.clone().into()],
    )
    .await?;
    let dev = crate::util::var(env, "AUTH_DEV_TOKENS")
        .map(|v| v == "true")
        .unwrap_or(false);
    let mut token_out: Option<String> = None;
    if let Some(user) = user {
        let token = new_token(24)?;
        let hash = sha256_hex(token.as_bytes());
        run(
            env,
            "INSERT INTO magic_link (token_hash, email, expires_at) VALUES (?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+15 minutes'))",
            &[hash.into(), email.clone().into()],
        )
        .await?;
        let link = format!("{}/magic-link?token={token}", base_url(env, &req.origin));
        let text = format!(
            "Hello {},\n\nSign in to It's a Plan: {link}\n\nThe link expires in 15 minutes and works once.",
            user.name
        );
        let vars = vec![
            ("name".to_string(), user.name.clone()),
            ("link".to_string(), link.clone()),
        ];
        let sent = crate::handlers::email_templates::send_template(
            env,
            &email,
            "magic_link",
            &vars,
            "Sign in to It's a Plan",
            &text,
        )
        .await;
        if dev && !sent {
            token_out = Some(token);
        }
    }
    let mut payload = json!({ "ok": true });
    if let Some(token) = token_out {
        payload["magicLinkToken"] = json!(token);
    }
    Ok(ApiResponse::ok(payload))
}

pub async fn magic_link_verify(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let token = if let Ok(body) = parse_json::<serde_json::Value>(&req.body) {
        body.get("token").and_then(|v| v.as_str()).map(String::from)
    } else {
        None
    }
    .or_else(|| req.query.get("token").cloned())
    .filter(|t| !t.trim().is_empty())
    .ok_or_else(|| ApiError::bad_request("token is required"))?;
    let hash = sha256_hex(token.trim().as_bytes());
    #[derive(Deserialize)]
    struct LinkRow {
        id: i64,
        email: String,
    }
    let link: Option<LinkRow> = first(
        env,
        "SELECT id, email FROM magic_link WHERE token_hash = ? AND used_at IS NULL AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        &[hash.into()],
    )
    .await?;
    let Some(link) = link else {
        return Err(ApiError::bad_request(
            "The sign-in link is invalid or expired",
        ));
    };
    run(
        env,
        "UPDATE magic_link SET used_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[link.id.into()],
    )
    .await?;
    #[derive(Deserialize)]
    struct UserIdRow {
        id: String,
    }
    let existing: Option<UserIdRow> = first(
        env,
        "SELECT id FROM \"user\" WHERE lower(email) = lower(?) AND deactivated = 0",
        &[link.email.clone().into()],
    )
    .await?;
    let user_id = match existing {
        Some(row) => {
            run(
                env,
                "UPDATE \"user\" SET email_verified = 1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                &[row.id.clone().into()],
            )
            .await?;
            row.id
        }
        None => {
            #[derive(Deserialize)]
            struct CountRow {
                n: i64,
            }
            let count: i64 = first::<CountRow>(env, "SELECT COUNT(*) AS n FROM \"user\"", &[])
                .await?
                .map(|r| r.n)
                .unwrap_or(0);
            let role = if count == 0 { "god" } else { "user" };
            let local = link.email.split('@').next().unwrap_or("user").to_string();
            let username = format!("{local}-{}", &hex::encode(random_bytes(2)?)[..4]);
            provision_account(env, &local, &link.email, &username, role, "", true, None).await?
        }
    };
    let session = create_session(env, &user_id).await?;
    let user = load_user_dto(env, &user_id)
        .await?
        .ok_or_else(|| ApiError::internal("magic link user missing"))?;
    let cookie = session_cookie(&session, req.secure);
    Ok(ApiResponse::ok(json!({ "user": user })).header("set-cookie", &cookie))
}

// ---------- OIDC / Google sign-in ----------

struct OidcConfig {
    issuer: String,
    client_id: String,
    client_secret: String,
    scopes: String,
}

pub fn oidc_enabled(env: &Env, provider: &str) -> bool {
    match provider {
        "google" => non_empty(env, "GOOGLE_CLIENT_ID") && non_empty(env, "GOOGLE_CLIENT_SECRET"),
        "oidc" => {
            non_empty(env, "OIDC_ISSUER")
                && non_empty(env, "OIDC_CLIENT_ID")
                && non_empty(env, "OIDC_CLIENT_SECRET")
        }
        _ => false,
    }
}

fn non_empty(env: &Env, key: &str) -> bool {
    crate::util::var(env, key)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

fn oidc_config(env: &Env, provider: &str) -> Option<OidcConfig> {
    match provider {
        "google" if oidc_enabled(env, "google") => Some(OidcConfig {
            issuer: crate::util::var(env, "GOOGLE_ISSUER")
                .unwrap_or_else(|| "https://accounts.google.com".into()),
            client_id: crate::util::var(env, "GOOGLE_CLIENT_ID").unwrap_or_default(),
            client_secret: crate::util::var(env, "GOOGLE_CLIENT_SECRET").unwrap_or_default(),
            scopes: "openid email profile".into(),
        }),
        "oidc" if oidc_enabled(env, "oidc") => Some(OidcConfig {
            issuer: crate::util::var(env, "OIDC_ISSUER").unwrap_or_default(),
            client_id: crate::util::var(env, "OIDC_CLIENT_ID").unwrap_or_default(),
            client_secret: crate::util::var(env, "OIDC_CLIENT_SECRET").unwrap_or_default(),
            scopes: crate::util::var(env, "OIDC_SCOPES")
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "openid email profile".into()),
        }),
        _ => None,
    }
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

async fn fetch_text(
    url: &str,
    bearer: Option<&str>,
    form: Option<&str>,
) -> Result<(u16, String), ApiError> {
    let mut headers = Headers::new();
    let _ = headers.set("user-agent", "itsaplan-worker/0.1");
    if let Some(token) = bearer {
        let _ = headers.set("authorization", &format!("Bearer {token}"));
    }
    let mut init = RequestInit::new();
    match form {
        Some(body) => {
            let _ = headers.set("content-type", "application/x-www-form-urlencoded");
            init.with_method(Method::Post)
                .with_body(Some(JsValue::from_str(body)));
        }
        None => {
            init.with_method(Method::Get);
        }
    }
    init.with_headers(headers);
    let request =
        Request::new_with_init(url, &init).map_err(|e| ApiError::internal(&e.to_string()))?;
    let mut resp = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    let status = resp.status_code();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(ApiError::internal(&format!(
            "Identity provider HTTP {status}"
        )));
    }
    Ok((status, text))
}

async fn oidc_discovery(issuer: &str) -> Result<serde_json::Value, ApiError> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let (_, text) = fetch_text(&url, None, None).await?;
    serde_json::from_str(&text).map_err(|_| ApiError::internal("Invalid OIDC discovery document"))
}

pub async fn oauth_start(
    env: &Env,
    req: &HttpReq,
    provider: &str,
) -> Result<ApiResponse, ApiError> {
    let cfg = oidc_config(env, provider).ok_or_else(|| ApiError::not_found("Sign-in provider"))?;
    let discovery = oidc_discovery(&cfg.issuer).await?;
    let auth_endpoint = discovery
        .get("authorization_endpoint")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::internal("OIDC provider has no authorization endpoint"))?;
    let state = new_token(24)?;
    let state_hash = sha256_hex(state.as_bytes());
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
        "INSERT INTO oauth_state (state_hash, provider, redirect_to, expires_at) VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+10 minutes'))",
        &[state_hash.into(), provider.into(), redirect_to.into()],
    )
    .await?;
    let redirect_uri = format!("{}/api/auth/oauth/{}/callback", req.origin, provider);
    let separator = if auth_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let url = format!(
        "{auth_endpoint}{separator}response_type=code&client_id={}&redirect_uri={}&scope={}&state={}",
        url_encode(&cfg.client_id),
        url_encode(&redirect_uri),
        url_encode(&cfg.scopes),
        url_encode(&state)
    );
    Ok(ApiResponse::bytes(302, "text/plain", Vec::new()).header("location", &url))
}

#[derive(Deserialize)]
struct OAuthStateRow {
    id: i64,
    redirect_to: String,
}

pub async fn oauth_callback(
    env: &Env,
    req: &HttpReq,
    provider: &str,
) -> Result<ApiResponse, ApiError> {
    if let Some(error) = req.query.get("error") {
        return Err(ApiError::bad_request(&format!("Sign-in failed: {error}")));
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
    let hash = sha256_hex(state.as_bytes());
    let saved: Option<OAuthStateRow> = first(
        env,
        "SELECT id, redirect_to FROM oauth_state WHERE state_hash = ? AND provider = ? AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        &[hash.into(), provider.into()],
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
    let cfg = oidc_config(env, provider).ok_or_else(|| ApiError::not_found("Sign-in provider"))?;
    let discovery = oidc_discovery(&cfg.issuer).await?;
    let token_endpoint = discovery
        .get("token_endpoint")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::internal("OIDC provider has no token endpoint"))?;
    let redirect_uri = format!("{}/api/auth/oauth/{}/callback", req.origin, provider);
    let form = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&client_secret={}",
        url_encode(&code),
        url_encode(&redirect_uri),
        url_encode(&cfg.client_id),
        url_encode(&cfg.client_secret)
    );
    let (_, token_text) = fetch_text(token_endpoint, None, Some(&form)).await?;
    let token_body: serde_json::Value = serde_json::from_str(&token_text)
        .map_err(|_| ApiError::internal("Invalid token response"))?;
    let access_token = token_body
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::internal("Identity provider returned no access token"))?;

    let mut claims: serde_json::Value = serde_json::Value::Null;
    if let Some(userinfo) = discovery.get("userinfo_endpoint").and_then(|v| v.as_str()) {
        if let Ok((_, text)) = fetch_text(userinfo, Some(access_token), None).await {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                claims = value;
            }
        }
    }
    if claims.get("email").and_then(|v| v.as_str()).is_none() {
        if let Some(id_token) = token_body.get("id_token").and_then(|v| v.as_str()) {
            if let Some(payload) = id_token.split('.').nth(1) {
                if let Some(bytes) = crate::handlers::push::b64url_decode(payload) {
                    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        claims = value;
                    }
                }
            }
        }
    }
    let email_raw = claims
        .get("email")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("The identity provider returned no email address"))?;
    let email = normalize_email(email_raw)?;
    let name = claims
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| email.split('@').next().unwrap_or("User"))
        .to_string();
    let picture = claims.get("picture").and_then(|v| v.as_str());
    let email_verified = claims
        .get("email_verified")
        .map(|v| v.as_bool().unwrap_or(false) || v.as_str() == Some("true"))
        .unwrap_or(false);

    #[derive(Deserialize)]
    struct UserRow {
        id: String,
        deactivated: i64,
    }
    let existing: Option<UserRow> = first(
        env,
        "SELECT id, deactivated FROM \"user\" WHERE lower(email) = lower(?)",
        &[email.clone().into()],
    )
    .await?;
    let user_id = match existing {
        Some(row) => {
            if row.deactivated != 0 {
                return Err(ApiError::forbidden("This account is deactivated"));
            }
            if email_verified {
                let _ = run(
                    env,
                    "UPDATE \"user\" SET email_verified = 1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                    &[row.id.clone().into()],
                )
                .await;
            }
            if let Some(image) = picture {
                let _ = run(
                    env,
                    "UPDATE \"user\" SET image = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                    &[image.into(), row.id.clone().into()],
                )
                .await;
            }
            row.id
        }
        None => {
            #[derive(Deserialize)]
            struct CountRow {
                n: i64,
            }
            let count: i64 = first::<CountRow>(env, "SELECT COUNT(*) AS n FROM \"user\"", &[])
                .await?
                .map(|r| r.n)
                .unwrap_or(0);
            let role = if count == 0 { "god" } else { "user" };
            let local = email.split('@').next().unwrap_or("user");
            let username = format!("{local}-{}", &hex::encode(random_bytes(2)?)[..4]);
            provision_account(env, &name, &email, &username, role, "", true, picture).await?
        }
    };
    let token = create_session(env, &user_id).await?;
    let cookie = session_cookie(&token, req.secure);
    Ok(ApiResponse::bytes(302, "text/plain", Vec::new())
        .header("location", &saved.redirect_to)
        .header("set-cookie", &cookie))
}
