use serde::de::DeserializeOwned;
use serde::Serialize;
use worker::wasm_bindgen::JsValue;
use worker::{Bucket, D1Database, D1PreparedStatement, D1Result, Env};

use crate::error::ApiError;

/// A SQL bind value. D1 passes values as JavaScript values; everything is
/// converted once in `prep`.
#[derive(Debug, Clone)]
pub enum Val {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Bool(bool),
}

impl From<&str> for Val {
    fn from(v: &str) -> Self {
        Val::Text(v.to_string())
    }
}

impl From<String> for Val {
    fn from(v: String) -> Self {
        Val::Text(v)
    }
}

impl From<&String> for Val {
    fn from(v: &String) -> Self {
        Val::Text(v.clone())
    }
}

impl From<i64> for Val {
    fn from(v: i64) -> Self {
        Val::Int(v)
    }
}

impl From<i32> for Val {
    fn from(v: i32) -> Self {
        Val::Int(v as i64)
    }
}

impl From<f64> for Val {
    fn from(v: f64) -> Self {
        Val::Real(v)
    }
}

impl From<bool> for Val {
    fn from(v: bool) -> Self {
        Val::Bool(v)
    }
}

impl<T: Into<Val>> From<Option<T>> for Val {
    fn from(v: Option<T>) -> Self {
        match v {
            Some(inner) => inner.into(),
            None => Val::Null,
        }
    }
}

fn to_js(v: &Val) -> JsValue {
    match v {
        Val::Null => JsValue::NULL,
        Val::Int(i) => JsValue::from_f64(*i as f64),
        Val::Real(f) => JsValue::from_f64(*f),
        Val::Text(s) => JsValue::from_str(s),
        Val::Bool(b) => JsValue::from_bool(*b),
    }
}

pub fn db(env: &Env) -> Result<D1Database, ApiError> {
    env.d1("DB")
        .map_err(|e| ApiError::internal(format!("D1 binding: {e}")))
}

pub fn bucket(env: &Env) -> Result<Bucket, ApiError> {
    env.bucket("BUCKET")
        .map_err(|e| ApiError::internal(format!("R2 binding: {e}")))
}

pub fn var(env: &Env, key: &str) -> Option<String> {
    env.var(key).ok().map(|v| v.to_string())
}

pub fn prep(db: &D1Database, sql: &str, vals: &[Val]) -> Result<D1PreparedStatement, ApiError> {
    let stmt = db.prepare(sql);
    if vals.is_empty() {
        return Ok(stmt);
    }
    let js: Vec<JsValue> = vals.iter().map(to_js).collect();
    stmt.bind(&js)
        .map_err(|e| ApiError::internal(format!("D1 bind: {e}")))
}

fn map_err(err: worker::Error) -> ApiError {
    let msg = err.to_string();
    if msg.contains("UNIQUE constraint failed") {
        return ApiError::conflict("A record with the same unique value already exists");
    }
    if msg.contains("FOREIGN KEY constraint failed") {
        return ApiError::conflict("The row is still referenced by another record");
    }
    ApiError::internal(format!("D1 query: {msg}"))
}

pub async fn first<T: DeserializeOwned>(
    env: &Env,
    sql: &str,
    vals: &[Val],
) -> Result<Option<T>, ApiError> {
    let db = db(env)?;
    let stmt = prep(&db, sql, vals)?;
    stmt.first::<T>(None).await.map_err(map_err)
}

pub async fn all<T: DeserializeOwned>(
    env: &Env,
    sql: &str,
    vals: &[Val],
) -> Result<Vec<T>, ApiError> {
    let db = db(env)?;
    let stmt = prep(&db, sql, vals)?;
    let result = stmt.all().await.map_err(map_err)?;
    result.results::<T>().map_err(map_err)
}

pub async fn run(env: &Env, sql: &str, vals: &[Val]) -> Result<D1Result, ApiError> {
    let db = db(env)?;
    let stmt = prep(&db, sql, vals)?;
    stmt.run().await.map_err(map_err)
}

/// Runs an INSERT and returns the new rowid.
pub async fn insert(env: &Env, sql: &str, vals: &[Val]) -> Result<i64, ApiError> {
    let result = run(env, sql, vals).await?;
    result
        .meta()
        .ok()
        .flatten()
        .and_then(|m| m.last_row_id)
        .ok_or_else(|| ApiError::internal("INSERT returned no last_row_id"))
}

pub fn changes(result: &D1Result) -> usize {
    result
        .meta()
        .ok()
        .flatten()
        .and_then(|m| m.changes)
        .unwrap_or(0)
}

pub async fn batch(env: &Env, stmts: Vec<D1PreparedStatement>) -> Result<Vec<D1Result>, ApiError> {
    let db = db(env)?;
    db.batch(stmts).await.map_err(map_err)
}

pub fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|_| ApiError::bad_request("Invalid JSON body"))
}

#[derive(Debug)]
pub struct ApiResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl ApiResponse {
    pub fn json<T: Serialize>(status: u16, value: &T) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body,
        }
    }

    pub fn ok<T: Serialize>(value: T) -> Self {
        Self::json(200, &value)
    }

    pub fn created<T: Serialize>(value: T) -> Self {
        Self::json(201, &value)
    }

    pub fn no_content() -> Self {
        Self {
            status: 204,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn bytes(status: u16, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), content_type.into())],
            body,
        }
    }

    pub fn text(status: u16, content_type: &str, text: &str) -> Self {
        Self::bytes(status, content_type, text.as_bytes().to_vec())
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

pub fn parse_id(raw: &str, what: &str) -> Result<i64, ApiError> {
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| ApiError::bad_request(format!("Invalid {what} id")))
}

pub fn query_i64(req: &crate::HttpReq, name: &str) -> Result<Option<i64>, ApiError> {
    match req.query.get(name) {
        None => Ok(None),
        Some(v) if v.is_empty() => Ok(None),
        Some(v) => v.parse::<i64>().map(Some).map_err(|_| {
            ApiError::bad_request(format!("Query parameter {name} must be an integer"))
        }),
    }
}

pub fn query_bool(req: &crate::HttpReq, name: &str) -> bool {
    matches!(
        req.query.get(name).map(String::as_str),
        Some("true") | Some("1")
    )
}

pub fn page_limit(req: &crate::HttpReq, default: i64, max: i64) -> i64 {
    req.query
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .map(|v| v.clamp(1, max))
        .unwrap_or(default)
}

pub fn page_offset(req: &crate::HttpReq) -> i64 {
    req.query
        .get("offset")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v >= 0)
        .unwrap_or(0)
}

pub fn require_text(field: &str, raw: &str, min: usize, max: usize) -> Result<String, ApiError> {
    let value = raw.trim();
    if value.chars().count() < min {
        return Err(ApiError::bad_request(format!(
            "\"{field}\" must be at least {min} characters"
        )));
    }
    if value.chars().count() > max {
        return Err(ApiError::bad_request(format!(
            "\"{field}\" must be at most {max} characters"
        )));
    }
    Ok(value.to_string())
}

pub fn require_optional_text(
    field: &str,
    raw: &Option<String>,
    max: usize,
) -> Result<Option<String>, ApiError> {
    match raw {
        None => Ok(None),
        Some(v) => {
            if v.chars().count() > max {
                return Err(ApiError::bad_request(format!(
                    "\"{field}\" must be at most {max} characters"
                )));
            }
            Ok(Some(v.clone()))
        }
    }
}

pub fn normalize_email(raw: &str) -> Result<String, ApiError> {
    let email = raw.trim().to_lowercase();
    let valid = email.len() <= 254
        && email.contains('@')
        && !email.starts_with('@')
        && !email.ends_with('@')
        && !email.contains(char::is_whitespace);
    if !valid {
        return Err(ApiError::bad_request("A valid email address is required"));
    }
    Ok(email)
}

pub fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("workspace");
    }
    if out.len() > 40 {
        out.truncate(40);
        while out.ends_with('-') {
            out.pop();
        }
    }
    out
}

pub fn random_bytes(len: usize) -> Result<Vec<u8>, ApiError> {
    let mut buf = vec![0u8; len];
    getrandom::getrandom(&mut buf).map_err(|_| ApiError::internal("random source failed"))?;
    Ok(buf)
}

pub fn new_token(bytes: usize) -> Result<String, ApiError> {
    Ok(hex::encode(random_bytes(bytes)?))
}

pub fn new_id(prefix: &str) -> Result<String, ApiError> {
    let bytes = random_bytes(10)?;
    Ok(format!("{prefix}_{}", hex::encode(bytes)))
}
