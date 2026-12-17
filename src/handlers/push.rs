use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use worker::wasm_bindgen::JsValue;
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

use crate::util::{all, random_bytes, run, var};

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn b64url_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | bytes[i + 2] as u32;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(B64[((n >> 6) & 63) as usize] as char);
        out.push(B64[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = (bytes[i] as u32) << 16;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
    } else if rem == 2 {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(B64[((n >> 6) & 63) as usize] as char);
    }
    out
}

pub fn b64url_decode(raw: &str) -> Option<Vec<u8>> {
    let mut vals: Vec<u8> = Vec::new();
    for ch in raw.trim().trim_end_matches('=').bytes() {
        let v = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        vals.push(v);
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = ((vals[i] as u32) << 18)
            | ((vals[i + 1] as u32) << 12)
            | ((vals[i + 2] as u32) << 6)
            | vals[i + 3] as u32;
        out.push((n >> 16) as u8);
        out.push((n >> 8) as u8);
        out.push(n as u8);
        i += 4;
    }
    let rem = vals.len() - i;
    if rem == 2 {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12);
        out.push((n >> 16) as u8);
    } else if rem == 3 {
        let n =
            ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12) | ((vals[i + 2] as u32) << 6);
        out.push((n >> 16) as u8);
        out.push((n >> 8) as u8);
    } else if rem == 1 {
        return None;
    }
    Some(out)
}

pub fn vapid_public_key(env: &Env) -> Option<String> {
    var(env, "VAPID_PUBLIC_KEY").filter(|k| !k.trim().is_empty())
}

pub struct PushConfig {
    pub enabled: bool,
    pub public_key: String,
}

pub fn config(env: &Env) -> PushConfig {
    let has_private = var(env, "VAPID_PRIVATE_KEY")
        .map(|k| !k.trim().is_empty())
        .unwrap_or(false);
    let public_key = vapid_public_key(env).unwrap_or_default();
    PushConfig {
        enabled: has_private && !public_key.is_empty(),
        public_key,
    }
}

fn endpoint_origin(endpoint: &str) -> Option<String> {
    let scheme_end = endpoint.find("://")?;
    let rest = &endpoint[scheme_end + 3..];
    let host = rest.split('/').next()?;
    Some(format!("{}://{}", &endpoint[..scheme_end], host))
}

fn vapid_header(env: &Env, endpoint: &str) -> Option<String> {
    let private = b64url_decode(&var(env, "VAPID_PRIVATE_KEY")?)?;
    let public = var(env, "VAPID_PUBLIC_KEY")?;
    let subject = var(env, "VAPID_SUBJECT").unwrap_or_else(|| "mailto:admin@example.com".into());
    let audience = endpoint_origin(endpoint)?;
    let now = (worker::Date::now().as_millis() / 1000) as i64;
    let header = b64url_encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = b64url_encode(
        json!({ "aud": audience, "exp": now + 12 * 3600, "sub": subject })
            .to_string()
            .as_bytes(),
    );
    let signing_input = format!("{header}.{claims}");
    let key = SigningKey::from_slice(&private).ok()?;
    let signature: Signature = key.sign(signing_input.as_bytes());
    let jwt = format!("{signing_input}.{}", b64url_encode(&signature.to_bytes()));
    Some(format!("vapid t={jwt}, k={}", public.trim()))
}

fn encrypt_payload(payload: &[u8], p256dh: &str, auth: &str) -> Option<Vec<u8>> {
    let ua_public_bytes = b64url_decode(p256dh)?;
    let auth_secret = b64url_decode(auth)?;
    let ua_public = PublicKey::from_sec1_bytes(&ua_public_bytes).ok()?;
    let mut secret = None;
    for _ in 0..16 {
        let bytes = random_bytes(32).ok()?;
        if let Ok(key) = SecretKey::from_slice(&bytes) {
            secret = Some(key);
            break;
        }
    }
    let ephemeral = secret?;
    let as_public = ephemeral.public_key().to_encoded_point(false);
    let as_public_bytes = as_public.as_bytes();
    let shared = p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), ua_public.as_affine());
    let shared_bytes = shared.raw_secret_bytes();

    let mut ikm_info = b"WebPush: info\0".to_vec();
    ikm_info.extend_from_slice(&ua_public_bytes);
    ikm_info.extend_from_slice(as_public_bytes);
    let hk = Hkdf::<Sha256>::new(Some(&auth_secret), shared_bytes.as_slice());
    let mut ikm = [0u8; 32];
    hk.expand(&ikm_info, &mut ikm).ok()?;

    let salt = random_bytes(16).ok()?;
    let hk2 = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut cek = [0u8; 16];
    hk2.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .ok()?;
    let mut nonce = [0u8; 12];
    hk2.expand(b"Content-Encoding: nonce\0", &mut nonce).ok()?;

    let mut plaintext = payload.to_vec();
    plaintext.push(0x02);
    let cipher = Aes128Gcm::new_from_slice(&cek).ok()?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext.as_ref())
        .ok()?;

    let mut body = Vec::with_capacity(16 + 4 + 1 + 65 + ciphertext.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(65);
    body.extend_from_slice(as_public_bytes);
    body.extend_from_slice(&ciphertext);
    Some(body)
}

async fn send_one(env: &Env, endpoint: &str, p256dh: &str, auth: &str, payload: &str) -> bool {
    let Some(authorization) = vapid_header(env, endpoint) else {
        return false;
    };
    let Some(body) = encrypt_payload(payload.as_bytes(), p256dh, auth) else {
        return false;
    };
    let mut headers = Headers::new();
    let _ = headers.set("content-encoding", "aes128gcm");
    let _ = headers.set("content-type", "application/octet-stream");
    let _ = headers.set("ttl", "3600");
    let _ = headers.set("urgency", "normal");
    let _ = headers.set("authorization", &authorization);
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(js_sys::Uint8Array::from(body.as_slice()).into()));
    let request = match Request::new_with_init(endpoint, &init) {
        Ok(r) => r,
        Err(_) => return false,
    };
    match Fetch::Request(request).send().await {
        Ok(resp) => {
            let code = resp.status_code();
            code >= 200 && code < 300
        }
        Err(_) => false,
    }
}

#[derive(Deserialize)]
struct SubRow {
    id: i64,
    endpoint: String,
    p256dh: String,
    auth: String,
}

pub async fn send_to_user(env: &Env, user_id: &str, title: &str, body: &str) {
    if !config(env).enabled {
        return;
    }
    let subs: Vec<SubRow> = match all(
        env,
        "SELECT id, endpoint, p256dh, auth FROM push_subscription WHERE user_id = ?",
        &[user_id.into()],
    )
    .await
    {
        Ok(rows) => rows,
        Err(_) => return,
    };
    if subs.is_empty() {
        return;
    }
    let payload = json!({ "title": title, "body": body }).to_string();
    for sub in subs {
        if !sub.endpoint.starts_with("https://") {
            continue;
        }
        let Some(rest) = sub.endpoint.strip_prefix("https://") else {
            continue;
        };
        let host = rest.split(['/', ':']).next().unwrap_or("");
        if host.is_empty() || crate::handlers::platform::is_private_host(host) {
            continue;
        }
        let _ = send_one(env, &sub.endpoint, &sub.p256dh, &sub.auth, &payload).await;
    }
}

pub async fn drop_subscription(env: &Env, endpoint: &str) {
    let _ = run(
        env,
        "DELETE FROM push_subscription WHERE endpoint = ?",
        &[endpoint.into()],
    )
    .await;
}

pub async fn email_configured(env: &Env) -> bool {
    var(env, "EMAIL_API_KEY")
        .map(|k| !k.trim().is_empty())
        .unwrap_or(false)
        && var(env, "EMAIL_FROM")
            .map(|k| !k.trim().is_empty())
            .unwrap_or(false)
}

pub async fn send_email(env: &Env, to: &str, subject: &str, text: &str) -> bool {
    if !email_configured(env).await {
        return false;
    }
    let base = var(env, "EMAIL_API_BASE")
        .unwrap_or_else(|| "https://api.resend.com".into())
        .trim_end_matches('/')
        .to_string();
    let url = format!("{base}/emails");
    let from = var(env, "EMAIL_FROM").unwrap_or_default();
    let body = json!({ "from": from, "to": [to], "subject": subject, "text": text }).to_string();
    let mut headers = Headers::new();
    let _ = headers.set("content-type", "application/json");
    let _ = headers.set(
        "authorization",
        &format!(
            "Bearer {}",
            var(env, "EMAIL_API_KEY").unwrap_or_default().trim()
        ),
    );
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(JsValue::from_str(&body)));
    let request = match Request::new_with_init(&url, &init) {
        Ok(r) => r,
        Err(_) => return false,
    };
    match Fetch::Request(request).send().await {
        Ok(resp) => {
            let code = resp.status_code();
            code >= 200 && code < 300
        }
        Err(_) => false,
    }
}
