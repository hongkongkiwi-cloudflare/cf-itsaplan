use serde::Deserialize;
use serde_json::{json, Value};
use worker::Env;

use crate::access::{
    accessible_projects, project_access_by_id, team_by_id, team_role, workspace_role,
    ProjectAccess, DEFAULT_ROLE_PERMISSIONS,
};
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::handlers::{bump_scope, find_user_by_email, find_user_by_id, one_of, UserLookupRow};
use crate::util::{
    all, first, insert, parse_json, require_optional_text, require_text, run, ApiResponse, Val,
};
use crate::HttpReq;

pub fn project_dto(access: &ProjectAccess) -> serde_json::Value {
    let mut permissions: Vec<String> = access.permissions.iter().cloned().collect();
    permissions.sort();
    json!({
        "id": access.project.id,
        "teamId": access.project.team_id,
        "workspaceId": access.project.workspace_id,
        "workspaceSlug": access.project.workspace_slug,
        "workspaceName": access.project.workspace_name,
        "teamName": access.project.team_name,
        "teamSlug": access.project.team_slug,
        "key": access.project.key,
        "pathKey": access.path_key(),
        "name": access.project.name,
        "description": access.project.description,
        "archivedAt": access.project.archived_at,
        "createdAt": access.project.created_at,
        "mcpEnabled": access.project.mcp_enabled != 0,
        "cyclesEnabled": access.project.cycles_enabled != 0,
        "initiativesEnabled": access.project.initiatives_enabled != 0,
        "subtasksEnabled": access.project.subtasks_enabled != 0,
        "myAccess": {
            "owner": access.is_owner,
            "readOnly": access.read_only,
            "permissions": permissions,
        },
    })
}

pub async fn list_projects(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    let accessible = accessible_projects(env, user).await?;
    let items: Vec<serde_json::Value> = accessible.iter().map(project_dto).collect();
    Ok(ApiResponse::ok(items))
}

pub async fn get_project(access: &ProjectAccess, env: &Env) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let project_id = access.project.id;

    #[derive(Deserialize)]
    struct ColumnRow {
        id: i64,
        name: String,
        position: f64,
        state_type: String,
        wip_limit: Option<i64>,
    }
    let columns: Vec<ColumnRow> = all(
        env,
        "SELECT id, name, position, state_type, wip_limit FROM \"column\" WHERE project_id = ? ORDER BY position, id",
        &[project_id.into()],
    )
    .await?;
    let columns: Vec<_> = columns
        .into_iter()
        .map(|c| {
            json!({
                "id": c.id,
                "name": c.name,
                "position": c.position,
                "stateType": c.state_type,
                "wipLimit": c.wip_limit,
            })
        })
        .collect();

    #[derive(Deserialize)]
    struct TypeRow {
        id: i64,
        name: String,
        icon: String,
        color: String,
        position: f64,
    }
    let types: Vec<TypeRow> = all(
        env,
        "SELECT id, name, icon, color, position FROM issue_type WHERE project_id = ? ORDER BY position, id",
        &[project_id.into()],
    )
    .await?;
    let issue_types: Vec<_> = types
        .into_iter()
        .map(|t| {
            json!({
                "id": t.id,
                "name": t.name,
                "icon": t.icon,
                "color": t.color,
                "position": t.position,
            })
        })
        .collect();

    #[derive(Deserialize)]
    struct LabelRow {
        id: i64,
        name: String,
        color: String,
        position: f64,
    }
    let labels: Vec<LabelRow> = all(
        env,
        "SELECT id, name, color, position FROM label WHERE project_id = ? ORDER BY position, id",
        &[project_id.into()],
    )
    .await?;
    let labels: Vec<_> = labels
        .into_iter()
        .map(|l| {
            json!({
                "id": l.id,
                "name": l.name,
                "color": l.color,
                "position": l.position,
            })
        })
        .collect();

    let members = project_members_json(env, project_id).await?;

    #[derive(Deserialize)]
    struct RoleRow {
        id: i64,
        name: String,
        permissions: String,
        is_default: i64,
    }
    let roles: Vec<RoleRow> = all(
        env,
        "SELECT id, name, permissions, is_default FROM project_role WHERE project_id = ? ORDER BY id",
        &[project_id.into()],
    )
    .await?;
    let roles: Vec<_> = roles
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "permissions": serde_json::from_str::<Vec<String>>(&r.permissions).unwrap_or_default(),
                "isDefault": r.is_default != 0,
            })
        })
        .collect();

    #[derive(Deserialize)]
    struct CycleRow {
        id: i64,
        name: String,
        number: i64,
        starts_at: Option<String>,
        ends_at: Option<String>,
    }
    let cycles: Vec<CycleRow> = all(
        env,
        "SELECT id, name, number, starts_at, ends_at FROM cycle WHERE project_id = ? ORDER BY number DESC",
        &[project_id.into()],
    )
    .await?;
    let cycles: Vec<_> = cycles
        .into_iter()
        .map(|c| {
            json!({
                "id": c.id,
                "name": c.name,
                "number": c.number,
                "startsAt": c.starts_at,
                "endsAt": c.ends_at,
            })
        })
        .collect();

    Ok(ApiResponse::ok(json!({
        "project": project_dto(access),
        "columns": columns,
        "issueTypes": issue_types,
        "labels": labels,
        "members": members,
        "roles": roles,
        "cycles": cycles,
    })))
}

#[derive(Debug, Deserialize)]
struct CreateProjectBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    description: String,
}

pub async fn create_project(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let team = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let member_role = team_role(env, user, team_id).await?;
    let manager_role = workspace_role(env, user, team.workspace_id).await?;
    let allowed =
        matches!(member_role.as_deref(), Some("owner") | Some("manager")) || manager_role.is_some();
    if !allowed {
        return Err(ApiError::forbidden(
            "Only team owners and managers can create projects",
        ));
    }
    let body: CreateProjectBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 120)?;
    let key = require_text("key", &body.key, 2, 10)?.to_uppercase();
    if !key.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(ApiError::bad_request(
            "\"key\" may contain only letters and digits",
        ));
    }
    let description =
        require_optional_text("description", &Some(body.description), 10_000)?.unwrap_or_default();

    #[derive(Deserialize)]
    struct IdRow {
        id: i64,
    }
    let exists: Option<IdRow> = first(
        env,
        "SELECT id FROM project WHERE team_id = ? AND key = ?",
        &[team_id.into(), key.clone().into()],
    )
    .await?;
    if exists.is_some() {
        return Err(ApiError::conflict(
            "The team already has a project with this key",
        ));
    }

    let project_id = insert(
        env,
        "INSERT INTO project (team_id, key, name, description) VALUES (?, ?, ?, ?)",
        &[
            team_id.into(),
            key.clone().into(),
            name.clone().into(),
            description.into(),
        ],
    )
    .await?;

    let default_permissions =
        serde_json::to_string(&DEFAULT_ROLE_PERMISSIONS).unwrap_or_else(|_| "[]".into());
    run(
        env,
        "INSERT INTO project_role (project_id, name, permissions, is_default) VALUES (?, 'Member', ?, 1)",
        &[project_id.into(), default_permissions.into()],
    )
    .await?;
    run(
        env,
        "INSERT OR IGNORE INTO project_member (project_id, user_id, role) VALUES (?, ?, 'owner')",
        &[project_id.into(), user.id.clone().into()],
    )
    .await?;
    for (idx, (col_name, state_type)) in [
        ("Backlog", "backlog"),
        ("Todo", "unstarted"),
        ("In Progress", "started"),
        ("Done", "completed"),
        ("Canceled", "canceled"),
    ]
    .iter()
    .enumerate()
    {
        run(
            env,
            "INSERT INTO \"column\" (project_id, name, position, state_type) VALUES (?, ?, ?, ?)",
            &[
                project_id.into(),
                (*col_name).into(),
                ((idx as f64) * 1000.0).into(),
                (*state_type).into(),
            ],
        )
        .await?;
    }
    for (idx, (type_name, color)) in [
        ("Task", "#3b82f6"),
        ("Bug", "#ef4444"),
        ("Feature", "#8b5cf6"),
    ]
    .iter()
    .enumerate()
    {
        run(
            env,
            "INSERT INTO issue_type (project_id, name, color, position) VALUES (?, ?, ?, ?)",
            &[
                project_id.into(),
                (*type_name).into(),
                (*color).into(),
                ((idx as f64) * 1000.0).into(),
            ],
        )
        .await?;
    }

    let access = project_access_by_id(env, user, project_id).await?;
    Ok(ApiResponse::created(json!({
        "project": project_dto(&access),
        "pathKey": access.path_key(),
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateProjectBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

pub async fn update_project(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("project_settings", "edit")?;
    access.ensure_writable()?;
    let body: UpdateProjectBody = parse_json(&req.body)?;
    let name = match body.name {
        Some(v) => require_text("name", &v, 1, 120)?,
        None => access.project.name.clone(),
    };
    let description = match body.description {
        Some(v) => require_optional_text("description", &Some(v), 10_000)?.unwrap_or_default(),
        None => access.project.description.clone(),
    };
    run(
        env,
        "UPDATE project SET name = ?, description = ? WHERE id = ?",
        &[
            name.clone().into(),
            description.clone().into(),
            access.project.id.into(),
        ],
    )
    .await?;
    bump_scope(
        env,
        &format!("board:{}", access.project.id),
        access.project.id,
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "id": access.project.id,
        "key": access.project.key,
        "name": name,
        "description": description,
        "pathKey": access.path_key(),
    })))
}

pub async fn delete_project(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    if !access.is_owner {
        return Err(ApiError::forbidden("Only a project owner can delete it"));
    }
    run(
        env,
        "DELETE FROM project WHERE id = ?",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn set_project_archived(
    env: &Env,
    access: &ProjectAccess,
    archived: bool,
) -> Result<ApiResponse, ApiError> {
    if !access.is_owner {
        return Err(ApiError::forbidden(
            "Only a project owner can archive or restore it",
        ));
    }
    let sql = if archived {
        "UPDATE project SET archived_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?"
    } else {
        "UPDATE project SET archived_at = NULL WHERE id = ?"
    };
    run(env, sql, &[access.project.id.into()]).await?;
    bump_scope(
        env,
        &format!("board:{}", access.project.id),
        access.project.id,
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "id": access.project.id,
        "archived": archived,
    })))
}

// --- Columns ---------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateColumnBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    state_type: Option<String>,
    #[serde(default)]
    position: Option<f64>,
    #[serde(default)]
    wip_limit: Option<i64>,
}

pub async fn create_column(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("columns", "edit")?;
    access.ensure_writable()?;
    let body: CreateColumnBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 80)?;
    let state_type = one_of(
        "stateType",
        body.state_type.as_deref().unwrap_or("unstarted"),
        &["backlog", "unstarted", "started", "completed", "canceled"],
    )?;
    #[derive(Deserialize)]
    struct MaxRow {
        max_pos: Option<f64>,
    }
    let position = match body.position {
        Some(p) => p,
        None => {
            first::<MaxRow>(
                env,
                "SELECT MAX(position) AS max_pos FROM \"column\" WHERE project_id = ?",
                &[access.project.id.into()],
            )
            .await?
            .and_then(|r| r.max_pos)
            .unwrap_or(0.0)
                + 1000.0
        }
    };
    let id = insert(
        env,
        "INSERT INTO \"column\" (project_id, name, position, state_type, wip_limit) VALUES (?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            name.clone().into(),
            position.into(),
            state_type.clone().into(),
            Val::from(body.wip_limit),
        ],
    )
    .await?;
    bump_scope(
        env,
        &format!("board:{}", access.project.id),
        access.project.id,
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "position": position,
        "stateType": state_type,
        "wipLimit": body.wip_limit,
    })))
}

async fn column_project_id(env: &Env, column_id: i64) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT project_id FROM \"column\" WHERE id = ?",
        &[column_id.into()],
    )
    .await?;
    row.map(|r| r.project_id)
        .ok_or_else(|| ApiError::not_found("Column"))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateColumnBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    state_type: Option<String>,
    #[serde(default)]
    position: Option<f64>,
    #[serde(default)]
    wip_limit: Option<i64>,
}

pub async fn update_column(
    env: &Env,
    user: &AuthUser,
    column_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let project_id = column_project_id(env, column_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("columns", "edit")?;
    access.ensure_writable()?;

    #[derive(Deserialize)]
    struct Row {
        name: String,
        state_type: String,
        position: f64,
        wip_limit: Option<i64>,
    }
    let current: Option<Row> = first(
        env,
        "SELECT name, state_type, position, wip_limit FROM \"column\" WHERE id = ?",
        &[column_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Column"))?;
    let body: UpdateColumnBody = parse_json(&req.body)?;
    let name = match body.name {
        Some(v) => require_text("name", &v, 1, 80)?,
        None => current.name,
    };
    let state_type = match body.state_type {
        Some(v) => one_of(
            "stateType",
            &v,
            &["backlog", "unstarted", "started", "completed", "canceled"],
        )?,
        None => current.state_type,
    };
    let position = body.position.unwrap_or(current.position);
    let wip_limit = match body.wip_limit {
        Some(v) => Some(v),
        None => current.wip_limit,
    };
    if let Some(limit) = wip_limit {
        if limit < 1 {
            return Err(ApiError::bad_request("\"wipLimit\" must be at least 1"));
        }
    }
    run(
        env,
        "UPDATE \"column\" SET name = ?, state_type = ?, position = ?, wip_limit = ? WHERE id = ?",
        &[
            name.clone().into(),
            state_type.clone().into(),
            position.into(),
            Val::from(wip_limit),
            column_id.into(),
        ],
    )
    .await?;
    bump_scope(env, &format!("board:{}", project_id), project_id).await?;
    Ok(ApiResponse::ok(json!({
        "id": column_id,
        "name": name,
        "stateType": state_type,
        "position": position,
        "wipLimit": wip_limit,
    })))
}

pub async fn delete_column(
    env: &Env,
    user: &AuthUser,
    column_id: i64,
) -> Result<ApiResponse, ApiError> {
    let project_id = column_project_id(env, column_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("columns", "edit")?;
    access.ensure_writable()?;
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let columns = first::<CountRow>(
        env,
        "SELECT COUNT(*) AS n FROM \"column\" WHERE project_id = ?",
        &[project_id.into()],
    )
    .await?
    .map(|r| r.n)
    .unwrap_or(0);
    if columns <= 1 {
        return Err(ApiError::conflict("A project needs at least one column"));
    }
    let issues = first::<CountRow>(
        env,
        "SELECT COUNT(*) AS n FROM issue WHERE column_id = ?",
        &[column_id.into()],
    )
    .await?
    .map(|r| r.n)
    .unwrap_or(0);
    if issues > 0 {
        return Err(ApiError::conflict(
            "Move or delete the column's issues first",
        ));
    }
    run(
        env,
        "DELETE FROM \"column\" WHERE id = ?",
        &[column_id.into()],
    )
    .await?;
    bump_scope(env, &format!("board:{}", project_id), project_id).await?;
    Ok(ApiResponse::no_content())
}

// --- Issue types -----------------------------------------------------------

pub async fn list_issue_types(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("issue_types", "read")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        icon: String,
        color: String,
        position: f64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, name, icon, color, position FROM issue_type WHERE project_id = ? ORDER BY position, id",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "name": r.name,
                    "icon": r.icon,
                    "color": r.color,
                    "position": r.position,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

#[derive(Debug, Deserialize)]
struct CreateIssueTypeBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    color: Option<String>,
}

pub async fn create_issue_type(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("issue_types", "edit")?;
    access.ensure_writable()?;
    let body: CreateIssueTypeBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 60)?;
    let icon = body.icon.unwrap_or_else(|| "circle".into());
    let color = body.color.unwrap_or_else(|| "#6b7280".into());
    #[derive(Deserialize)]
    struct MaxRow {
        max_pos: Option<f64>,
    }
    let position = first::<MaxRow>(
        env,
        "SELECT MAX(position) AS max_pos FROM issue_type WHERE project_id = ?",
        &[access.project.id.into()],
    )
    .await?
    .and_then(|r| r.max_pos)
    .unwrap_or(0.0)
        + 1000.0;
    let id = insert(
        env,
        "INSERT INTO issue_type (project_id, name, icon, color, position) VALUES (?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            name.clone().into(),
            icon.clone().into(),
            color.clone().into(),
            position.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "icon": icon,
        "color": color,
        "position": position,
    })))
}

async fn issue_type_project_id(env: &Env, id: i64) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT project_id FROM issue_type WHERE id = ?",
        &[id.into()],
    )
    .await?;
    row.map(|r| r.project_id)
        .ok_or_else(|| ApiError::not_found("Issue type"))
}

#[derive(Debug, Deserialize)]
struct UpdateIssueTypeBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    color: Option<String>,
}

pub async fn update_issue_type(
    env: &Env,
    user: &AuthUser,
    type_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let project_id = issue_type_project_id(env, type_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("issue_types", "edit")?;
    access.ensure_writable()?;
    #[derive(Deserialize)]
    struct Row {
        name: String,
        icon: String,
        color: String,
    }
    let current: Option<Row> = first(
        env,
        "SELECT name, icon, color FROM issue_type WHERE id = ?",
        &[type_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Issue type"))?;
    let body: UpdateIssueTypeBody = parse_json(&req.body)?;
    let name = match body.name {
        Some(v) => require_text("name", &v, 1, 60)?,
        None => current.name,
    };
    let icon = body.icon.unwrap_or(current.icon);
    let color = body.color.unwrap_or(current.color);
    run(
        env,
        "UPDATE issue_type SET name = ?, icon = ?, color = ? WHERE id = ?",
        &[
            name.clone().into(),
            icon.clone().into(),
            color.clone().into(),
            type_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "id": type_id,
        "name": name,
        "icon": icon,
        "color": color,
    })))
}

pub async fn delete_issue_type(
    env: &Env,
    user: &AuthUser,
    type_id: i64,
) -> Result<ApiResponse, ApiError> {
    let project_id = issue_type_project_id(env, type_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("issue_types", "edit")?;
    access.ensure_writable()?;
    run(
        env,
        "DELETE FROM issue_type WHERE id = ?",
        &[type_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

// --- Labels ----------------------------------------------------------------

pub async fn list_labels(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("labels", "read")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        color: String,
        position: f64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, name, color, position FROM label WHERE project_id = ? ORDER BY position, id",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "name": r.name,
                    "color": r.color,
                    "position": r.position,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

#[derive(Debug, Deserialize)]
struct CreateLabelBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    color: Option<String>,
}

pub async fn create_label(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("labels", "edit")?;
    access.ensure_writable()?;
    let body: CreateLabelBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 60)?;
    let color = body.color.unwrap_or_else(|| "#6b7280".into());
    #[derive(Deserialize)]
    struct MaxRow {
        max_pos: Option<f64>,
    }
    let position = first::<MaxRow>(
        env,
        "SELECT MAX(position) AS max_pos FROM label WHERE project_id = ?",
        &[access.project.id.into()],
    )
    .await?
    .and_then(|r| r.max_pos)
    .unwrap_or(0.0)
        + 1000.0;
    let id = insert(
        env,
        "INSERT INTO label (project_id, name, color, position) VALUES (?, ?, ?, ?)",
        &[
            access.project.id.into(),
            name.clone().into(),
            color.clone().into(),
            position.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "color": color,
        "position": position,
    })))
}

async fn label_project_id(env: &Env, id: i64) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT project_id FROM label WHERE id = ?",
        &[id.into()],
    )
    .await?;
    row.map(|r| r.project_id)
        .ok_or_else(|| ApiError::not_found("Label"))
}

#[derive(Debug, Deserialize)]
struct UpdateLabelBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    color: Option<String>,
}

pub async fn update_label(
    env: &Env,
    user: &AuthUser,
    label_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let project_id = label_project_id(env, label_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("labels", "edit")?;
    access.ensure_writable()?;
    #[derive(Deserialize)]
    struct Row {
        name: String,
        color: String,
    }
    let current: Option<Row> = first(
        env,
        "SELECT name, color FROM label WHERE id = ?",
        &[label_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Label"))?;
    let body: UpdateLabelBody = parse_json(&req.body)?;
    let name = match body.name {
        Some(v) => require_text("name", &v, 1, 60)?,
        None => current.name,
    };
    let color = body.color.unwrap_or(current.color);
    run(
        env,
        "UPDATE label SET name = ?, color = ? WHERE id = ?",
        &[name.clone().into(), color.clone().into(), label_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "id": label_id,
        "name": name,
        "color": color,
    })))
}

pub async fn delete_label(
    env: &Env,
    user: &AuthUser,
    label_id: i64,
) -> Result<ApiResponse, ApiError> {
    let project_id = label_project_id(env, label_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("labels", "edit")?;
    access.ensure_writable()?;
    run(env, "DELETE FROM label WHERE id = ?", &[label_id.into()]).await?;
    Ok(ApiResponse::no_content())
}

// --- Members ---------------------------------------------------------------

async fn project_members_json(
    env: &Env,
    project_id: i64,
) -> Result<Vec<serde_json::Value>, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        user_id: String,
        name: String,
        email: String,
        username: Option<String>,
        image: Option<String>,
        role: String,
        role_id: Option<i64>,
        role_name: Option<String>,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT pm.user_id, u.name, u.email, u.username, u.image, pm.role, pm.role_id, pr.name AS role_name, pm.created_at FROM project_member pm JOIN \"user\" u ON u.id = pm.user_id LEFT JOIN project_role pr ON pr.id = pm.role_id WHERE pm.project_id = ? ORDER BY pm.created_at",
        &[project_id.into()],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            json!({
                "userId": r.user_id,
                "name": r.name,
                "email": r.email,
                "username": r.username,
                "image": r.image,
                "role": r.role,
                "roleId": r.role_id,
                "roleName": r.role_name,
                "createdAt": r.created_at,
            })
        })
        .collect())
}

pub async fn list_project_members(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("members_manage", "read")?;
    Ok(ApiResponse::ok(
        project_members_json(env, access.project.id).await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddMemberBody {
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    role_id: Option<i64>,
}

pub async fn add_project_member(
    env: &Env,
    _user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("members_manage", "create")?;
    access.ensure_writable()?;
    let body: AddMemberBody = parse_json(&req.body)?;
    let target: Option<UserLookupRow> = match (&body.user_id, &body.email) {
        (Some(id), _) if !id.trim().is_empty() => find_user_by_id(env, id.trim()).await?,
        (_, Some(email)) if !email.trim().is_empty() => {
            find_user_by_email(env, email.trim()).await?
        }
        _ => return Err(ApiError::bad_request("userId or email is required")),
    };
    let target = target.ok_or_else(|| ApiError::not_found("User"))?;
    let role = one_of(
        "role",
        body.role.as_deref().unwrap_or("member"),
        &["owner", "member"],
    )?;
    if role == "owner" && !access.is_owner {
        return Err(ApiError::forbidden("Only an owner can add another owner"));
    }
    if let Some(role_id) = body.role_id {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
        let row: Option<IdRow> = first(
            env,
            "SELECT id FROM project_role WHERE id = ? AND project_id = ?",
            &[role_id.into(), access.project.id.into()],
        )
        .await?;
        if row.is_none() {
            return Err(ApiError::bad_request(
                "That role does not belong to this project",
            ));
        }
    }
    // A direct member must belong to the team that owns the project.
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let in_team = first::<CountRow>(
        env,
        "SELECT COUNT(*) AS n FROM team_member WHERE team_id = ? AND user_id = ?",
        &[access.project.team_id.into(), target.id.clone().into()],
    )
    .await?
    .map(|r| r.n)
    .unwrap_or(0);
    if in_team == 0 {
        return Err(ApiError::bad_request(
            "Add the person to the team first, or send an invite",
        ));
    }
    run(
        env,
        "INSERT INTO project_member (project_id, user_id, role, role_id) VALUES (?, ?, ?, ?)",
        &[
            access.project.id.into(),
            target.id.clone().into(),
            role.clone().into(),
            Val::from(body.role_id),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "userId": target.id,
        "name": target.name,
        "email": target.email,
        "role": role,
        "roleId": body.role_id,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateMemberBody {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    role_id: Option<i64>,
}

pub async fn update_project_member(
    env: &Env,
    _user: &AuthUser,
    access: &ProjectAccess,
    target_user_id: &str,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("members_manage", "edit")?;
    access.ensure_writable()?;
    let body: UpdateMemberBody = parse_json(&req.body)?;
    #[derive(Deserialize)]
    struct Row {
        role: String,
        role_id: Option<i64>,
    }
    let current: Option<Row> = first(
        env,
        "SELECT role, role_id FROM project_member WHERE project_id = ? AND user_id = ?",
        &[access.project.id.into(), target_user_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Project member"))?;
    let new_role = match body.role {
        Some(v) => one_of("role", &v, &["owner", "member"])?,
        None => current.role.clone(),
    };
    if (new_role == "owner" || current.role == "owner") && !access.is_owner {
        return Err(ApiError::forbidden(
            "Only an owner can change owner membership",
        ));
    }
    if current.role == "owner" && new_role != "owner" {
        #[derive(Deserialize)]
        struct CountRow {
            n: i64,
        }
        let owners = first::<CountRow>(
            env,
            "SELECT COUNT(*) AS n FROM project_member WHERE project_id = ? AND role = 'owner'",
            &[access.project.id.into()],
        )
        .await?
        .map(|r| r.n)
        .unwrap_or(0);
        if owners <= 1 {
            return Err(ApiError::bad_request("A project needs at least one owner"));
        }
    }
    let new_role_id = match body.role_id {
        Some(v) => Some(v),
        None => current.role_id,
    };
    if let Some(role_id) = new_role_id {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
        let row: Option<IdRow> = first(
            env,
            "SELECT id FROM project_role WHERE id = ? AND project_id = ?",
            &[role_id.into(), access.project.id.into()],
        )
        .await?;
        if row.is_none() {
            return Err(ApiError::bad_request(
                "That role does not belong to this project",
            ));
        }
    }
    run(
        env,
        "UPDATE project_member SET role = ?, role_id = ? WHERE project_id = ? AND user_id = ?",
        &[
            new_role.clone().into(),
            Val::from(new_role_id),
            access.project.id.into(),
            target_user_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "userId": target_user_id,
        "role": new_role,
        "roleId": new_role_id,
    })))
}

pub async fn remove_project_member(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    target_user_id: &str,
) -> Result<ApiResponse, ApiError> {
    access.require("members_manage", "delete")?;
    access.ensure_writable()?;
    if target_user_id != user.id && !access.is_owner {
        return Err(ApiError::forbidden(
            "Only an owner can remove another member",
        ));
    }
    #[derive(Deserialize)]
    struct Row {
        role: String,
    }
    let current: Option<Row> = first(
        env,
        "SELECT role FROM project_member WHERE project_id = ? AND user_id = ?",
        &[access.project.id.into(), target_user_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Project member"))?;
    if current.role == "owner" {
        #[derive(Deserialize)]
        struct CountRow {
            n: i64,
        }
        let owners = first::<CountRow>(
            env,
            "SELECT COUNT(*) AS n FROM project_member WHERE project_id = ? AND role = 'owner'",
            &[access.project.id.into()],
        )
        .await?
        .map(|r| r.n)
        .unwrap_or(0);
        if owners <= 1 {
            return Err(ApiError::bad_request("A project needs at least one owner"));
        }
    }
    run(
        env,
        "DELETE FROM project_member WHERE project_id = ? AND user_id = ?",
        &[access.project.id.into(), target_user_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

// --- Roles -----------------------------------------------------------------

pub async fn list_roles(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("roles", "read")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        permissions: String,
        is_default: i64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, name, permissions, is_default FROM project_role WHERE project_id = ? ORDER BY id",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| json!({
                "id": r.id,
                "name": r.name,
                "permissions": serde_json::from_str::<Vec<String>>(&r.permissions).unwrap_or_default(),
                "isDefault": r.is_default != 0,
            }))
            .collect::<Vec<_>>(),
    ))
}

#[derive(Debug, Deserialize)]
struct RoleBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    permissions: Vec<String>,
}

pub async fn create_role(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("roles", "edit")?;
    access.ensure_writable()?;
    let body: RoleBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 60)?;
    let permissions = serde_json::to_string(&body.permissions).unwrap_or_else(|_| "[]".into());
    let id = insert(
        env,
        "INSERT INTO project_role (project_id, name, permissions) VALUES (?, ?, ?)",
        &[
            access.project.id.into(),
            name.clone().into(),
            permissions.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "permissions": body.permissions,
        "isDefault": false,
    })))
}

async fn role_project_id(env: &Env, role_id: i64) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct SimpleRow {
        project_id: i64,
    }
    let row: Option<SimpleRow> = first(
        env,
        "SELECT project_id FROM project_role WHERE id = ?",
        &[role_id.into()],
    )
    .await?;
    row.map(|r| r.project_id)
        .ok_or_else(|| ApiError::not_found("Role"))
}

pub async fn update_role(
    env: &Env,
    user: &AuthUser,
    role_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let project_id = role_project_id(env, role_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("roles", "edit")?;
    access.ensure_writable()?;
    #[derive(Deserialize)]
    struct Row {
        name: String,
        permissions: String,
        is_default: i64,
    }
    let current: Option<Row> = first(
        env,
        "SELECT name, permissions, is_default FROM project_role WHERE id = ?",
        &[role_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Role"))?;
    let body: RoleBody = parse_json(&req.body)?;
    let name = if body.name.trim().is_empty() {
        current.name
    } else {
        require_text("name", &body.name, 1, 60)?
    };
    let permissions = if body.permissions.is_empty() && current.permissions != "[]" {
        current.permissions
    } else {
        serde_json::to_string(&body.permissions).unwrap_or_else(|_| "[]".into())
    };
    run(
        env,
        "UPDATE project_role SET name = ?, permissions = ? WHERE id = ?",
        &[
            name.clone().into(),
            permissions.clone().into(),
            role_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "id": role_id,
        "name": name,
        "permissions": serde_json::from_str::<Vec<String>>(&permissions).unwrap_or_default(),
        "isDefault": current.is_default != 0,
    })))
}

pub async fn delete_role(
    env: &Env,
    user: &AuthUser,
    role_id: i64,
) -> Result<ApiResponse, ApiError> {
    let project_id = role_project_id(env, role_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("roles", "edit")?;
    access.ensure_writable()?;
    #[derive(Deserialize)]
    struct Row {
        is_default: i64,
    }
    let current: Option<Row> = first(
        env,
        "SELECT is_default FROM project_role WHERE id = ?",
        &[role_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Role"))?;
    if current.is_default != 0 {
        return Err(ApiError::conflict("The default role cannot be deleted"));
    }
    run(
        env,
        "DELETE FROM project_role WHERE id = ?",
        &[role_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

// --- Views -----------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateViewBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    filters: Option<serde_json::Value>,
    #[serde(default)]
    is_private: bool,
}

pub async fn list_views(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("views", "read")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        filters: String,
        is_private: i64,
        created_by_user_id: Option<String>,
        position: f64,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, name, filters, is_private, created_by_user_id, position, created_at FROM view WHERE project_id = ? ORDER BY position, id",
        &[access.project.id.into()],
    )
    .await?;
    let items: Vec<_> = rows
        .into_iter()
        .filter(|r| r.is_private == 0 || r.created_by_user_id.as_deref() == Some(user.id.as_str()))
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "filters": serde_json::from_str::<serde_json::Value>(&r.filters).unwrap_or_else(|_| json!({})),
                "isPrivate": r.is_private != 0,
                "createdByUserId": r.created_by_user_id,
                "position": r.position,
                "createdAt": r.created_at,
            })
        })
        .collect();
    Ok(ApiResponse::ok(items))
}

pub async fn create_view(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("views", "create")?;
    access.ensure_writable()?;
    let body: CreateViewBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 80)?;
    let filters = body.filters.unwrap_or_else(|| json!({})).to_string();
    #[derive(Deserialize)]
    struct MaxRow {
        max_pos: Option<f64>,
    }
    let position = first::<MaxRow>(
        env,
        "SELECT MAX(position) AS max_pos FROM view WHERE project_id = ?",
        &[access.project.id.into()],
    )
    .await?
    .and_then(|r| r.max_pos)
    .unwrap_or(0.0)
        + 1.0;
    let id = insert(
        env,
        "INSERT INTO view (project_id, name, filters, is_private, created_by_user_id, position) VALUES (?, ?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            name.clone().into(),
            filters.clone().into(),
            body.is_private.into(),
            user.id.clone().into(),
            position.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "filters": serde_json::from_str::<serde_json::Value>(&filters).unwrap_or_else(|_| json!({})),
        "isPrivate": body.is_private,
        "createdByUserId": user.id,
        "position": position,
    })))
}

pub async fn update_view(
    env: &Env,
    user: &AuthUser,
    view_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
        name: String,
        filters: String,
        is_private: i64,
        created_by_user_id: Option<String>,
    }
    let current: Option<Row> = first(
        env,
        "SELECT project_id, name, filters, is_private, created_by_user_id FROM view WHERE id = ?",
        &[view_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("View"))?;
    let access = project_access_by_id(env, user, current.project_id).await?;
    access.require("views", "edit")?;
    access.ensure_writable()?;
    if current.is_private != 0
        && current.created_by_user_id.as_deref() != Some(user.id.as_str())
        && !access.is_owner
    {
        return Err(ApiError::forbidden(
            "This private view belongs to another member",
        ));
    }
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct UpdateViewBody {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        filters: Option<serde_json::Value>,
        #[serde(default)]
        is_private: Option<bool>,
    }
    let body: UpdateViewBody = parse_json(&req.body)?;
    let name = match body.name {
        Some(v) => require_text("name", &v, 1, 80)?,
        None => current.name,
    };
    let filters = match body.filters {
        Some(v) => v.to_string(),
        None => current.filters,
    };
    let is_private = body.is_private.unwrap_or(current.is_private != 0);
    run(
        env,
        "UPDATE view SET name = ?, filters = ?, is_private = ? WHERE id = ?",
        &[
            name.clone().into(),
            filters.clone().into(),
            is_private.into(),
            view_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "id": view_id,
        "name": name,
        "filters": serde_json::from_str::<serde_json::Value>(&filters).unwrap_or_else(|_| json!({})),
        "isPrivate": is_private,
    })))
}

pub async fn delete_view(
    env: &Env,
    user: &AuthUser,
    view_id: i64,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
        is_private: i64,
        created_by_user_id: Option<String>,
    }
    let current: Option<Row> = first(
        env,
        "SELECT project_id, is_private, created_by_user_id FROM view WHERE id = ?",
        &[view_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("View"))?;
    let access = project_access_by_id(env, user, current.project_id).await?;
    access.require("views", "delete")?;
    access.ensure_writable()?;
    if current.is_private != 0
        && current.created_by_user_id.as_deref() != Some(user.id.as_str())
        && !access.is_owner
    {
        return Err(ApiError::forbidden(
            "This private view belongs to another member",
        ));
    }
    run(env, "DELETE FROM view WHERE id = ?", &[view_id.into()]).await?;
    Ok(ApiResponse::no_content())
}

// --- Cycles ----------------------------------------------------------------

pub async fn list_cycles(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("cycles", "read")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        number: i64,
        starts_at: Option<String>,
        ends_at: Option<String>,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, name, number, starts_at, ends_at FROM cycle WHERE project_id = ? ORDER BY number DESC",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "name": r.name,
                    "number": r.number,
                    "startsAt": r.starts_at,
                    "endsAt": r.ends_at,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CycleBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    starts_at: Option<String>,
    #[serde(default)]
    ends_at: Option<String>,
}

pub async fn create_cycle(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("cycles", "create")?;
    access.ensure_writable()?;
    if access.project.cycles_enabled == 0 {
        return Err(ApiError::bad_request(
            "Cycles are turned off for this project",
        ));
    }
    let body: CycleBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 80)?;
    #[derive(Deserialize)]
    struct MaxRow {
        max_number: Option<i64>,
    }
    let number = first::<MaxRow>(
        env,
        "SELECT MAX(number) AS max_number FROM cycle WHERE project_id = ?",
        &[access.project.id.into()],
    )
    .await?
    .and_then(|r| r.max_number)
    .unwrap_or(0)
        + 1;
    let id = insert(
        env,
        "INSERT INTO cycle (project_id, name, number, starts_at, ends_at) VALUES (?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            name.clone().into(),
            number.into(),
            Val::from(body.starts_at),
            Val::from(body.ends_at),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "number": number,
    })))
}

pub async fn update_cycle(
    env: &Env,
    user: &AuthUser,
    cycle_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
        name: String,
        starts_at: Option<String>,
        ends_at: Option<String>,
    }
    let current: Option<Row> = first(
        env,
        "SELECT project_id, name, starts_at, ends_at FROM cycle WHERE id = ?",
        &[cycle_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Cycle"))?;
    let access = project_access_by_id(env, user, current.project_id).await?;
    access.require("cycles", "edit")?;
    access.ensure_writable()?;
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct UpdateCycleBody {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        starts_at: Option<String>,
        #[serde(default)]
        ends_at: Option<String>,
    }
    let body: UpdateCycleBody = parse_json(&req.body)?;
    let name = match body.name {
        Some(v) => require_text("name", &v, 1, 80)?,
        None => current.name,
    };
    let starts_at = body.starts_at.or(current.starts_at);
    let ends_at = body.ends_at.or(current.ends_at);
    run(
        env,
        "UPDATE cycle SET name = ?, starts_at = ?, ends_at = ? WHERE id = ?",
        &[
            name.clone().into(),
            Val::from(starts_at.clone()),
            Val::from(ends_at.clone()),
            cycle_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "id": cycle_id,
        "name": name,
        "startsAt": starts_at,
        "endsAt": ends_at,
    })))
}

pub async fn delete_cycle(
    env: &Env,
    user: &AuthUser,
    cycle_id: i64,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
    }
    let current: Option<Row> = first(
        env,
        "SELECT project_id FROM cycle WHERE id = ?",
        &[cycle_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Cycle"))?;
    let access = project_access_by_id(env, user, current.project_id).await?;
    access.require("cycles", "delete")?;
    access.ensure_writable()?;
    run(env, "DELETE FROM cycle WHERE id = ?", &[cycle_id.into()]).await?;
    Ok(ApiResponse::no_content())
}

// --- Initiatives -----------------------------------------------------------

async fn require_workspace_member(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<(), ApiError> {
    if workspace_role(env, user, workspace_id).await?.is_some() {
        return Ok(());
    }
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let n = first::<CountRow>(
        env,
        "SELECT COUNT(*) AS n FROM team_member tm JOIN team t ON t.id = tm.team_id WHERE t.workspace_id = ? AND tm.user_id = ?",
        &[workspace_id.into(), user.id.clone().into()],
    )
    .await?
    .map(|r| r.n)
    .unwrap_or(0);
    if n == 0 {
        return Err(ApiError::forbidden(
            "You do not have access to this workspace",
        ));
    }
    Ok(())
}

pub async fn list_initiatives(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_workspace_member(env, user, workspace_id).await?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        title: String,
        description: String,
        status: String,
        position: f64,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, title, description, status, position, created_at FROM initiative WHERE workspace_id = ? ORDER BY position, id",
        &[workspace_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "title": r.title,
                    "description": r.description,
                    "status": r.status,
                    "position": r.position,
                    "createdAt": r.created_at,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

#[derive(Debug, Deserialize)]
struct InitiativeBody {
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

pub async fn create_initiative(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    if workspace_role(env, user, workspace_id).await?.is_none() {
        return Err(ApiError::forbidden(
            "Only a workspace manager can create initiatives",
        ));
    }
    let body: InitiativeBody = parse_json(&req.body)?;
    let title = require_text("title", &body.title, 1, 160)?;
    let description =
        require_optional_text("description", &body.description, 20_000)?.unwrap_or_default();
    let status = one_of(
        "status",
        body.status.as_deref().unwrap_or("active"),
        &["active", "planned", "completed", "canceled"],
    )?;
    let id = insert(
        env,
        "INSERT INTO initiative (workspace_id, title, description, status) VALUES (?, ?, ?, ?)",
        &[
            workspace_id.into(),
            title.clone().into(),
            description.clone().into(),
            status.clone().into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "title": title,
        "description": description,
        "status": status,
    })))
}

pub async fn update_initiative(
    env: &Env,
    user: &AuthUser,
    initiative_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        workspace_id: i64,
        title: String,
        description: String,
        status: String,
    }
    let current: Option<Row> = first(
        env,
        "SELECT workspace_id, title, description, status FROM initiative WHERE id = ?",
        &[initiative_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Initiative"))?;
    if workspace_role(env, user, current.workspace_id)
        .await?
        .is_none()
    {
        return Err(ApiError::forbidden(
            "Only a workspace manager can change initiatives",
        ));
    }
    let body: InitiativeBody = parse_json(&req.body)?;
    let title = if body.title.trim().is_empty() {
        current.title
    } else {
        require_text("title", &body.title, 1, 160)?
    };
    let description = match body.description {
        Some(v) => require_optional_text("description", &Some(v), 20_000)?.unwrap_or_default(),
        None => current.description,
    };
    let status = match body.status {
        Some(v) => one_of(
            "status",
            &v,
            &["active", "planned", "completed", "canceled"],
        )?,
        None => current.status,
    };
    run(
        env,
        "UPDATE initiative SET title = ?, description = ?, status = ? WHERE id = ?",
        &[
            title.clone().into(),
            description.clone().into(),
            status.clone().into(),
            initiative_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "id": initiative_id,
        "title": title,
        "description": description,
        "status": status,
    })))
}

pub async fn delete_initiative(
    env: &Env,
    user: &AuthUser,
    initiative_id: i64,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        workspace_id: i64,
    }
    let current: Option<Row> = first(
        env,
        "SELECT workspace_id FROM initiative WHERE id = ?",
        &[initiative_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Initiative"))?;
    if workspace_role(env, user, current.workspace_id)
        .await?
        .is_none()
    {
        return Err(ApiError::forbidden(
            "Only a workspace manager can delete initiatives",
        ));
    }
    run(
        env,
        "DELETE FROM initiative WHERE id = ?",
        &[initiative_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

// --- Webhooks --------------------------------------------------------------

const WEBHOOK_EVENTS: &[&str] = &[
    "*",
    "issue.created",
    "issue.updated",
    "issue.deleted",
    "comment.created",
];

pub async fn list_webhooks(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("webhooks", "read")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        url: String,
        events: String,
        enabled: i64,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, name, url, events, enabled, created_at FROM webhook WHERE project_id = ? ORDER BY id",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "name": r.name,
                    "url": r.url,
                    "events": serde_json::from_str::<Vec<String>>(&r.events).unwrap_or_default(),
                    "enabled": r.enabled != 0,
                    "createdAt": r.created_at,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

#[derive(Debug, Deserialize)]
struct CreateWebhookBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    events: Option<Vec<String>>,
}

fn valid_webhook_events(events: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out = Vec::new();
    for event in events {
        if !WEBHOOK_EVENTS.contains(&event.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown webhook event: {event}"
            )));
        }
        if !out.contains(event) {
            out.push(event.clone());
        }
    }
    Ok(out)
}

pub async fn create_webhook(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("webhooks", "create")?;
    access.ensure_writable()?;
    let body: CreateWebhookBody = parse_json(&req.body)?;
    let url = require_text("url", &body.url, 1, 500)?;
    if !(url.starts_with("https://") || url.starts_with("http://localhost")) {
        return Err(ApiError::bad_request("\"url\" must start with https://"));
    }
    let events = body.events.unwrap_or_else(|| {
        vec![
            "issue.created".into(),
            "issue.updated".into(),
            "comment.created".into(),
        ]
    });
    let events = valid_webhook_events(&events)?;
    let events_text = serde_json::to_string(&events).unwrap_or_else(|_| "[]".into());
    let secret = crate::util::new_token(24)?;
    let name = body
        .name
        .unwrap_or_default()
        .trim()
        .chars()
        .take(120)
        .collect::<String>();
    let id = insert(
        env,
        "INSERT INTO webhook (project_id, name, url, secret, events) VALUES (?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            name.clone().into(),
            url.clone().into(),
            secret.clone().into(),
            events_text.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "name": name,
        "url": url,
        "secret": secret,
        "events": events,
        "enabled": true,
    })))
}

async fn webhook_access(
    env: &Env,
    user: &AuthUser,
    webhook_id: i64,
) -> Result<(i64, ProjectAccess), ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
    }
    let current: Option<Row> = first(
        env,
        "SELECT project_id FROM webhook WHERE id = ?",
        &[webhook_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Webhook"))?;
    let access = project_access_by_id(env, user, current.project_id).await?;
    Ok((current.project_id, access))
}

pub async fn update_webhook(
    env: &Env,
    user: &AuthUser,
    webhook_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = webhook_access(env, user, webhook_id).await?;
    access.require("webhooks", "edit")?;
    access.ensure_writable()?;
    let body = parse_json::<Value>(&req.body)?;
    #[derive(Deserialize)]
    struct Row {
        name: String,
        url: String,
        events: String,
        enabled: i64,
    }
    let current: Row = first(
        env,
        "SELECT name, url, events, enabled FROM webhook WHERE id = ?",
        &[webhook_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Webhook"))?;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .map(|v| v.trim().chars().take(120).collect::<String>())
        .unwrap_or(current.name);
    let url = body
        .get("url")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or(current.url);
    if !(url.starts_with("https://") || url.starts_with("http://localhost")) {
        return Err(ApiError::bad_request("\"url\" must start with https://"));
    }
    let events = match body.get("events").and_then(|v| v.as_array()) {
        Some(items) => {
            let list: Vec<String> = items
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            valid_webhook_events(&list)?
        }
        None => serde_json::from_str::<Vec<String>>(&current.events).unwrap_or_default(),
    };
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .map(i64::from)
        .unwrap_or(current.enabled);
    run(
        env,
        "UPDATE webhook SET name = ?, url = ?, events = ?, enabled = ? WHERE id = ?",
        &[
            name.into(),
            url.into(),
            serde_json::to_string(&events)
                .unwrap_or_else(|_| "[]".into())
                .into(),
            enabled.into(),
            webhook_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(
        json!({ "id": webhook_id, "events": events, "enabled": enabled != 0 }),
    ))
}

pub async fn list_webhook_deliveries(
    env: &Env,
    user: &AuthUser,
    webhook_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = webhook_access(env, user, webhook_id).await?;
    access.require("webhooks", "read")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        event: String,
        status: String,
        response_code: Option<i64>,
        error: Option<String>,
        attempts: i64,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, event, status, response_code, error, attempts, created_at FROM webhook_delivery WHERE webhook_id = ? ORDER BY id DESC LIMIT 50",
        &[webhook_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "event": r.event,
                    "status": r.status,
                    "responseCode": r.response_code,
                    "error": r.error,
                    "attempts": r.attempts,
                    "createdAt": r.created_at,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

pub async fn test_webhook(
    env: &Env,
    user: &AuthUser,
    webhook_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (project_id, access) = webhook_access(env, user, webhook_id).await?;
    access.require("webhooks", "edit")?;
    access.ensure_writable()?;
    let body = json!({
        "event": "webhook.test",
        "data": { "message": "This is a test event from It's a Plan." },
        "createdAt": worker::Date::now().to_string(),
    })
    .to_string();
    let id = insert(
        env,
        "INSERT INTO webhook_delivery (webhook_id, event, status, payload, attempts) VALUES (?, 'webhook.test', 'pending', ?, 0)",
        &[webhook_id.into(), body.into()],
    )
    .await?;
    crate::handlers::platform::attempt_delivery(env, id).await;
    #[derive(Deserialize)]
    struct Row {
        status: String,
        response_code: Option<i64>,
        error: Option<String>,
    }
    let row: Option<Row> = first(
        env,
        "SELECT status, response_code, error FROM webhook_delivery WHERE id = ? AND webhook_id = ?",
        &[id.into(), webhook_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::internal("delivery missing"))?;
    let _ = project_id;
    Ok(ApiResponse::ok(json!({
        "deliveryId": id,
        "status": row.status,
        "responseCode": row.response_code,
        "error": row.error,
    })))
}

pub async fn delete_webhook(
    env: &Env,
    user: &AuthUser,
    webhook_id: i64,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
    }
    let current: Option<Row> = first(
        env,
        "SELECT project_id FROM webhook WHERE id = ?",
        &[webhook_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Webhook"))?;
    let access = project_access_by_id(env, user, current.project_id).await?;
    access.require("webhooks", "delete")?;
    access.ensure_writable()?;
    run(
        env,
        "DELETE FROM webhook WHERE id = ?",
        &[webhook_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}
