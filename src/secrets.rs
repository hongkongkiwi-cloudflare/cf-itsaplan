use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use serde_json::Value;
use sha2::{Digest, Sha256};
use worker::Env;

use crate::handlers::push::b64url_decode;
use crate::handlers::push::b64url_encode;
use crate::util::{random_bytes, var};

const PREFIX: &str = "enc:v1:";

pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_lowercase();
    lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("apikey")
        || lower.contains("api_key")
}

fn key_bytes(env: &Env) -> Option<[u8; 16]> {
    let raw = var(env, "IMPORT_ENCRYPTION_KEY")?;
    if raw.trim().is_empty() {
        return None;
    }
    let digest = Sha256::digest(raw.trim().as_bytes());
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest[..16]);
    Some(key)
}

fn encrypt_value(env: &Env, key: &[u8; 16], value: &str) -> Option<String> {
    let nonce_bytes = random_bytes(12).ok()?;
    let cipher = Aes128Gcm::new_from_slice(key).ok()?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), value.as_bytes())
        .ok()?;
    let mut combined = nonce_bytes;
    combined.extend_from_slice(&ciphertext);
    Some(format!("{PREFIX}{}", b64url_encode(&combined)))
}

fn decrypt_value(key: &[u8; 16], encoded: &str) -> Option<String> {
    let raw = encoded.strip_prefix(PREFIX)?;
    let bytes = b64url_decode(raw)?;
    if bytes.len() < 13 {
        return None;
    }
    let cipher = Aes128Gcm::new_from_slice(key).ok()?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&bytes[..12]), &bytes[12..])
        .ok()?;
    String::from_utf8(plaintext).ok()
}

fn walk_encrypt(env: &Env, key: &[u8; 16], value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (name, item) in map.iter_mut() {
                if is_sensitive_key(name) {
                    if let Some(text) = item.as_str() {
                        if !text.starts_with(PREFIX) {
                            if let Some(encrypted) = encrypt_value(env, key, text) {
                                *item = Value::String(encrypted);
                            }
                        }
                    }
                } else {
                    walk_encrypt(env, key, item);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                walk_encrypt(env, key, item);
            }
        }
        _ => {}
    }
}

fn walk_decrypt(key: &[u8; 16], value: &mut Value) {
    match value {
        Value::Object(map) => {
            for item in map.values_mut() {
                if let Some(text) = item.as_str() {
                    if let Some(plain) = decrypt_value(key, text) {
                        *item = Value::String(plain);
                        continue;
                    }
                }
                walk_decrypt(key, item);
            }
        }
        Value::Array(items) => {
            for item in items {
                walk_decrypt(key, item);
            }
        }
        _ => {}
    }
}

pub fn encrypt_config(env: &Env, config: &Value) -> Value {
    let Some(key) = key_bytes(env) else {
        return config.clone();
    };
    let mut out = config.clone();
    walk_encrypt(env, &key, &mut out);
    out
}

pub fn decrypt_config(env: &Env, config: &Value) -> Value {
    let Some(key) = key_bytes(env) else {
        return config.clone();
    };
    let mut out = config.clone();
    walk_decrypt(&key, &mut out);
    out
}
