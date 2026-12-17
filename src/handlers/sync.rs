use serde::Deserialize;
use serde_json::json;
use worker::Env;

use crate::access::accessible_projects;
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::util::{all, first, ApiResponse, Val};
use crate::HttpReq;

/// GET /sync/rev?scopes=board:1,issue:2
/// Every requested scope answers with a counter string. A scope the caller
/// cannot read answers "0", the same as a scope that never changed.
pub async fn get_revs(env: &Env, user: &AuthUser, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let raw = req.query.get("scopes").cloned().unwrap_or_default();
    let requested: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(50)
        .map(String::from)
        .collect();

    let accessible = accessible_projects(env, user).await?;
    let mut allowed: Vec<String> = Vec::new();
    for scope in &requested {
        if !is_visible(env, user, &accessible, scope).await? {
            continue;
        }
        allowed.push(scope.clone());
    }

    let mut revs: Vec<(String, String)> = requested
        .iter()
        .map(|s| (s.clone(), "0".to_string()))
        .collect();
    if !allowed.is_empty() {
        let placeholders = vec!["?"; allowed.len()].join(", ");
        let sql = format!("SELECT scope, rev FROM revision WHERE scope IN ({placeholders})");
        let vals: Vec<Val> = allowed.iter().map(|s| Val::from(s.as_str())).collect();
        let rows: Vec<RevRow> = all(env, &sql, &vals).await?;
        for row in rows {
            if let Some(entry) = revs.iter_mut().find(|(s, _)| s == &row.scope) {
                entry.1 = row.rev.to_string();
            }
        }
    }
    let map: serde_json::Map<String, serde_json::Value> = revs
        .into_iter()
        .map(|(scope, rev)| (scope, json!(rev)))
        .collect();
    Ok(ApiResponse::ok(json!({ "revs": map })))
}

#[derive(Debug, Deserialize)]
struct RevRow {
    scope: String,
    rev: i64,
}

async fn is_visible(
    env: &Env,
    user: &AuthUser,
    accessible: &[crate::access::ProjectAccess],
    scope: &str,
) -> Result<bool, ApiError> {
    let Some((kind, rest)) = scope.split_once(':') else {
        return Ok(false);
    };
    match kind {
        "board" => {
            let Ok(project_id) = rest.parse::<i64>() else {
                return Ok(false);
            };
            Ok(accessible
                .iter()
                .any(|a| a.project.id == project_id && a.allows("work_items", "read")))
        }
        "issue" => {
            let Ok(issue_id) = rest.parse::<i64>() else {
                return Ok(false);
            };
            #[derive(Deserialize)]
            struct Row {
                project_id: i64,
            }
            let row: Option<Row> = first(
                env,
                "SELECT project_id FROM issue WHERE id = ?",
                &[issue_id.into()],
            )
            .await?;
            Ok(match row {
                Some(r) => accessible
                    .iter()
                    .any(|a| a.project.id == r.project_id && a.allows("work_items", "read")),
                None => false,
            })
        }
        "initiative" => {
            let Ok(initiative_id) = rest.parse::<i64>() else {
                return Ok(false);
            };
            #[derive(Deserialize)]
            struct Row {
                workspace_id: i64,
            }
            let row: Option<Row> = first(
                env,
                "SELECT workspace_id FROM initiative WHERE id = ?",
                &[initiative_id.into()],
            )
            .await?;
            let Some(row) = row else {
                return Ok(false);
            };
            // Any reached project in the same workspace proves access to the workspace.
            if accessible
                .iter()
                .any(|a| a.project.workspace_id == row.workspace_id)
            {
                return Ok(true);
            }
            let member =
                crate::handlers::workspaces::is_workspace_member(env, user, row.workspace_id)
                    .await?;
            Ok(member)
        }
        "inbox" => {
            let mut parts = rest.split(':');
            let Ok(project_id) = parts.next().unwrap_or("").parse::<i64>() else {
                return Ok(false);
            };
            let user_id = parts.next().unwrap_or("");
            Ok(user_id == user.id && accessible.iter().any(|a| a.project.id == project_id))
        }
        _ => Ok(false),
    }
}
