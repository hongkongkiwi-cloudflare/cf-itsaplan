use serde::Deserialize;
use serde_json::{json, Value};
use worker::Env;

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::handlers::one_of;
use crate::util::{all, changes, first, page_limit, page_offset, parse_json, run, ApiResponse};
use crate::HttpReq;

fn require_god(user: &AuthUser) -> Result<(), ApiError> {
    if user.role == "god" {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "Only the instance owner can use this route",
        ))
    }
}

fn body_json(req: &HttpReq) -> Result<Value, ApiError> {
    if req.body.is_empty() {
        return Ok(json!({}));
    }
    parse_json(&req.body)
}

#[derive(Deserialize)]
struct UserRow {
    id: String,
    name: String,
    email: String,
    username: Option<String>,
    role: String,
    email_verified: i64,
    deactivated: i64,
    created_at: String,
}

fn user_json(row: &UserRow) -> Value {
    json!({
        "id": row.id,
        "name": row.name,
        "email": row.email,
        "username": row.username,
        "role": row.role,
        "emailVerified": row.email_verified != 0,
        "deactivated": row.deactivated != 0,
        "createdAt": row.created_at,
    })
}

const USER_COLS: &str = "id, name, email, username, role, email_verified, deactivated, created_at";

pub async fn list_users(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let query = req
        .query
        .get("query")
        .map(|q| q.trim().to_lowercase())
        .unwrap_or_default();
    let limit = page_limit(req, 50, 200);
    let offset = page_offset(req);
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let (rows, total): (Vec<UserRow>, i64) = if query.is_empty() {
        let rows: Vec<UserRow> = all(
            env,
            &format!("SELECT {USER_COLS} FROM \"user\" ORDER BY created_at, id LIMIT ? OFFSET ?"),
            &[limit.into(), offset.into()],
        )
        .await?;
        let total = first::<CountRow>(env, "SELECT COUNT(*) AS n FROM \"user\"", &[])
            .await?
            .map(|r| r.n)
            .unwrap_or(0);
        (rows, total)
    } else {
        let like = format!("%{query}%");
        let rows: Vec<UserRow> = all(
            env,
            &format!("SELECT {USER_COLS} FROM \"user\" WHERE lower(name) LIKE ? OR lower(email) LIKE ? OR lower(COALESCE(username, '')) LIKE ? ORDER BY created_at, id LIMIT ? OFFSET ?"),
            &[like.clone().into(), like.clone().into(), like.clone().into(), limit.into(), offset.into()],
        )
        .await?;
        let total = first::<CountRow>(
            env,
            "SELECT COUNT(*) AS n FROM \"user\" WHERE lower(name) LIKE ? OR lower(email) LIKE ? OR lower(COALESCE(username, '')) LIKE ?",
            &[like.clone().into(), like.clone().into(), like.into()],
        )
        .await?
        .map(|r| r.n)
        .unwrap_or(0);
        (rows, total)
    };
    let users: Vec<Value> = rows.iter().map(user_json).collect();
    Ok(ApiResponse::ok(json!({ "users": users, "total": total })))
}

pub async fn get_user(env: &Env, user: &AuthUser, id: &str) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let row: Option<UserRow> = first(
        env,
        &format!("SELECT {USER_COLS} FROM \"user\" WHERE id = ?"),
        &[id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("User"))?;
    Ok(ApiResponse::ok(user_json(&row)))
}

pub async fn update_user(
    env: &Env,
    user: &AuthUser,
    id: &str,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    let body = body_json(req)?;
    let existing: Option<UserRow> = first(
        env,
        &format!("SELECT {USER_COLS} FROM \"user\" WHERE id = ?"),
        &[id.into()],
    )
    .await?;
    let existing = existing.ok_or_else(|| ApiError::not_found("User"))?;
    let role = match body.get("role").and_then(Value::as_str) {
        Some(raw) => {
            if existing.id == user.id {
                return Err(ApiError::bad_request("You cannot change your own role"));
            }
            one_of("role", raw, &["god", "user"])?
        }
        None => existing.role.clone(),
    };
    let deactivated = match body.get("deactivated").and_then(Value::as_bool) {
        Some(v) => {
            if existing.id == user.id && v {
                return Err(ApiError::bad_request(
                    "You cannot deactivate your own account",
                ));
            }
            if v {
                1
            } else {
                0
            }
        }
        None => existing.deactivated,
    };
    let email_verified = match body.get("emailVerified").and_then(Value::as_bool) {
        Some(v) => {
            if v {
                1
            } else {
                0
            }
        }
        None => existing.email_verified,
    };
    run(
        env,
        "UPDATE \"user\" SET role = ?, deactivated = ?, email_verified = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[role.into(), deactivated.into(), email_verified.into(), id.into()],
    )
    .await?;
    if deactivated != 0 {
        run(env, "DELETE FROM session WHERE user_id = ?", &[id.into()]).await?;
    }
    let updated: UserRow = first(
        env,
        &format!("SELECT {USER_COLS} FROM \"user\" WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("User"))?;
    Ok(ApiResponse::ok(user_json(&updated)))
}

pub async fn delete_user(env: &Env, user: &AuthUser, id: &str) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    if id == user.id {
        return Err(ApiError::bad_request("You cannot delete your own account"));
    }
    let result = run(env, "DELETE FROM \"user\" WHERE id = ?", &[id.into()]).await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("User"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn stats(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    async fn count(env: &Env, table: &str) -> Result<i64, ApiError> {
        Ok(
            first::<CountRow>(env, &format!("SELECT COUNT(*) AS n FROM {table}"), &[])
                .await?
                .map(|r| r.n)
                .unwrap_or(0),
        )
    }
    Ok(ApiResponse::ok(json!({
        "users": count(env, "\"user\"").await?,
        "workspaces": count(env, "workspace").await?,
        "teams": count(env, "team").await?,
        "projects": count(env, "project").await?,
        "issues": count(env, "issue").await?,
        "documents": count(env, "document").await?,
        "agents": count(env, "agent").await?,
    })))
}

pub async fn list_roles(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    require_god(user)?;
    #[derive(Deserialize)]
    struct RoleRow {
        id: i64,
        project_id: i64,
        name: String,
        permissions: String,
        is_default: i64,
        created_at: String,
    }
    let rows: Vec<RoleRow> = all(
        env,
        "SELECT id, project_id, name, permissions, is_default, created_at FROM project_role ORDER BY id",
        &[],
    )
    .await?;
    let roles: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "projectId": r.project_id,
                "name": r.name,
                "permissions": serde_json::from_str::<Value>(&r.permissions).unwrap_or_else(|_| json!([])),
                "isDefault": r.is_default != 0,
                "createdAt": r.created_at,
            })
        })
        .collect();
    Ok(ApiResponse::ok(roles))
}
