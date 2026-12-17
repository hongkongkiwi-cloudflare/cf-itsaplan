use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use worker::Env;

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::handlers::push::{b64url_decode, b64url_encode};
use crate::util::{all, first, insert, parse_json, random_bytes, run, ApiResponse};
use crate::HttpReq;

// ---------- Minimal CBOR reader ----------

enum Cbor {
    Int(i64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Bool(bool),
    Null,
}

fn read_len(data: &[u8], pos: usize, info: u8) -> Option<(u64, usize)> {
    match info {
        0..=23 => Some((info as u64, pos)),
        24 => Some((*data.get(pos)? as u64, pos + 1)),
        25 => {
            let b = [*data.get(pos)?, *data.get(pos + 1)?];
            Some((u16::from_be_bytes(b) as u64, pos + 2))
        }
        26 => {
            let b = [
                *data.get(pos)?,
                *data.get(pos + 1)?,
                *data.get(pos + 2)?,
                *data.get(pos + 3)?,
            ];
            Some((u32::from_be_bytes(b) as u64, pos + 4))
        }
        27 => {
            let mut b = [0u8; 8];
            for (i, slot) in b.iter_mut().enumerate() {
                *slot = *data.get(pos + i)?;
            }
            Some((u64::from_be_bytes(b), pos + 8))
        }
        _ => None,
    }
}

fn cbor_parse(data: &[u8], pos: usize, depth: usize) -> Option<(Cbor, usize)> {
    if depth > 16 || pos >= data.len() {
        return None;
    }
    let initial = data[pos];
    let major = initial >> 5;
    let info = initial & 0x1f;
    let (len, mut next) = read_len(data, pos + 1, info)?;
    let mut end = next;
    match major {
        0 => Some((Cbor::Int(len as i64), end)),
        1 => Some((Cbor::Int(-1 - len as i64), end)),
        2 => {
            let len = len as usize;
            if next.checked_add(len)? > data.len() {
                return None;
            }
            let bytes = data[next..next + len].to_vec();
            next += len;
            end = next;
            Some((Cbor::Bytes(bytes), end))
        }
        3 => {
            let len = len as usize;
            if next.checked_add(len)? > data.len() {
                return None;
            }
            let text = String::from_utf8(data[next..next + len].to_vec()).ok()?;
            next += len;
            end = next;
            Some((Cbor::Text(text), end))
        }
        4 => {
            let mut items = Vec::new();
            for _ in 0..len {
                let (item, n) = cbor_parse(data, next, depth + 1)?;
                items.push(item);
                next = n;
            }
            Some((Cbor::Array(items), next))
        }
        5 => {
            let mut items = Vec::new();
            for _ in 0..len {
                let (k, n) = cbor_parse(data, next, depth + 1)?;
                let (v, m) = cbor_parse(data, n, depth + 1)?;
                items.push((k, v));
                next = m;
            }
            Some((Cbor::Map(items), next))
        }
        7 => match info {
            20 => Some((Cbor::Bool(false), next)),
            21 => Some((Cbor::Bool(true), next)),
            22 | 23 => Some((Cbor::Null, next)),
            _ => Some((Cbor::Null, next)),
        },
        _ => {
            let _ = end;
            None
        }
    }
}

fn map_get<'a>(map: &'a [(Cbor, Cbor)], key: &str) -> Option<&'a Cbor> {
    map.iter().find_map(|(k, v)| match k {
        Cbor::Text(t) if t == key => Some(v),
        _ => None,
    })
}

fn map_get_int(map: &[(Cbor, Cbor)], key: i64) -> Option<&Cbor> {
    map.iter().find_map(|(k, v)| match k {
        Cbor::Int(n) if *n == key => Some(v),
        _ => None,
    })
}

fn origin_host(origin: &str) -> String {
    let rest = origin.split_once("://").map(|(_, r)| r).unwrap_or(origin);
    rest.split(['/', ':']).next().unwrap_or("").to_string()
}

fn sha256(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn der_to_raw(der: &[u8]) -> Option<Vec<u8>> {
    if der.len() < 8 || der[0] != 0x30 {
        return None;
    }
    let mut pos = 2;
    if der[1] & 0x80 != 0 {
        let n = (der[1] & 0x7f) as usize;
        if n == 0 || n > 2 || der.len() < 2 + n {
            return None;
        }
        pos = 2 + n;
    }
    let mut parts: Vec<[u8; 32]> = Vec::new();
    while pos < der.len() && parts.len() < 2 {
        if der[pos] != 0x02 {
            return None;
        }
        pos += 1;
        if pos >= der.len() {
            return None;
        }
        let len = der[pos] as usize;
        pos += 1;
        if len & 0x80 != 0 || pos + len > der.len() {
            return None;
        }
        let mut value = &der[pos..pos + len];
        while value.len() > 1 && value[0] == 0 {
            value = &value[1..];
        }
        if value.len() > 32 {
            return None;
        }
        let mut out = [0u8; 32];
        out[32 - value.len()..].copy_from_slice(value);
        parts.push(out);
        pos += len;
    }
    if parts.len() != 2 {
        return None;
    }
    let mut raw = Vec::with_capacity(64);
    raw.extend_from_slice(&parts[0]);
    raw.extend_from_slice(&parts[1]);
    Some(raw)
}

struct AuthData {
    sign_count: i64,
    credential_id: Option<String>,
    public_key: Option<String>,
}

fn parse_auth_data(raw: &[u8], rp_id: &str, require_attested: bool) -> Result<AuthData, ApiError> {
    if raw.len() < 37 {
        return Err(ApiError::bad_request("Invalid authenticator data"));
    }
    let expected = sha256(rp_id.as_bytes());
    if raw[0..32] != expected[..] {
        return Err(ApiError::bad_request("The passkey belongs to another site"));
    }
    let flags = raw[32];
    if flags & 0x01 == 0 {
        return Err(ApiError::bad_request("User presence is required"));
    }
    let sign_count = u32::from_be_bytes([raw[33], raw[34], raw[35], raw[36]]) as i64;
    let mut credential_id = None;
    let mut public_key = None;
    if flags & 0x40 != 0 {
        if raw.len() < 55 {
            return Err(ApiError::bad_request("Invalid attested credential data"));
        }
        let cred_len = u16::from_be_bytes([raw[53], raw[54]]) as usize;
        if raw.len() < 55 + cred_len {
            return Err(ApiError::bad_request("Invalid credential id"));
        }
        let cred = &raw[55..55 + cred_len];
        credential_id = Some(b64url_encode(cred));
        let cose_start = 55 + cred_len;
        let (cose, _) = cbor_parse(raw, cose_start, 0)
            .ok_or_else(|| ApiError::bad_request("Invalid credential public key"))?;
        let map = match cose {
            Cbor::Map(items) => items,
            _ => return Err(ApiError::bad_request("Invalid credential public key")),
        };
        let kty = match map_get_int(&map, 1) {
            Some(Cbor::Int(n)) => *n,
            _ => return Err(ApiError::bad_request("Unsupported credential key type")),
        };
        let crv = match map_get_int(&map, -1) {
            Some(Cbor::Int(n)) => *n,
            _ => return Err(ApiError::bad_request("Unsupported credential curve")),
        };
        if kty != 2 || crv != 1 {
            return Err(ApiError::bad_request(
                "Only EC2 P-256 passkeys are supported",
            ));
        }
        let x = match map_get_int(&map, -2) {
            Some(Cbor::Bytes(b)) if b.len() == 32 => b.clone(),
            _ => return Err(ApiError::bad_request("Invalid credential public key")),
        };
        let y = match map_get_int(&map, -3) {
            Some(Cbor::Bytes(b)) if b.len() == 32 => b.clone(),
            _ => return Err(ApiError::bad_request("Invalid credential public key")),
        };
        let mut point = Vec::with_capacity(65);
        point.push(0x04);
        point.extend_from_slice(&x);
        point.extend_from_slice(&y);
        public_key = Some(b64url_encode(&point));
    } else if require_attested {
        return Err(ApiError::bad_request(
            "The passkey did not include a credential public key",
        ));
    }
    Ok(AuthData {
        sign_count,
        credential_id,
        public_key,
    })
}

fn client_data(raw: &[u8], expected_type: &str, origin: &str) -> Result<Value, ApiError> {
    let value: Value =
        serde_json::from_slice(raw).map_err(|_| ApiError::bad_request("Invalid client data"))?;
    let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if kind != expected_type {
        return Err(ApiError::bad_request("Unexpected passkey ceremony type"));
    }
    let got_origin = value.get("origin").and_then(|v| v.as_str()).unwrap_or("");
    if got_origin != origin {
        return Err(ApiError::bad_request("Passkey origin mismatch"));
    }
    Ok(value)
}

fn challenge_from_client(value: &Value) -> Option<Vec<u8>> {
    let encoded = value.get("challenge").and_then(|v| v.as_str())?;
    b64url_decode(encoded)
}

async fn consume_challenge(
    env: &Env,
    challenge: &[u8],
    purpose: &str,
    user_id: Option<&str>,
) -> Result<bool, ApiError> {
    let hash = sha256_hex(challenge);
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        user_id: Option<String>,
    }
    let row: Option<Row> = first(
        env,
        "SELECT id, user_id FROM webauthn_challenge WHERE challenge_hash = ? AND purpose = ? AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        &[hash.into(), purpose.into()],
    )
    .await?;
    let Some(row) = row else { return Ok(false) };
    if let Some(uid) = user_id {
        if let Some(bound) = row.user_id.as_deref() {
            if bound != uid {
                return Ok(false);
            }
        }
    }
    run(
        env,
        "DELETE FROM webauthn_challenge WHERE id = ?",
        &[row.id.into()],
    )
    .await?;
    Ok(true)
}

async fn store_challenge(
    env: &Env,
    challenge: &[u8],
    user_id: Option<&str>,
    purpose: &str,
) -> Result<(), ApiError> {
    let hash = sha256_hex(challenge);
    run(
        env,
        "INSERT INTO webauthn_challenge (challenge_hash, user_id, purpose, expires_at) VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+5 minutes'))",
        &[hash.into(), user_id.map(String::from).into(), purpose.into()],
    )
    .await?;
    Ok(())
}

async fn passkeys_for_user(env: &Env, user_id: &str) -> Result<Vec<Value>, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        credential_id: String,
        sign_count: i64,
        transports: String,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, name, credential_id, sign_count, transports, created_at FROM passkey WHERE user_id = ? ORDER BY id",
        &[user_id.into()],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let transports: Value =
                serde_json::from_str(&r.transports).unwrap_or_else(|_| json!([]));
            json!({
                "id": r.id,
                "name": r.name,
                "credentialId": r.credential_id,
                "signCount": r.sign_count,
                "transports": transports,
                "createdAt": r.created_at,
            })
        })
        .collect())
}

// ---------- Registration ----------

pub async fn register_options(
    env: &Env,
    req: &HttpReq,
    user: &AuthUser,
) -> Result<ApiResponse, ApiError> {
    let challenge = random_bytes(32)?;
    store_challenge(env, &challenge, Some(&user.id), "register").await?;
    let rp_id = origin_host(&req.origin);
    #[derive(Deserialize)]
    struct Row {
        credential_id: String,
        transports: String,
    }
    let existing: Vec<Row> = all(
        env,
        "SELECT credential_id, transports FROM passkey WHERE user_id = ?",
        &[user.id.clone().into()],
    )
    .await?;
    let exclude: Vec<Value> = existing
        .into_iter()
        .map(|r| {
            json!({
                "type": "public-key",
                "id": r.credential_id,
                "transports": serde_json::from_str::<Value>(&r.transports).unwrap_or_else(|_| json!([])),
            })
        })
        .collect();
    Ok(ApiResponse::ok(json!({
        "challenge": b64url_encode(&challenge),
        "rp": { "name": "It's a Plan", "id": rp_id },
        "user": {
            "id": b64url_encode(user.id.as_bytes()),
            "name": user.email,
            "displayName": user.name,
        },
        "pubKeyCredParams": [{ "type": "public-key", "alg": -7 }],
        "timeout": 60000,
        "attestation": "none",
        "authenticatorSelection": {
            "residentKey": "preferred",
            "userVerification": "preferred",
        },
        "excludeCredentials": exclude,
    })))
}

fn required_b64(value: &Value, key: &str) -> Result<Vec<u8>, ApiError> {
    let raw = value
        .get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request(format!("{key} is required")))?;
    b64url_decode(raw).ok_or_else(|| ApiError::bad_request(format!("Invalid {key}")))
}

pub async fn register_verify(
    env: &Env,
    req: &HttpReq,
    user: &AuthUser,
) -> Result<ApiResponse, ApiError> {
    let body = parse_json::<Value>(&req.body)?;
    let response = body
        .get("credential")
        .and_then(|c| c.get("response"))
        .or_else(|| body.get("response"))
        .ok_or_else(|| ApiError::bad_request("credential is required"))?;
    let client_raw = required_b64(response, "clientDataJSON")?;
    let attestation_raw = required_b64(response, "attestationObject")?;
    let client = client_data(&client_raw, "webauthn.create", &req.origin)?;
    let challenge =
        challenge_from_client(&client).ok_or_else(|| ApiError::bad_request("Invalid challenge"))?;
    if !consume_challenge(env, &challenge, "register", Some(&user.id)).await? {
        return Err(ApiError::bad_request(
            "The passkey challenge is invalid or expired",
        ));
    }
    let (attestation, _) = cbor_parse(&attestation_raw, 0, 0)
        .ok_or_else(|| ApiError::bad_request("Invalid attestation object"))?;
    let map = match attestation {
        Cbor::Map(items) => items,
        _ => return Err(ApiError::bad_request("Invalid attestation object")),
    };
    let auth_raw = match map_get(&map, "authData") {
        Some(Cbor::Bytes(b)) => b.clone(),
        _ => return Err(ApiError::bad_request("Invalid authenticator data")),
    };
    let rp_id = origin_host(&req.origin);
    let parsed = parse_auth_data(&auth_raw, &rp_id, true)?;
    let credential_id = parsed
        .credential_id
        .ok_or_else(|| ApiError::bad_request("Missing credential id"))?;
    let public_key = parsed
        .public_key
        .ok_or_else(|| ApiError::bad_request("Missing credential public key"))?;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or("Passkey")
        .chars()
        .take(80)
        .collect::<String>();
    let transports = body
        .get("transports")
        .or_else(|| response.get("transports"))
        .cloned()
        .unwrap_or_else(|| json!([]))
        .to_string();
    #[derive(Deserialize)]
    struct Existing {
        id: i64,
    }
    let existing: Option<Existing> = first(
        env,
        "SELECT id FROM passkey WHERE credential_id = ?",
        &[credential_id.clone().into()],
    )
    .await?;
    if existing.is_some() {
        return Err(ApiError::conflict("This passkey is already registered"));
    }
    let id = insert(
        env,
        "INSERT INTO passkey (user_id, name, credential_id, public_key, sign_count, transports) VALUES (?, ?, ?, ?, ?, ?)",
        &[
            user.id.clone().into(),
            name.clone().into(),
            credential_id.clone().into(),
            public_key.into(),
            parsed.sign_count.into(),
            transports.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "credentialId": credential_id,
        "signCount": parsed.sign_count,
    })))
}

// ---------- Authentication ----------

pub async fn login_options(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let body = parse_json::<Value>(&req.body).unwrap_or_else(|_| json!({}));
    let challenge = random_bytes(32)?;
    let rp_id = origin_host(&req.origin);
    let mut allow: Vec<Value> = Vec::new();
    let mut user_id: Option<String> = None;
    if let Some(email) = body.get("email").and_then(|v| v.as_str()) {
        let email = crate::util::normalize_email(email)?;
        #[derive(Deserialize)]
        struct UserRow {
            id: String,
        }
        let user: Option<UserRow> = first(
            env,
            "SELECT id FROM \"user\" WHERE lower(email) = lower(?)",
            &[email.into()],
        )
        .await?;
        if let Some(user) = user {
            user_id = Some(user.id.clone());
            #[derive(Deserialize)]
            struct Row {
                credential_id: String,
                transports: String,
            }
            let rows: Vec<Row> = all(
                env,
                "SELECT credential_id, transports FROM passkey WHERE user_id = ?",
                &[user.id.into()],
            )
            .await?;
            for row in rows {
                allow.push(json!({
                    "type": "public-key",
                    "id": row.credential_id,
                    "transports": serde_json::from_str::<Value>(&row.transports).unwrap_or_else(|_| json!([])),
                }));
            }
        }
    }
    store_challenge(env, &challenge, user_id.as_deref(), "login").await?;
    Ok(ApiResponse::ok(json!({
        "challenge": b64url_encode(&challenge),
        "rpId": rp_id,
        "timeout": 60000,
        "userVerification": "preferred",
        "allowCredentials": allow,
    })))
}

pub async fn login_verify(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let body = parse_json::<Value>(&req.body)?;
    let credential = body
        .get("credential")
        .cloned()
        .unwrap_or_else(|| body.clone());
    let credential_id = credential
        .get("id")
        .or_else(|| credential.get("rawId"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("credential id is required"))?;
    let response = credential.get("response").cloned().unwrap_or(Value::Null);
    let client_raw = required_b64(&response, "clientDataJSON")?;
    let auth_raw = required_b64(&response, "authenticatorData")?;
    let signature_raw = required_b64(&response, "signature")?;
    let client = client_data(&client_raw, "webauthn.get", &req.origin)?;
    let challenge =
        challenge_from_client(&client).ok_or_else(|| ApiError::bad_request("Invalid challenge"))?;

    #[derive(Deserialize)]
    struct KeyRow {
        id: i64,
        user_id: String,
        public_key: String,
        sign_count: i64,
    }
    let key: Option<KeyRow> = first(
        env,
        "SELECT id, user_id, public_key, sign_count FROM passkey WHERE credential_id = ?",
        &[credential_id.into()],
    )
    .await?;
    let key = key.ok_or_else(|| ApiError::new(401, "Unknown passkey"))?;
    if !consume_challenge(env, &challenge, "login", Some(&key.user_id)).await? {
        return Err(ApiError::bad_request(
            "The passkey challenge is invalid or expired",
        ));
    }
    let rp_id = origin_host(&req.origin);
    let parsed = parse_auth_data(&auth_raw, &rp_id, false)?;
    let public_bytes = b64url_decode(&key.public_key)
        .ok_or_else(|| ApiError::internal("Stored passkey public key is invalid"))?;
    let verifying_key = VerifyingKey::from_sec1_bytes(&public_bytes)
        .map_err(|_| ApiError::internal("Stored passkey public key is invalid"))?;
    let raw_sig = der_to_raw(&signature_raw)
        .ok_or_else(|| ApiError::bad_request("Invalid passkey signature"))?;
    let signature = Signature::from_slice(&raw_sig)
        .map_err(|_| ApiError::bad_request("Invalid passkey signature"))?;
    let mut message = auth_raw.clone();
    message.extend_from_slice(&sha256(&client_raw));
    if verifying_key.verify(&message, &signature).is_err() {
        return Err(ApiError::new(401, "Invalid passkey signature"));
    }
    if parsed.sign_count > 0 && parsed.sign_count <= key.sign_count {
        return Err(ApiError::new(
            401,
            "The passkey sign counter did not increase",
        ));
    }
    run(
        env,
        "UPDATE passkey SET sign_count = ? WHERE id = ?",
        &[parsed.sign_count.into(), key.id.into()],
    )
    .await?;
    #[derive(Deserialize)]
    struct UserRow {
        deactivated: i64,
    }
    let user: Option<UserRow> = first(
        env,
        "SELECT deactivated FROM \"user\" WHERE id = ?",
        &[key.user_id.clone().into()],
    )
    .await?;
    let Some(user) = user else {
        return Err(ApiError::new(401, "Unknown passkey"));
    };
    if user.deactivated != 0 {
        return Err(ApiError::forbidden("This account is deactivated"));
    }
    let token = crate::auth::create_session(env, &key.user_id).await?;
    let dto = crate::auth::load_user_dto(env, &key.user_id)
        .await?
        .ok_or_else(|| ApiError::internal("signed-in user missing"))?;
    let cookie = format!(
        "session_token={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000{}",
        if req.secure { "; Secure" } else { "" }
    );
    Ok(ApiResponse::ok(json!({ "user": dto })).header("set-cookie", &cookie))
}

// ---------- Passkey management ----------

pub async fn list_passkeys(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    Ok(ApiResponse::ok(json!(
        passkeys_for_user(env, &user.id).await?
    )))
}

pub async fn delete_passkey(env: &Env, user: &AuthUser, id: i64) -> Result<ApiResponse, ApiError> {
    let result = run(
        env,
        "DELETE FROM passkey WHERE id = ? AND user_id = ?",
        &[id.into(), user.id.clone().into()],
    )
    .await?;
    if crate::util::changes(&result) == 0 {
        return Err(ApiError::not_found("Passkey"));
    }
    Ok(ApiResponse::no_content())
}
