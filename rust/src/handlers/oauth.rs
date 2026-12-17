use serde::Deserialize;
use serde_json::{json, Value};
use worker::Env;

use crate::auth::{authenticate, sha256_hex};
use crate::error::ApiError;
use crate::util::{first, insert, new_token, run, ApiResponse};
use crate::HttpReq;

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = if i + 1 < bytes.len() {
            bytes[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < bytes.len() {
            bytes[i + 2] as u32
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(n & 63) as usize] as char);
        }
        i += 3;
    }
    out
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn form_params(body: &[u8]) -> std::collections::HashMap<String, String> {
    let text = String::from_utf8_lossy(body);
    let mut out = std::collections::HashMap::new();
    for pair in text.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            out.insert(percent_decode(k), percent_decode(v));
        }
    }
    out
}

fn json_error(status: u16, error: &str, description: &str) -> ApiResponse {
    ApiResponse::json(
        status,
        &json!({ "error": error, "error_description": description }),
    )
}

fn protected_resource_metadata(origin: &str) -> Value {
    json!({
        "resource": format!("{origin}/mcp"),
        "authorization_servers": [origin],
        "bearer_methods_supported": ["header"],
        "resource_name": "It's a Plan",
    })
}

fn authorization_server_metadata(origin: &str) -> Value {
    json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "token_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256", "plain"],
        "scopes_supported": ["mcp"],
    })
}

pub async fn handle_oauth(env: &Env, req: &HttpReq) -> Option<Result<ApiResponse, ApiError>> {
    let segs: Vec<&str> = req.segments.iter().map(String::as_str).collect();
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", [".well-known", "oauth-protected-resource"])
        | ("GET", [".well-known", "oauth-protected-resource", _]) => {
            return Some(Ok(ApiResponse::ok(protected_resource_metadata(
                &req.origin,
            ))))
        }
        ("GET", [".well-known", "oauth-authorization-server"])
        | ("GET", [".well-known", "oauth-authorization-server", _]) => {
            return Some(Ok(ApiResponse::ok(authorization_server_metadata(
                &req.origin,
            ))))
        }
        ("POST", ["oauth", "register"]) => return Some(register_client(env, req).await),
        ("GET", ["oauth", "authorize"]) => return Some(authorize(env, req).await),
        ("POST", ["oauth", "token"]) => return Some(token(env, req).await),
        _ => None,
    }
}

async fn register_client(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let body: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
    let name = body
        .get("client_name")
        .and_then(|v| v.as_str())
        .unwrap_or("MCP client")
        .chars()
        .take(120)
        .collect::<String>();
    let redirects: Vec<String> = body
        .get("redirect_uris")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str())
                .filter(|u| {
                    u.starts_with("https://")
                        || u.starts_with("http://localhost")
                        || u.starts_with("http://127.0.0.1")
                })
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    if redirects.is_empty() {
        return Err(ApiError::bad_request(
            "\"redirect_uris\" must contain at least one valid URL",
        ));
    }
    let client_id = format!("oc_{}", new_token(12)?);
    insert(
        env,
        "INSERT INTO oauth_client (client_id, client_name, redirect_uris) VALUES (?, ?, ?)",
        &[
            client_id.clone().into(),
            name.clone().into(),
            json!(redirects).to_string().into(),
        ],
    )
    .await?;
    Ok(ApiResponse::json(
        201,
        &json!({
            "client_id": client_id,
            "client_name": name,
            "redirect_uris": redirects,
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code"],
            "response_types": ["code"],
        }),
    ))
}

#[derive(Deserialize)]
struct ClientRow {
    redirect_uris: String,
}

async fn authorize(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let Some(user) = authenticate(env, req).await? else {
        return Ok(ApiResponse::text(
            401,
            "text/html; charset=utf-8",
            "<!doctype html><html><body><h1>Sign in required</h1><p>Sign in to It's a Plan in this browser, then open this authorization link again.</p></body></html>",
        ));
    };
    let client_id = req.query.get("client_id").cloned().unwrap_or_default();
    let redirect_uri = req.query.get("redirect_uri").cloned().unwrap_or_default();
    let response_type = req.query.get("response_type").cloned().unwrap_or_default();
    if response_type != "code" {
        return Ok(json_error(
            400,
            "unsupported_response_type",
            "response_type must be code",
        ));
    }
    let client: Option<ClientRow> = first(
        env,
        "SELECT redirect_uris FROM oauth_client WHERE client_id = ?",
        &[client_id.clone().into()],
    )
    .await?;
    let Some(client) = client else {
        return Ok(json_error(400, "invalid_client", "Unknown client_id"));
    };
    let uris: Vec<String> = serde_json::from_str(&client.redirect_uris).unwrap_or_default();
    if !uris.iter().any(|u| u == &redirect_uri) {
        return Ok(json_error(
            400,
            "invalid_redirect_uri",
            "redirect_uri is not registered for this client",
        ));
    }
    let code = new_token(24)?;
    let challenge = req.query.get("code_challenge").cloned().unwrap_or_default();
    let method = req
        .query
        .get("code_challenge_method")
        .cloned()
        .unwrap_or_else(|| "S256".into());
    run(
        env,
        "INSERT INTO oauth_code (code_hash, client_id, user_id, redirect_uri, code_challenge, code_challenge_method, expires_at) VALUES (?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+10 minutes'))",
        &[
            sha256_hex(code.as_bytes()).into(),
            client_id.into(),
            user.id.into(),
            redirect_uri.clone().into(),
            challenge.into(),
            method.into(),
        ],
    )
    .await?;
    let mut location = format!("{redirect_uri}?code={code}");
    if let Some(state) = req.query.get("state") {
        location.push_str(&format!("&state={}", percent_encode(state)));
    }
    Ok(
        ApiResponse::bytes(302, "text/plain; charset=utf-8", Vec::new())
            .header("location", &location),
    )
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn token(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let content_type = req.header("content-type").unwrap_or("").to_lowercase();
    let params: std::collections::HashMap<String, String> =
        if content_type.contains("json") || req.body.first() == Some(&b'{') {
            serde_json::from_slice::<Value>(&req.body)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .map(|map| {
                    map.into_iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            form_params(&req.body)
        };
    if params.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return Ok(json_error(
            400,
            "unsupported_grant_type",
            "Only authorization_code is supported",
        ));
    }
    let code = params.get("code").cloned().unwrap_or_default();
    let client_id = params.get("client_id").cloned().unwrap_or_default();
    let redirect_uri = params.get("redirect_uri").cloned().unwrap_or_default();
    let verifier = params.get("code_verifier").cloned().unwrap_or_default();
    let code_hash = sha256_hex(code.as_bytes());
    #[derive(Deserialize)]
    struct FullCodeRow {
        client_id: String,
        user_id: String,
        redirect_uri: String,
        code_challenge: String,
        code_challenge_method: String,
    }
    let row: Option<FullCodeRow> = first(
        env,
        "SELECT client_id, user_id, redirect_uri, code_challenge, code_challenge_method FROM oauth_code WHERE code_hash = ?",
        &[code_hash.clone().into()],
    )
    .await?;
    let Some(row) = row else {
        return Ok(json_error(
            400,
            "invalid_grant",
            "Invalid authorization code",
        ));
    };
    if row.client_id != client_id || row.redirect_uri != redirect_uri {
        return Ok(json_error(
            400,
            "invalid_grant",
            "Client or redirect_uri does not match the authorization code",
        ));
    }
    if !row.code_challenge.is_empty() {
        let expected = if row.code_challenge_method == "plain" {
            verifier.clone()
        } else {
            base64url(&sha256_bytes(verifier.as_bytes()))
        };
        if expected != row.code_challenge {
            return Ok(json_error(
                400,
                "invalid_grant",
                "code_verifier does not match code_challenge",
            ));
        }
    }
    #[derive(Deserialize)]
    struct ExpiresRow {
        expired: i64,
    }
    let expired: Option<ExpiresRow> = first(
        env,
        "SELECT CASE WHEN expires_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now') THEN 1 ELSE 0 END AS expired FROM oauth_code WHERE code_hash = ?",
        &[code_hash.clone().into()],
    )
    .await?;
    if expired.map(|r| r.expired != 0).unwrap_or(true) {
        return Ok(json_error(
            400,
            "invalid_grant",
            "The authorization code has expired",
        ));
    }
    let access_token = format!("oa_{}", new_token(32)?);
    let token_hash = sha256_hex(access_token.as_bytes());
    run(
        env,
        "DELETE FROM oauth_code WHERE code_hash = ?",
        &[code_hash.into()],
    )
    .await?;
    insert(
        env,
        "INSERT INTO oauth_token (token_hash, client_id, user_id, expires_at) VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 hour'))",
        &[token_hash.into(), client_id.into(), row.user_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": 3600,
        "scope": "mcp",
    })))
}

fn sha256_bytes(data: &[u8]) -> Vec<u8> {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(data);
    hasher.finalize().to_vec()
}
