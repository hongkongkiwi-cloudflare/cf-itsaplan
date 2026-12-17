use serde::Deserialize;
use serde_json::{json, Value};
use worker::Env;

use crate::access::{
    accessible_projects, project_access_by_id, require_workspace, resolve_project_key,
    workspace_role, ProjectAccess,
};
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::util::{
    all, changes, first, insert, parse_json, query_i64, require_optional_text, require_text, run,
    ApiResponse,
};
use crate::HttpReq;

fn body_json(req: &HttpReq) -> Result<Value, ApiError> {
    parse_json::<Value>(&req.body)
}

fn text_field(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(|v| v.as_str()).map(String::from)
}

async fn workspace_member(env: &Env, user: &AuthUser, workspace_id: i64) -> Result<bool, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
    }
    let exists: Option<Row> = first(
        env,
        "SELECT id FROM workspace WHERE id = ?",
        &[workspace_id.into()],
    )
    .await?;
    if exists.is_none() {
        return Err(ApiError::not_found("Workspace"));
    }
    if workspace_role(env, user, workspace_id).await?.is_some() {
        return Ok(true);
    }
    let member: Option<Row> = first(
        env,
        "SELECT tm.team_id AS id FROM team_member tm JOIN team t ON t.id = tm.team_id WHERE t.workspace_id = ? AND tm.user_id = ? LIMIT 1",
        &[workspace_id.into(), user.id.clone().into()],
    )
    .await?;
    Ok(member.is_some())
}

// ---------- Favorites ----------

#[derive(Debug, Deserialize)]
struct FavoriteRow {
    id: i64,
    kind: String,
    target_id: String,
    project_id: Option<i64>,
    folder_id: Option<i64>,
    position: f64,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct FolderRow {
    id: i64,
    name: String,
    position: f64,
    parent_id: Option<i64>,
    created_at: String,
}

async fn favorites_payload(env: &Env, workspace_id: i64, user_id: &str) -> Result<Value, ApiError> {
    let rows: Vec<FavoriteRow> = all(
        env,
        "SELECT id, kind, target_id, project_id, folder_id, position, created_at FROM favorite WHERE workspace_id = ? AND user_id = ? ORDER BY position, id",
        &[workspace_id.into(), user_id.into()],
    )
    .await?;
    let folders: Vec<FolderRow> = all(
        env,
        "SELECT id, name, position, parent_id, created_at FROM favorite_folder WHERE workspace_id = ? AND user_id = ? ORDER BY position, id",
        &[workspace_id.into(), user_id.into()],
    )
    .await?;
    let entries: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": format!("fav-{}", r.id),
                "favoriteId": r.id,
                "kind": r.kind,
                "targetId": r.target_id,
                "projectId": r.project_id,
                "folderId": r.folder_id,
                "position": r.position,
                "createdAt": r.created_at,
            })
        })
        .collect();
    let folder_entries: Vec<Value> = folders
        .into_iter()
        .map(|f| {
            json!({
                "id": format!("folder-{}", f.id),
                "folderId": f.id,
                "kind": "folder",
                "name": f.name,
                "position": f.position,
                "parentId": f.parent_id,
                "createdAt": f.created_at,
            })
        })
        .collect();
    Ok(json!({ "entries": entries, "folders": folder_entries }))
}

pub async fn list_favorites(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<ApiResponse, ApiError> {
    if !workspace_member(env, user, workspace_id).await? {
        return Err(ApiError::forbidden(
            "You do not have access to this workspace",
        ));
    }
    Ok(ApiResponse::ok(
        favorites_payload(env, workspace_id, &user.id).await?,
    ))
}

pub async fn set_favorite_layout(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    if !workspace_member(env, user, workspace_id).await? {
        return Err(ApiError::forbidden(
            "You do not have access to this workspace",
        ));
    }
    let body = body_json(req)?;
    let entries = body
        .get("entries")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for (idx, entry) in entries.iter().enumerate() {
        let folder_id = entry.get("folderId").and_then(|v| v.as_i64());
        if let Some(fid) = entry.get("favoriteId").and_then(|v| v.as_i64()) {
            run(
                env,
                "UPDATE favorite SET folder_id = ?, position = ? WHERE id = ? AND user_id = ? AND workspace_id = ?",
                &[folder_id.into(), ((idx as f64) * 1000.0).into(), fid.into(), user.id.clone().into(), workspace_id.into()],
            )
            .await?;
        } else if let Some(fid) = entry.get("folderId").and_then(|v| v.as_i64()) {
            if let Some(pos) = entry.get("position").and_then(|v| v.as_f64()) {
                run(
                    env,
                    "UPDATE favorite_folder SET position = ?, parent_id = ? WHERE id = ? AND user_id = ? AND workspace_id = ?",
                    &[pos.into(), folder_id.into(), fid.into(), user.id.clone().into(), workspace_id.into()],
                )
                .await?;
            }
        }
    }
    Ok(ApiResponse::ok(
        favorites_payload(env, workspace_id, &user.id).await?,
    ))
}

pub async fn create_favorite_folder(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    if !workspace_member(env, user, workspace_id).await? {
        return Err(ApiError::forbidden(
            "You do not have access to this workspace",
        ));
    }
    let body = body_json(req)?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let parent_id = body.get("parentId").and_then(|v| v.as_i64());
    let id = insert(
        env,
        "INSERT INTO favorite_folder (workspace_id, user_id, name, parent_id) VALUES (?, ?, ?, ?)",
        &[
            workspace_id.into(),
            user.id.clone().into(),
            name.clone().into(),
            parent_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id, "workspaceId": workspace_id, "name": name, "parentId": parent_id
    })))
}

pub async fn update_favorite_folder(
    env: &Env,
    user: &AuthUser,
    folder_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let result = run(
        env,
        "UPDATE favorite_folder SET name = ? WHERE id = ? AND user_id = ?",
        &[
            name.clone().into(),
            folder_id.into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Favorites folder"));
    }
    Ok(ApiResponse::ok(json!({ "id": folder_id, "name": name })))
}

pub async fn delete_favorite_folder(
    env: &Env,
    user: &AuthUser,
    folder_id: i64,
) -> Result<ApiResponse, ApiError> {
    let row: Option<FolderRow> = first(
        env,
        "SELECT id, name, position, parent_id, created_at FROM favorite_folder WHERE id = ? AND user_id = ?",
        &[folder_id.into(), user.id.clone().into()],
    )
    .await?;
    if row.is_none() {
        return Err(ApiError::not_found("Favorites folder"));
    }
    run(
        env,
        "UPDATE favorite SET folder_id = NULL WHERE folder_id = ? AND user_id = ?",
        &[folder_id.into(), user.id.clone().into()],
    )
    .await?;
    run(
        env,
        "DELETE FROM favorite_folder WHERE id = ? AND user_id = ?",
        &[folder_id.into(), user.id.clone().into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

// ---------- Boards ----------

#[derive(Debug, Deserialize)]
struct BoardRow {
    id: i64,
    workspace_id: i64,
    name: String,
    description: String,
    owner_user_id: Option<String>,
    project_ids: String,
    filters: String,
    position: f64,
    created_at: String,
    updated_at: String,
}

fn board_json(r: &BoardRow) -> Value {
    let project_ids: Value = serde_json::from_str(&r.project_ids).unwrap_or_else(|_| json!([]));
    let filters: Value = serde_json::from_str(&r.filters).unwrap_or_else(|_| json!({}));
    json!({
        "id": r.id,
        "workspaceId": r.workspace_id,
        "name": r.name,
        "description": r.description,
        "ownerUserId": r.owner_user_id,
        "projectIds": project_ids,
        "filters": filters,
        "position": r.position,
        "createdAt": r.created_at,
        "updatedAt": r.updated_at,
    })
}

const BOARD_COLS: &str = "id, workspace_id, name, description, owner_user_id, project_ids, filters, position, created_at, updated_at";

pub async fn list_boards(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let ws_filter = query_i64(req, "workspaceId")?;
    let rows: Vec<BoardRow> = all(
        env,
        &format!("SELECT {BOARD_COLS} FROM board ORDER BY position, id"),
        &[],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(ws) = ws_filter {
            if row.workspace_id != ws {
                continue;
            }
        }
        if workspace_member(env, user, row.workspace_id).await? {
            out.push(board_json(&row));
        }
    }
    Ok(ApiResponse::ok(out))
}

pub async fn create_board(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    let workspace_id = body
        .get("workspaceId")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| ApiError::bad_request("\"workspaceId\" is required"))?;
    if !workspace_member(env, user, workspace_id).await? {
        return Err(ApiError::forbidden(
            "You do not have access to this workspace",
        ));
    }
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let description =
        require_optional_text("description", &text_field(&body, "description"), 2000)?
            .unwrap_or_default();
    let project_ids = body
        .get("projectIds")
        .cloned()
        .unwrap_or(json!([]))
        .to_string();
    let filters = body
        .get("filters")
        .cloned()
        .unwrap_or(json!({}))
        .to_string();
    let id = insert(
        env,
        "INSERT INTO board (workspace_id, name, description, owner_user_id, project_ids, filters) VALUES (?, ?, ?, ?, ?, ?)",
        &[workspace_id.into(), name.into(), description.into(), user.id.clone().into(), project_ids.into(), filters.into()],
    )
    .await?;
    let row: BoardRow = first(
        env,
        &format!("SELECT {BOARD_COLS} FROM board WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("board missing"))?;
    Ok(ApiResponse::created(board_json(&row)))
}

async fn load_board(
    env: &Env,
    user: &AuthUser,
    board_id: i64,
) -> Result<(BoardRow, bool), ApiError> {
    let row: BoardRow = first(
        env,
        &format!("SELECT {BOARD_COLS} FROM board WHERE id = ?"),
        &[board_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Board"))?;
    if !workspace_member(env, user, row.workspace_id).await? {
        return Err(ApiError::forbidden("You do not have access to this board"));
    }
    let manager = workspace_role(env, user, row.workspace_id).await?.is_some();
    let can_edit = manager || row.owner_user_id.as_deref() == Some(user.id.as_str());
    Ok((row, can_edit))
}

pub async fn update_board(
    env: &Env,
    user: &AuthUser,
    board_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (row, can_edit) = load_board(env, user, board_id).await?;
    if !can_edit {
        return Err(ApiError::forbidden(
            "Only the board owner or a workspace manager can edit this board",
        ));
    }
    let body = body_json(req)?;
    let name = match text_field(&body, "name") {
        Some(n) => require_text("name", &n, 1, 120)?,
        None => row.name,
    };
    let description = match text_field(&body, "description") {
        Some(d) => require_optional_text("description", &Some(d), 2000)?.unwrap_or_default(),
        None => row.description,
    };
    let project_ids = body
        .get("projectIds")
        .map(|v| v.to_string())
        .unwrap_or(row.project_ids);
    let filters = body
        .get("filters")
        .map(|v| v.to_string())
        .unwrap_or(row.filters);
    run(
        env,
        "UPDATE board SET name = ?, description = ?, project_ids = ?, filters = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[name.into(), description.into(), project_ids.into(), filters.into(), board_id.into()],
    )
    .await?;
    let row: BoardRow = first(
        env,
        &format!("SELECT {BOARD_COLS} FROM board WHERE id = ?"),
        &[board_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Board"))?;
    Ok(ApiResponse::ok(board_json(&row)))
}

pub async fn delete_board(
    env: &Env,
    user: &AuthUser,
    board_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (_, can_edit) = load_board(env, user, board_id).await?;
    if !can_edit {
        return Err(ApiError::forbidden(
            "Only the board owner or a workspace manager can delete this board",
        ));
    }
    run(env, "DELETE FROM board WHERE id = ?", &[board_id.into()]).await?;
    Ok(ApiResponse::no_content())
}

pub async fn favorite_board(
    env: &Env,
    user: &AuthUser,
    board_id: i64,
    add: bool,
) -> Result<ApiResponse, ApiError> {
    let (row, _) = load_board(env, user, board_id).await?;
    if add {
        run(
            env,
            "INSERT OR IGNORE INTO favorite (workspace_id, user_id, kind, target_id, position) VALUES (?, ?, 'board', ?, 0)",
            &[row.workspace_id.into(), user.id.clone().into(), board_id.to_string().into()],
        )
        .await?;
    } else {
        run(
            env,
            "DELETE FROM favorite WHERE user_id = ? AND workspace_id = ? AND kind = 'board' AND target_id = ?",
            &[user.id.clone().into(), row.workspace_id.into(), board_id.to_string().into()],
        )
        .await?;
    }
    Ok(ApiResponse::no_content())
}

// ---------- Dashboards ----------

#[derive(Debug, Deserialize)]
struct DashboardRow {
    id: i64,
    project_id: i64,
    name: String,
    widgets: String,
    created_by_user_id: Option<String>,
    position: f64,
    created_at: String,
    updated_at: String,
}

fn dashboard_json(r: &DashboardRow) -> Value {
    let widgets: Value = serde_json::from_str(&r.widgets).unwrap_or_else(|_| json!([]));
    json!({
        "id": r.id, "projectId": r.project_id, "name": r.name, "widgets": widgets,
        "createdByUserId": r.created_by_user_id, "position": r.position,
        "createdAt": r.created_at, "updatedAt": r.updated_at,
    })
}

pub async fn list_dashboards(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("dashboards", "read")?;
    let rows: Vec<DashboardRow> = all(
        env,
        "SELECT id, project_id, name, widgets, created_by_user_id, position, created_at, updated_at FROM dashboard WHERE project_id = ? ORDER BY position, id",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(dashboard_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_dashboard(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("dashboards", "create")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let widgets = body
        .get("widgets")
        .cloned()
        .unwrap_or(json!([]))
        .to_string();
    let id = insert(
        env,
        "INSERT INTO dashboard (project_id, name, widgets, created_by_user_id) VALUES (?, ?, ?, ?)",
        &[
            access.project.id.into(),
            name.into(),
            widgets.into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    let row: DashboardRow = first(env, "SELECT id, project_id, name, widgets, created_by_user_id, position, created_at, updated_at FROM dashboard WHERE id = ?", &[id.into()]).await?.ok_or_else(|| ApiError::internal("dashboard missing"))?;
    Ok(ApiResponse::created(dashboard_json(&row)))
}

async fn load_dashboard(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<(DashboardRow, ProjectAccess), ApiError> {
    let row: DashboardRow = first(env, "SELECT id, project_id, name, widgets, created_by_user_id, position, created_at, updated_at FROM dashboard WHERE id = ?", &[id.into()])
        .await?
        .ok_or_else(|| ApiError::not_found("Dashboard"))?;
    let access = project_access_by_id(env, user, row.project_id).await?;
    Ok((row, access))
}

pub async fn update_dashboard(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (row, access) = load_dashboard(env, user, id).await?;
    access.require("dashboards", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let name = match text_field(&body, "name") {
        Some(n) => require_text("name", &n, 1, 120)?,
        None => row.name,
    };
    let widgets = body
        .get("widgets")
        .map(|v| v.to_string())
        .unwrap_or(row.widgets);
    let position = body
        .get("position")
        .and_then(|v| v.as_f64())
        .unwrap_or(row.position);
    run(env, "UPDATE dashboard SET name = ?, widgets = ?, position = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?", &[name.into(), widgets.into(), position.into(), id.into()]).await?;
    let row: DashboardRow = first(env, "SELECT id, project_id, name, widgets, created_by_user_id, position, created_at, updated_at FROM dashboard WHERE id = ?", &[id.into()]).await?.ok_or_else(|| ApiError::not_found("Dashboard"))?;
    Ok(ApiResponse::ok(dashboard_json(&row)))
}

pub async fn delete_dashboard(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = load_dashboard(env, user, id).await?;
    access.require("dashboards", "delete")?;
    access.ensure_writable()?;
    run(env, "DELETE FROM dashboard WHERE id = ?", &[id.into()]).await?;
    Ok(ApiResponse::no_content())
}

pub async fn reorder_dashboards(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("dashboards", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let ids = body
        .get("ids")
        .or_else(|| body.get("dashboardIds"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for (idx, idv) in ids.iter().enumerate() {
        if let Some(id) = idv.as_i64() {
            run(
                env,
                "UPDATE dashboard SET position = ? WHERE id = ? AND project_id = ?",
                &[
                    ((idx as f64) * 1000.0).into(),
                    id.into(),
                    access.project.id.into(),
                ],
            )
            .await?;
        }
    }
    list_dashboards(env, access).await
}

// ---------- Actions ----------

#[derive(Debug, Deserialize)]
struct ActionRow {
    id: i64,
    project_id: i64,
    name: String,
    description: String,
    trigger: String,
    config: String,
    enabled: i64,
    position: f64,
    created_at: String,
}

fn action_json(r: &ActionRow) -> Value {
    let config: Value = serde_json::from_str(&r.config).unwrap_or_else(|_| json!({}));
    json!({
        "id": r.id, "projectId": r.project_id, "name": r.name, "description": r.description,
        "trigger": r.trigger, "config": config, "enabled": r.enabled != 0,
        "position": r.position, "createdAt": r.created_at,
    })
}

const ACTION_COLS: &str =
    "id, project_id, name, description, trigger, config, enabled, position, created_at";

pub async fn list_actions(
    env: &Env,
    access: &ProjectAccess,
    quick: bool,
) -> Result<ApiResponse, ApiError> {
    access.require("actions", "read")?;
    let rows: Vec<ActionRow> = all(
        env,
        &format!(
            "SELECT {ACTION_COLS} FROM action WHERE project_id = ? {} ORDER BY position, id",
            if quick { "AND enabled = 1" } else { "" }
        ),
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(action_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_action(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("actions", "create")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let description =
        require_optional_text("description", &text_field(&body, "description"), 2000)?
            .unwrap_or_default();
    let trigger = text_field(&body, "trigger").unwrap_or_else(|| "manual".into());
    let config = body.get("config").cloned().unwrap_or(json!({})).to_string();
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let id = insert(env, "INSERT INTO action (project_id, name, description, trigger, config, enabled) VALUES (?, ?, ?, ?, ?, ?)", &[access.project.id.into(), name.into(), description.into(), trigger.into(), config.into(), enabled.into()]).await?;
    let row: ActionRow = first(
        env,
        &format!("SELECT {ACTION_COLS} FROM action WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("action missing"))?;
    Ok(ApiResponse::created(action_json(&row)))
}

async fn load_action(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<(ActionRow, ProjectAccess), ApiError> {
    let row: ActionRow = first(
        env,
        &format!("SELECT {ACTION_COLS} FROM action WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Action"))?;
    let access = project_access_by_id(env, user, row.project_id).await?;
    Ok((row, access))
}

pub async fn update_action(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (row, access) = load_action(env, user, id).await?;
    access.require("actions", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let name = match text_field(&body, "name") {
        Some(n) => require_text("name", &n, 1, 120)?,
        None => row.name,
    };
    let description = match text_field(&body, "description") {
        Some(d) => require_optional_text("description", &Some(d), 2000)?.unwrap_or_default(),
        None => row.description,
    };
    let trigger = text_field(&body, "trigger").unwrap_or(row.trigger);
    let config = body
        .get("config")
        .map(|v| v.to_string())
        .unwrap_or(row.config);
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(row.enabled != 0);
    let position = body
        .get("position")
        .and_then(|v| v.as_f64())
        .unwrap_or(row.position);
    run(env, "UPDATE action SET name = ?, description = ?, trigger = ?, config = ?, enabled = ?, position = ? WHERE id = ?", &[name.into(), description.into(), trigger.into(), config.into(), enabled.into(), position.into(), id.into()]).await?;
    let row: ActionRow = first(
        env,
        &format!("SELECT {ACTION_COLS} FROM action WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Action"))?;
    Ok(ApiResponse::ok(action_json(&row)))
}

pub async fn delete_action(env: &Env, user: &AuthUser, id: i64) -> Result<ApiResponse, ApiError> {
    let (_, access) = load_action(env, user, id).await?;
    access.require("actions", "delete")?;
    access.ensure_writable()?;
    run(env, "DELETE FROM action WHERE id = ?", &[id.into()]).await?;
    Ok(ApiResponse::no_content())
}

pub async fn reorder_actions(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("actions", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let ids = body
        .get("ids")
        .or_else(|| body.get("actionIds"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for (idx, idv) in ids.iter().enumerate() {
        if let Some(id) = idv.as_i64() {
            run(
                env,
                "UPDATE action SET position = ? WHERE id = ? AND project_id = ?",
                &[
                    ((idx as f64) * 1000.0).into(),
                    id.into(),
                    access.project.id.into(),
                ],
            )
            .await?;
        }
    }
    list_actions(env, access, false).await
}

// ---------- Project templates ----------

#[derive(Debug, Deserialize)]
struct ProjectTemplateRow {
    id: i64,
    workspace_id: i64,
    name: String,
    description: String,
    config: String,
    created_by_user_id: Option<String>,
    created_at: String,
}

fn project_template_json(r: &ProjectTemplateRow) -> Value {
    let config: Value = serde_json::from_str(&r.config).unwrap_or_else(|_| json!({}));
    json!({
        "id": r.id, "workspaceId": r.workspace_id, "name": r.name, "description": r.description,
        "config": config, "createdByUserId": r.created_by_user_id, "createdAt": r.created_at,
    })
}

const PT_COLS: &str = "id, workspace_id, name, description, config, created_by_user_id, created_at";

pub async fn list_project_templates(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    let rows: Vec<ProjectTemplateRow> = all(
        env,
        &format!("SELECT {PT_COLS} FROM project_template WHERE workspace_id = ? ORDER BY name, id"),
        &[workspace_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(project_template_json).collect::<Vec<_>>(),
    ))
}

pub async fn get_project_template(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    let row: Option<ProjectTemplateRow> = first(
        env,
        &format!("SELECT {PT_COLS} FROM project_template WHERE id = ? AND workspace_id = ?"),
        &[id.into(), workspace_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Project template"))?;
    Ok(ApiResponse::ok(project_template_json(&row)))
}

pub async fn create_project_template(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    let body = body_json(req)?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let description =
        require_optional_text("description", &text_field(&body, "description"), 2000)?
            .unwrap_or_default();
    let config = body.get("config").cloned().unwrap_or(json!({})).to_string();
    let id = insert(env, "INSERT INTO project_template (workspace_id, name, description, config, created_by_user_id) VALUES (?, ?, ?, ?, ?)", &[workspace_id.into(), name.into(), description.into(), config.into(), user.id.clone().into()]).await?;
    let row: ProjectTemplateRow = first(
        env,
        &format!("SELECT {PT_COLS} FROM project_template WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("template missing"))?;
    Ok(ApiResponse::created(project_template_json(&row)))
}

pub async fn update_project_template(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    let row: Option<ProjectTemplateRow> = first(
        env,
        &format!("SELECT {PT_COLS} FROM project_template WHERE id = ? AND workspace_id = ?"),
        &[id.into(), workspace_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Project template"))?;
    let body = body_json(req)?;
    let name = match text_field(&body, "name") {
        Some(n) => require_text("name", &n, 1, 120)?,
        None => row.name,
    };
    let description = match text_field(&body, "description") {
        Some(d) => require_optional_text("description", &Some(d), 2000)?.unwrap_or_default(),
        None => row.description,
    };
    let config = body
        .get("config")
        .map(|v| v.to_string())
        .unwrap_or(row.config);
    run(
        env,
        "UPDATE project_template SET name = ?, description = ?, config = ? WHERE id = ?",
        &[name.into(), description.into(), config.into(), id.into()],
    )
    .await?;
    let row: ProjectTemplateRow = first(
        env,
        &format!("SELECT {PT_COLS} FROM project_template WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Project template"))?;
    Ok(ApiResponse::ok(project_template_json(&row)))
}

pub async fn delete_project_template(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    let result = run(
        env,
        "DELETE FROM project_template WHERE id = ? AND workspace_id = ?",
        &[id.into(), workspace_id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Project template"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn export_project_template(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    let row: Option<ProjectTemplateRow> = first(
        env,
        &format!("SELECT {PT_COLS} FROM project_template WHERE id = ? AND workspace_id = ?"),
        &[id.into(), workspace_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Project template"))?;
    let config: Value = serde_json::from_str(&row.config).unwrap_or_else(|_| json!({}));
    Ok(ApiResponse::ok(
        json!({ "format": "itsaplan-project-template", "version": 1, "name": row.name, "description": row.description, "config": config }),
    ))
}

// ---------- Notifications ----------

#[derive(Debug, Deserialize)]
struct NotificationRow {
    id: i64,
    user_id: String,
    kind: String,
    issue_id: Option<i64>,
    project_id: Option<i64>,
    actor_user_id: Option<String>,
    title: String,
    body: String,
    read_at: Option<String>,
    snoozed_until: Option<String>,
    created_at: String,
}

fn notification_json(r: &NotificationRow) -> Value {
    json!({
        "id": r.id, "userId": r.user_id, "kind": r.kind, "issueId": r.issue_id,
        "projectId": r.project_id, "actorUserId": r.actor_user_id, "title": r.title,
        "body": r.body, "read": r.read_at.is_some(), "readAt": r.read_at,
        "snoozedUntil": r.snoozed_until, "createdAt": r.created_at,
    })
}

const NOTIFICATION_COLS: &str = "id, user_id, kind, issue_id, project_id, actor_user_id, title, body, read_at, snoozed_until, created_at";

pub async fn list_notifications(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
    unread_only: bool,
) -> Result<ApiResponse, ApiError> {
    let limit = crate::util::page_limit(req, 50, 100);
    let rows: Vec<NotificationRow> = all(
        env,
        &format!("SELECT {NOTIFICATION_COLS} FROM notification WHERE user_id = ? {} ORDER BY created_at DESC, id DESC LIMIT ?", if unread_only { "AND read_at IS NULL AND (snoozed_until IS NULL OR snoozed_until <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))" } else { "" }),
        &[user.id.clone().into(), limit.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(notification_json).collect::<Vec<_>>(),
    ))
}

pub async fn notifications_unread(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let count: Option<CountRow> = first(
        env,
        "SELECT COUNT(*) AS n FROM notification WHERE user_id = ? AND read_at IS NULL",
        &[user.id.clone().into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        json!({ "count": count.map(|c| c.n).unwrap_or(0) }),
    ))
}

pub async fn read_all_notifications(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    run(env, "UPDATE notification SET read_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE user_id = ? AND read_at IS NULL", &[user.id.clone().into()]).await?;
    Ok(ApiResponse::no_content())
}

pub async fn clear_notifications(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    run(
        env,
        "DELETE FROM notification WHERE user_id = ?",
        &[user.id.clone().into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn read_notification(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    let result = run(env, "UPDATE notification SET read_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ? AND user_id = ?", &[id.into(), user.id.clone().into()]).await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Notification"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn snooze_notification(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    let until = text_field(&body, "until")
        .or_else(|| text_field(&body, "snoozedUntil"))
        .ok_or_else(|| ApiError::bad_request("\"until\" is required"))?;
    let result = run(
        env,
        "UPDATE notification SET snoozed_until = ?, read_at = NULL WHERE id = ? AND user_id = ?",
        &[until.into(), id.into(), user.id.clone().into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Notification"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn delete_notification(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    let result = run(
        env,
        "DELETE FROM notification WHERE id = ? AND user_id = ?",
        &[id.into(), user.id.clone().into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Notification"));
    }
    Ok(ApiResponse::no_content())
}

// ---------- Preferences, settings, push, misc ----------

pub async fn get_preferences(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        locale: String,
        theme: String,
        preferences: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT locale, theme, preferences FROM user_preference WHERE user_id = ?",
        &[user.id.clone().into()],
    )
    .await?;
    let (locale, theme, prefs) = match row {
        Some(r) => (
            r.locale,
            r.theme,
            serde_json::from_str::<Value>(&r.preferences).unwrap_or_else(|_| json!({})),
        ),
        None => ("en".to_string(), "system".to_string(), json!({})),
    };
    Ok(ApiResponse::ok(
        json!({ "locale": locale, "theme": theme, "preferences": prefs }),
    ))
}

pub async fn update_preferences(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    #[derive(Deserialize)]
    struct Row {
        locale: String,
        theme: String,
        preferences: String,
    }
    let existing: Option<Row> = first(
        env,
        "SELECT locale, theme, preferences FROM user_preference WHERE user_id = ?",
        &[user.id.clone().into()],
    )
    .await?;
    let locale = text_field(&body, "locale").unwrap_or_else(|| {
        existing
            .as_ref()
            .map(|r| r.locale.clone())
            .unwrap_or_else(|| "en".into())
    });
    let theme = text_field(&body, "theme").unwrap_or_else(|| {
        existing
            .as_ref()
            .map(|r| r.theme.clone())
            .unwrap_or_else(|| "system".into())
    });
    let prefs = body
        .get("preferences")
        .cloned()
        .unwrap_or_else(|| {
            existing
                .as_ref()
                .and_then(|r| serde_json::from_str(&r.preferences).ok())
                .unwrap_or_else(|| json!({}))
        })
        .to_string();
    run(env, "INSERT INTO user_preference (user_id, locale, theme, preferences, updated_at) VALUES (?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(user_id) DO UPDATE SET locale = excluded.locale, theme = excluded.theme, preferences = excluded.preferences, updated_at = excluded.updated_at", &[user.id.clone().into(), locale.into(), theme.into(), prefs.into()]).await?;
    get_preferences(env, user).await
}

pub async fn home_counts(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    let projects = accessible_projects(env, user).await?;
    let mut open = 0i64;
    let mut assigned = 0i64;
    let mut unread = 0i64;
    for p in &projects {
        if !p.allows("work_items", "read") {
            continue;
        }
        #[derive(Deserialize)]
        struct C {
            n: i64,
        }
        let c: Option<C> = first(env, "SELECT COUNT(*) AS n FROM issue WHERE project_id = ? AND archived_at IS NULL AND column_id IN (SELECT id FROM \"column\" WHERE project_id = ? AND state_type NOT IN ('completed', 'canceled'))", &[p.project.id.into(), p.project.id.into()]).await?;
        open += c.map(|x| x.n).unwrap_or(0);
        let a: Option<C> = first(env, "SELECT COUNT(*) AS n FROM issue WHERE project_id = ? AND archived_at IS NULL AND assignee_user_id = ?", &[p.project.id.into(), user.id.clone().into()]).await?;
        assigned += a.map(|x| x.n).unwrap_or(0);
    }
    #[derive(Deserialize)]
    struct C {
        n: i64,
    }
    let c: Option<C> = first(
        env,
        "SELECT COUNT(*) AS n FROM notification WHERE user_id = ? AND read_at IS NULL",
        &[user.id.clone().into()],
    )
    .await?;
    unread += c.map(|x| x.n).unwrap_or(0);
    Ok(ApiResponse::ok(json!({
        "projects": projects.len(),
        "openIssues": open,
        "assignedToMe": assigned,
        "unreadNotifications": unread,
    })))
}

pub async fn create_notification(
    env: &Env,
    user_id: &str,
    kind: &str,
    issue_id: Option<i64>,
    project_id: Option<i64>,
    actor_user_id: Option<&str>,
    title: &str,
    body: &str,
) -> Result<(), ApiError> {
    run(env, "INSERT INTO notification (user_id, kind, issue_id, project_id, actor_user_id, title, body) VALUES (?, ?, ?, ?, ?, ?, ?)", &[user_id.into(), kind.into(), issue_id.into(), project_id.into(), actor_user_id.map(String::from).into(), title.into(), body.into()]).await?;
    Ok(())
}

pub async fn bump_inbox(env: &Env, project_id: i64, user_id: &str) -> Result<(), ApiError> {
    crate::handlers::bump_scope(env, &format!("inbox:{project_id}:{user_id}"), project_id).await
}

pub async fn push_config(env: &Env) -> ApiResponse {
    let config = crate::handlers::push::config(env);
    ApiResponse::ok(json!({ "enabled": config.enabled, "vapidPublicKey": config.public_key }))
}

pub async fn list_push_subscriptions(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        endpoint: String,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, endpoint, created_at FROM push_subscription WHERE user_id = ? ORDER BY id",
        &[user.id.clone().into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| json!({ "id": r.id, "endpoint": r.endpoint, "createdAt": r.created_at }))
            .collect::<Vec<_>>(),
    ))
}

pub async fn create_push_subscription(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    let endpoint = text_field(&body, "endpoint")
        .ok_or_else(|| ApiError::bad_request("\"endpoint\" is required"))?;
    if endpoint.chars().count() > 2000 {
        return Err(ApiError::bad_request("\"endpoint\" is too long"));
    }
    let keys = body.get("keys");
    let p256dh = keys
        .and_then(|k| k.get("p256dh"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let auth = keys
        .and_then(|k| k.get("auth"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    run(
        env,
        "INSERT INTO push_subscription (user_id, endpoint, p256dh, auth) VALUES (?, ?, ?, ?) ON CONFLICT(endpoint) DO UPDATE SET user_id = excluded.user_id, p256dh = excluded.p256dh, auth = excluded.auth",
        &[user.id.clone().into(), endpoint.clone().into(), p256dh.into(), auth.into()],
    )
    .await?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT id FROM push_subscription WHERE endpoint = ?",
        &[endpoint.clone().into()],
    )
    .await?;
    Ok(ApiResponse::created(
        json!({ "id": row.map(|r| r.id), "endpoint": endpoint }),
    ))
}

pub async fn delete_push_subscription(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req).unwrap_or_else(|_| json!({}));
    let endpoint = text_field(&body, "endpoint").or_else(|| req.query.get("endpoint").cloned());
    if let Some(endpoint) = endpoint {
        run(
            env,
            "DELETE FROM push_subscription WHERE user_id = ? AND endpoint = ?",
            &[user.id.clone().into(), endpoint.into()],
        )
        .await?;
    }
    Ok(ApiResponse::no_content())
}

pub async fn link_preview(env: &Env, req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let url = req
        .query
        .get("url")
        .cloned()
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .ok_or_else(|| ApiError::bad_request("A http(s) \"url\" is required"))?;
    #[derive(Deserialize)]
    struct Row {
        url: String,
        title: Option<String>,
        description: Option<String>,
        site_name: Option<String>,
        image: Option<String>,
        fetched_at: String,
    }
    let cached: Option<Row> = first(env, "SELECT url, title, description, site_name, image, fetched_at FROM link_preview WHERE url = ?", &[url.clone().into()]).await?;
    if let Some(r) = cached {
        return Ok(ApiResponse::ok(json!({
            "url": r.url, "title": r.title, "description": r.description, "siteName": r.site_name,
            "image": r.image, "fetchedAt": r.fetched_at,
        })));
    }
    let host = url.split('/').nth(2).unwrap_or(&url).to_string();
    run(
        env,
        "INSERT OR IGNORE INTO link_preview (url, title, site_name) VALUES (?, ?, ?)",
        &[url.clone().into(), host.clone().into(), host.into()],
    )
    .await?;
    Ok(ApiResponse::ok(json!({ "url": url })))
}

// ---------- Import / export jobs ----------

#[derive(Debug, Deserialize)]
struct ImportJobRow {
    id: i64,
    project_id: i64,
    source: String,
    status: String,
    config: String,
    total: i64,
    processed: i64,
    error: Option<String>,
    created_by_user_id: Option<String>,
    created_at: String,
    updated_at: String,
}

fn import_job_json(r: &ImportJobRow) -> Value {
    let mut config: Value = serde_json::from_str(&r.config).unwrap_or_else(|_| json!({}));
    if let Some(map) = config.as_object_mut() {
        for (key, value) in map.iter_mut() {
            let lower = key.to_lowercase();
            if lower.contains("token")
                || lower.contains("apikey")
                || lower.contains("api_key")
                || lower.contains("secret")
                || lower.contains("password")
            {
                *value = json!("***");
            }
        }
    }
    json!({
        "id": r.id, "projectId": r.project_id, "source": r.source, "status": r.status,
        "config": config, "total": r.total, "processed": r.processed, "error": r.error,
        "createdByUserId": r.created_by_user_id, "createdAt": r.created_at, "updatedAt": r.updated_at,
    })
}

const IMPORT_COLS: &str = "id, project_id, source, status, config, total, processed, error, created_by_user_id, created_at, updated_at";

pub async fn list_import_jobs(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("import_export", "read")?;
    let rows: Vec<ImportJobRow> = all(
        env,
        &format!("SELECT {IMPORT_COLS} FROM import_job WHERE project_id = ? ORDER BY id DESC"),
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(import_job_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_import_job(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("import_export", "create")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let source = text_field(&body, "source").unwrap_or_else(|| "plane".into());
    let status = "pending";
    let config = crate::secrets::encrypt_config(env, &body).to_string();
    let id = insert(env, "INSERT INTO import_job (project_id, source, status, config, created_by_user_id) VALUES (?, ?, ?, ?, ?)", &[access.project.id.into(), source.into(), status.into(), config.into(), user.id.clone().into()]).await?;
    let row: ImportJobRow = first(
        env,
        &format!("SELECT {IMPORT_COLS} FROM import_job WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("import job missing"))?;
    Ok(ApiResponse::created(import_job_json(&row)))
}

pub async fn get_import_job(env: &Env, user: &AuthUser, id: i64) -> Result<ApiResponse, ApiError> {
    let row: ImportJobRow = first(
        env,
        &format!("SELECT {IMPORT_COLS} FROM import_job WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Import job"))?;
    let access = project_access_by_id(env, user, row.project_id).await?;
    access.require("import_export", "read")?;
    Ok(ApiResponse::ok(import_job_json(&row)))
}

pub async fn set_import_job_status(
    env: &Env,
    user: &AuthUser,
    id: i64,
    status: &str,
) -> Result<ApiResponse, ApiError> {
    let row: ImportJobRow = first(
        env,
        &format!("SELECT {IMPORT_COLS} FROM import_job WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Import job"))?;
    let access = project_access_by_id(env, user, row.project_id).await?;
    access.require("import_export", "edit")?;
    run(env, "UPDATE import_job SET status = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?", &[status.into(), id.into()]).await?;
    let row: ImportJobRow = first(
        env,
        &format!("SELECT {IMPORT_COLS} FROM import_job WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Import job"))?;
    Ok(ApiResponse::ok(import_job_json(&row)))
}

pub async fn get_auto_archive(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("project_settings", "read")?;
    #[derive(Deserialize)]
    struct Row {
        value: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT value FROM project_setting WHERE project_id = ? AND key = 'auto_archive'",
        &[access.project.id.into()],
    )
    .await?;
    let value = row
        .and_then(|r| serde_json::from_str::<Value>(&r.value).ok())
        .unwrap_or_else(|| json!({ "completedDays": null, "canceledDays": null }));
    Ok(ApiResponse::ok(value))
}

pub async fn update_auto_archive(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("project_settings", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let mut out = serde_json::Map::new();
    for key in ["completedDays", "canceledDays"] {
        match body.get(key) {
            None | Some(Value::Null) => {
                out.insert(key.to_string(), Value::Null);
            }
            Some(v) => {
                let days = v
                    .as_i64()
                    .filter(|d| (1..=3650).contains(d))
                    .ok_or_else(|| {
                        ApiError::bad_request(format!(
                            "\"{key}\" must be null or an integer from 1 to 3650"
                        ))
                    })?;
                out.insert(key.to_string(), json!(days));
            }
        }
    }
    let value = Value::Object(out);
    run(
        env,
        "INSERT INTO project_setting (project_id, key, value) VALUES (?, 'auto_archive', ?) ON CONFLICT(project_id, key) DO UPDATE SET value = excluded.value",
        &[access.project.id.into(), value.to_string().into()],
    )
    .await?;
    Ok(ApiResponse::ok(value))
}

pub async fn export_project(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("import_export", "read")?;
    #[derive(Deserialize)]
    struct Col {
        id: i64,
        name: String,
        position: f64,
        state_type: String,
        wip_limit: Option<i64>,
    }
    #[derive(Deserialize)]
    struct Type {
        id: i64,
        name: String,
        icon: String,
        color: String,
        position: f64,
    }
    #[derive(Deserialize)]
    struct Label {
        id: i64,
        name: String,
        color: String,
        position: f64,
    }
    #[derive(Deserialize)]
    struct Issue {
        id: i64,
        sequence_number: i64,
        title: String,
        description: String,
        priority: Option<String>,
        column_id: i64,
        assignee_user_id: Option<String>,
        created_at: String,
        updated_at: String,
    }
    let cols: Vec<Col> = all(env, "SELECT id, name, position, state_type, wip_limit FROM \"column\" WHERE project_id = ? ORDER BY position, id", &[access.project.id.into()]).await?;
    let types: Vec<Type> = all(env, "SELECT id, name, icon, color, position FROM issue_type WHERE project_id = ? ORDER BY position, id", &[access.project.id.into()]).await?;
    let labels: Vec<Label> = all(
        env,
        "SELECT id, name, color, position FROM label WHERE project_id = ? ORDER BY position, id",
        &[access.project.id.into()],
    )
    .await?;
    let issues: Vec<Issue> = all(env, "SELECT id, sequence_number, title, description, priority, column_id, assignee_user_id, created_at, updated_at FROM issue WHERE project_id = ? ORDER BY sequence_number", &[access.project.id.into()]).await?;
    Ok(ApiResponse::ok(json!({
        "format": "itsaplan-project-export",
        "version": 1,
        "project": { "key": access.project.key, "name": access.project.name, "description": access.project.description },
        "columns": cols.into_iter().map(|c| json!({"id": c.id, "name": c.name, "position": c.position, "stateType": c.state_type, "wipLimit": c.wip_limit})).collect::<Vec<_>>(),
        "issueTypes": types.into_iter().map(|t| json!({"id": t.id, "name": t.name, "icon": t.icon, "color": t.color, "position": t.position})).collect::<Vec<_>>(),
        "labels": labels.into_iter().map(|l| json!({"id": l.id, "name": l.name, "color": l.color, "position": l.position})).collect::<Vec<_>>(),
        "issues": issues.into_iter().map(|i| json!({
            "identifier": format!("{}-{}", access.project.key, i.sequence_number), "sequenceNumber": i.sequence_number,
            "title": i.title, "description": i.description, "priority": i.priority, "columnId": i.column_id,
            "assigneeUserId": i.assignee_user_id, "createdAt": i.created_at, "updatedAt": i.updated_at,
        })).collect::<Vec<_>>(),
    })))
}

// ---------- Avatars ----------

pub async fn upload_avatar(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    const MAX_AVATAR_BYTES: usize = 2 * 1024 * 1024;
    if req.body.is_empty() {
        return Err(ApiError::bad_request("The request body is empty"));
    }
    if req.body.len() > MAX_AVATAR_BYTES {
        return Err(ApiError::bad_request("Avatars are limited to 2 MB"));
    }
    let content_type = req
        .header("content-type")
        .filter(|c| c.starts_with("image/"))
        .unwrap_or("image/png")
        .to_string();
    let bucket = crate::util::bucket(env)?;
    bucket
        .put(format!("avatars/{}", user.id), req.body.clone())
        .http_metadata(worker::HttpMetadata {
            content_type: Some(content_type.clone()),
            ..Default::default()
        })
        .execute()
        .await
        .map_err(|e| ApiError::internal(format!("R2 put: {e}")))?;
    let url = format!("/avatars/{}/raw", user.id);
    run(env, "UPDATE \"user\" SET image = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?", &[url.clone().into(), user.id.clone().into()]).await?;
    Ok(ApiResponse::ok(json!({ "url": url })))
}

pub async fn delete_avatar(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    let bucket = crate::util::bucket(env)?;
    let _ = bucket.delete(format!("avatars/{}", user.id)).await;
    run(env, "UPDATE \"user\" SET image = NULL, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?", &[user.id.clone().into()]).await?;
    Ok(ApiResponse::no_content())
}

pub async fn get_avatar_raw(env: &Env, user_id: &str) -> Result<ApiResponse, ApiError> {
    let bucket = crate::util::bucket(env)?;
    let object = bucket
        .get(format!("avatars/{user_id}"))
        .execute()
        .await
        .map_err(|e| ApiError::internal(format!("R2 get: {e}")))?
        .ok_or_else(|| ApiError::not_found("Avatar"))?;
    let content_type = object
        .http_metadata()
        .content_type
        .unwrap_or_else(|| "image/png".into());
    let body = object
        .body()
        .ok_or_else(|| ApiError::internal("avatar body missing"))?
        .bytes()
        .await
        .map_err(|e| ApiError::internal(format!("R2 body: {e}")))?;
    Ok(ApiResponse::bytes(200, &content_type, body)
        .header("x-content-type-options", "nosniff")
        .header("cache-control", "public, max-age=300"))
}

// ---------- Git repositories (settings) ----------

pub async fn list_project_repositories(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("repositories", "edit")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        repository: String,
        config: String,
        created_at: String,
    }
    let rows: Vec<Row> = all(env, "SELECT id, repository, config, created_at FROM project_repository WHERE project_id = ? ORDER BY id", &[access.project.id.into()]).await?;
    Ok(ApiResponse::ok(rows.into_iter().map(|r| json!({
        "id": r.id, "repository": r.repository,
        "config": serde_json::from_str::<Value>(&r.config).unwrap_or_else(|_| json!({})),
        "createdAt": r.created_at,
    })).collect::<Vec<_>>()))
}

pub async fn connect_project_repository(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("repositories", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let repository = require_text(
        "repository",
        &text_field(&body, "repository").unwrap_or_default(),
        1,
        200,
    )?;
    let config = body.get("config").cloned().unwrap_or(json!({})).to_string();
    run(
        env,
        "INSERT INTO project_repository (project_id, repository, config) VALUES (?, ?, ?) ON CONFLICT(project_id, repository) DO UPDATE SET config = excluded.config",
        &[access.project.id.into(), repository.clone().into(), config.into()],
    )
    .await?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT id FROM project_repository WHERE project_id = ? AND repository = ?",
        &[access.project.id.into(), repository.clone().into()],
    )
    .await?;
    Ok(ApiResponse::created(
        json!({ "id": row.map(|r| r.id), "repository": repository }),
    ))
}

pub async fn disconnect_project_repository(
    env: &Env,
    access: &ProjectAccess,
    repo_id: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("repositories", "edit")?;
    let result = run(
        env,
        "DELETE FROM project_repository WHERE id = ? AND project_id = ?",
        &[repo_id.into(), access.project.id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Repository"));
    }
    Ok(ApiResponse::no_content())
}

// ---------- Project template preview/import helpers ----------

pub async fn template_preview(req: &HttpReq) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    let config = body.get("config").cloned().unwrap_or_else(|| body.clone());
    let columns = config
        .get("columns")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let labels = config
        .get("labels")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let issue_types = config
        .get("issueTypes")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    Ok(ApiResponse::ok(json!({
        "columns": columns, "labels": labels, "issueTypes": issue_types,
        "name": body.get("name").cloned().unwrap_or(Value::Null),
    })))
}

// ---------- Agents ----------

#[derive(Debug, Deserialize)]
struct AgentRow {
    id: i64,
    team_id: i64,
    name: String,
    description: String,
    provider: String,
    model: String,
    instructions: String,
    avatar_url: Option<String>,
    enabled: i64,
    api_key_prefix: Option<String>,
    created_at: String,
    updated_at: String,
}

fn agent_json(r: &AgentRow) -> Value {
    json!({
        "id": r.id, "teamId": r.team_id, "name": r.name, "description": r.description,
        "provider": r.provider, "model": r.model, "instructions": r.instructions,
        "avatarUrl": r.avatar_url, "enabled": r.enabled != 0, "apiKeyPrefix": r.api_key_prefix,
        "createdAt": r.created_at, "updatedAt": r.updated_at,
    })
}

const AGENT_COLS: &str = "id, team_id, name, description, provider, model, instructions, avatar_url, enabled, api_key_prefix, created_at, updated_at";

async fn require_team_manager(env: &Env, user: &AuthUser, team_id: i64) -> Result<(), ApiError> {
    let team = crate::access::team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    if workspace_role(env, user, team.workspace_id)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let role = crate::access::team_role(env, user, team_id).await?;
    if matches!(role.as_deref(), Some("owner") | Some("manager")) {
        return Ok(());
    }
    Err(ApiError::forbidden(
        "You do not have permission to manage agents on this team",
    ))
}

pub async fn list_team_agents(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    let team = crate::access::team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let ws = workspace_role(env, user, team.workspace_id).await?;
    let role = crate::access::team_role(env, user, team_id).await?;
    if ws.is_none() && role.is_none() {
        return Err(ApiError::forbidden("You do not have access to this team"));
    }
    let rows: Vec<AgentRow> = all(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE team_id = ? ORDER BY id"),
        &[team_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(agent_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_agent(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let body = body_json(req)?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let description =
        require_optional_text("description", &text_field(&body, "description"), 2000)?
            .unwrap_or_default();
    let provider = text_field(&body, "provider").unwrap_or_else(|| "openai".into());
    let model = text_field(&body, "model").unwrap_or_default();
    let instructions =
        require_optional_text("instructions", &text_field(&body, "instructions"), 20_000)?
            .unwrap_or_default();
    let id = insert(env, "INSERT INTO agent (team_id, name, description, provider, model, instructions) VALUES (?, ?, ?, ?, ?, ?)", &[team_id.into(), name.into(), description.into(), provider.into(), model.into(), instructions.into()]).await?;
    let row: AgentRow = first(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("agent missing"))?;
    Ok(ApiResponse::created(agent_json(&row)))
}

pub async fn get_agent(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    agent_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let row: Option<AgentRow> = first(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE id = ? AND team_id = ?"),
        &[agent_id.into(), team_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Agent"))?;
    Ok(ApiResponse::ok(agent_json(&row)))
}

pub async fn update_agent(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    agent_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let row: Option<AgentRow> = first(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE id = ? AND team_id = ?"),
        &[agent_id.into(), team_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Agent"))?;
    let body = body_json(req)?;
    let name = match text_field(&body, "name") {
        Some(n) => require_text("name", &n, 1, 120)?,
        None => row.name,
    };
    let description = match text_field(&body, "description") {
        Some(d) => require_optional_text("description", &Some(d), 2000)?.unwrap_or_default(),
        None => row.description,
    };
    let provider = text_field(&body, "provider").unwrap_or(row.provider);
    let model = text_field(&body, "model").unwrap_or(row.model);
    let instructions = match text_field(&body, "instructions") {
        Some(i) => require_optional_text("instructions", &Some(i), 20_000)?.unwrap_or_default(),
        None => row.instructions,
    };
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(row.enabled != 0);
    run(env, "UPDATE agent SET name = ?, description = ?, provider = ?, model = ?, instructions = ?, enabled = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?", &[name.into(), description.into(), provider.into(), model.into(), instructions.into(), enabled.into(), agent_id.into()]).await?;
    let row: AgentRow = first(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE id = ?"),
        &[agent_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Agent"))?;
    Ok(ApiResponse::ok(agent_json(&row)))
}

pub async fn delete_agent(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    agent_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let result = run(
        env,
        "DELETE FROM agent WHERE id = ? AND team_id = ?",
        &[agent_id.into(), team_id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Agent"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn regenerate_agent_key(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    agent_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let token = format!("ak_{}", crate::util::new_token(24)?);
    let prefix: String = token.chars().take(11).collect();
    let hash = crate::auth::sha256_hex(token.as_bytes());
    let result = run(
        env,
        "UPDATE agent SET api_key_hash = ?, api_key_prefix = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ? AND team_id = ?",
        &[hash.into(), prefix.clone().into(), agent_id.into(), team_id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Agent"));
    }
    Ok(ApiResponse::ok(
        json!({ "apiKey": token, "apiKeyPrefix": prefix }),
    ))
}

pub async fn set_agent_projects(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    agent_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let exists: Option<AgentRow> = first(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE id = ? AND team_id = ?"),
        &[agent_id.into(), team_id.into()],
    )
    .await?;
    if exists.is_none() {
        return Err(ApiError::not_found("Agent"));
    }
    let body = body_json(req)?;
    let ids = body
        .get("projectIds")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    run(
        env,
        "DELETE FROM agent_project WHERE agent_id = ?",
        &[agent_id.into()],
    )
    .await?;
    for idv in ids {
        if let Some(pid) = idv.as_i64() {
            run(
                env,
                "INSERT OR IGNORE INTO agent_project (agent_id, project_id) VALUES (?, ?)",
                &[agent_id.into(), pid.into()],
            )
            .await?;
        }
    }
    Ok(ApiResponse::no_content())
}

pub async fn list_workspace_agents(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    let rows: Vec<AgentRow> = all(env, &format!("SELECT {AGENT_COLS} FROM agent a JOIN team t ON t.id = a.team_id WHERE t.workspace_id = ? ORDER BY a.id"), &[workspace_id.into()]).await?;
    Ok(ApiResponse::ok(
        rows.iter().map(agent_json).collect::<Vec<_>>(),
    ))
}

pub async fn list_accessible_agents(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let project_filter = req
        .query
        .get("projectId")
        .and_then(|v| v.parse::<i64>().ok());
    let projects = accessible_projects(env, user).await?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in projects {
        if let Some(pf) = project_filter {
            if p.project.id != pf {
                continue;
            }
        }
        let rows: Vec<AgentRow> = all(
            env,
            &format!(
                "SELECT {AGENT_COLS} FROM agent WHERE team_id = ? AND enabled = 1 ORDER BY id"
            ),
            &[p.project.team_id.into()],
        )
        .await?;
        for r in rows {
            if seen.insert(r.id) {
                let mut v = agent_json(&r);
                v["projectKey"] = json!(p.path_key());
                out.push(v);
            }
        }
    }
    Ok(ApiResponse::ok(out))
}

pub async fn options_agents_project(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("ai_agents", "read")?;
    let rows: Vec<AgentRow> = all(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE team_id = ? ORDER BY id"),
        &[access.project.team_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter()
            .map(
                |r| json!({ "id": r.id, "name": r.name, "provider": r.provider, "model": r.model }),
            )
            .collect::<Vec<_>>(),
    ))
}

pub async fn send_agent_chat(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    agent_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("ai_agents", "read")?;
    let agent: Option<AgentRow> = first(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE id = ? AND team_id = ?"),
        &[agent_id.into(), access.project.team_id.into()],
    )
    .await?;
    if agent.is_none() {
        return Err(ApiError::not_found("Agent"));
    }
    let body = body_json(req)?;
    let content = require_text(
        "content",
        &text_field(&body, "content")
            .or_else(|| text_field(&body, "message"))
            .unwrap_or_default(),
        1,
        20_000,
    )?;
    let id = insert(env, "INSERT INTO agent_chat_message (agent_id, project_id, user_id, role, content, status) VALUES (?, ?, ?, 'user', ?, 'queued')", &[agent_id.into(), access.project.id.into(), user.id.clone().into(), content.into()]).await?;
    Ok(ApiResponse::created(json!({
        "id": id, "agentId": agent_id, "projectId": access.project.id, "status": "queued",
    })))
}

pub async fn list_agent_chat(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    agent_id: i64,
) -> Result<ApiResponse, ApiError> {
    let _ = user;
    access.require("ai_agents", "read")?;
    let agent: Option<AgentRow> = first(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE id = ? AND team_id = ?"),
        &[agent_id.into(), access.project.team_id.into()],
    )
    .await?;
    if agent.is_none() {
        return Err(ApiError::not_found("Agent"));
    }
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        role: String,
        content: String,
        status: String,
        created_at: String,
    }
    let rows: Vec<Row> = all(env, "SELECT id, role, content, status, created_at FROM agent_chat_message WHERE agent_id = ? AND project_id = ? ORDER BY id", &[agent_id.into(), access.project.id.into()]).await?;
    Ok(ApiResponse::ok(rows.into_iter().map(|r| json!({
        "id": r.id, "role": r.role, "content": r.content, "status": r.status, "createdAt": r.created_at
    })).collect::<Vec<_>>()))
}

pub async fn agent_run_ack(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    agent_id: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("ai_agents", "create")?;
    access.ensure_writable()?;
    let agent: Option<AgentRow> = first(
        env,
        &format!("SELECT {AGENT_COLS} FROM agent WHERE id = ? AND team_id = ?"),
        &[agent_id.into(), access.project.team_id.into()],
    )
    .await?;
    if agent.is_none() {
        return Err(ApiError::not_found("Agent"));
    }
    let id = insert(env, "INSERT INTO agent_chat_message (agent_id, project_id, user_id, role, content, status) VALUES (?, ?, ?, 'system', 'Run requested', 'queued')", &[agent_id.into(), access.project.id.into(), user.id.clone().into()]).await?;
    Ok(ApiResponse::created(
        json!({ "id": id, "status": "queued", "agentId": agent_id }),
    ))
}

pub async fn list_team_skills(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    let team = crate::access::team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let ws = workspace_role(env, user, team.workspace_id).await?;
    let role = crate::access::team_role(env, user, team_id).await?;
    if ws.is_none() && role.is_none() {
        return Err(ApiError::forbidden("You do not have access to this team"));
    }
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        description: String,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, name, description, created_at FROM agent_skill WHERE team_id = ? ORDER BY id",
        &[team_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(rows.into_iter().map(|r| json!({
        "id": r.id, "name": r.name, "description": r.description, "createdAt": r.created_at
    })).collect::<Vec<_>>()))
}

pub async fn create_agent_skill(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let body = body_json(req)?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let description =
        require_optional_text("description", &text_field(&body, "description"), 2000)?
            .unwrap_or_default();
    let content = require_optional_text("content", &text_field(&body, "content"), 100_000)?
        .unwrap_or_default();
    let id = insert(
        env,
        "INSERT INTO agent_skill (team_id, name, description, content) VALUES (?, ?, ?, ?)",
        &[
            team_id.into(),
            name.clone().into(),
            description.into(),
            content.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(
        json!({ "id": id, "teamId": team_id, "name": name }),
    ))
}

pub async fn update_agent_skill(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    skill_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let body = body_json(req)?;
    if let Some(name) = text_field(&body, "name") {
        let name = require_text("name", &name, 1, 120)?;
        run(
            env,
            "UPDATE agent_skill SET name = ? WHERE id = ? AND team_id = ?",
            &[name.into(), skill_id.into(), team_id.into()],
        )
        .await?;
    }
    if let Some(description) = text_field(&body, "description") {
        let description =
            require_optional_text("description", &Some(description), 2000)?.unwrap_or_default();
        run(
            env,
            "UPDATE agent_skill SET description = ? WHERE id = ? AND team_id = ?",
            &[description.into(), skill_id.into(), team_id.into()],
        )
        .await?;
    }
    if let Some(content) = text_field(&body, "content") {
        let content =
            require_optional_text("content", &Some(content), 100_000)?.unwrap_or_default();
        run(
            env,
            "UPDATE agent_skill SET content = ? WHERE id = ? AND team_id = ?",
            &[content.into(), skill_id.into(), team_id.into()],
        )
        .await?;
    }
    Ok(ApiResponse::ok(
        json!({ "id": skill_id, "teamId": team_id }),
    ))
}

pub async fn delete_agent_skill(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    skill_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_manager(env, user, team_id).await?;
    let result = run(
        env,
        "DELETE FROM agent_skill WHERE id = ? AND team_id = ?",
        &[skill_id.into(), team_id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Agent skill"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn list_project_schedules(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("agent_schedules", "read")?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        agent_id: i64,
        project_id: Option<i64>,
        name: String,
        prompt: String,
        cron: String,
        timezone: String,
        enabled: i64,
        last_run_at: Option<String>,
        next_run_at: Option<String>,
        created_at: String,
    }
    let rows: Vec<Row> = all(env, "SELECT id, agent_id, project_id, name, prompt, cron, timezone, enabled, last_run_at, next_run_at, created_at FROM agent_schedule WHERE project_id = ? ORDER BY id", &[access.project.id.into()]).await?;
    Ok(ApiResponse::ok(rows.into_iter().map(|r| json!({
        "id": r.id, "agentId": r.agent_id, "projectId": r.project_id, "name": r.name, "prompt": r.prompt,
        "cron": r.cron, "timezone": r.timezone, "enabled": r.enabled != 0, "lastRunAt": r.last_run_at,
        "nextRunAt": r.next_run_at, "createdAt": r.created_at,
    })).collect::<Vec<_>>()))
}

pub async fn create_project_schedule(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("agent_schedules", "create")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let agent_id = body
        .get("agentId")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| ApiError::bad_request("\"agentId\" is required"))?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let prompt =
        require_optional_text("prompt", &text_field(&body, "prompt"), 10_000)?.unwrap_or_default();
    let cron = text_field(&body, "cron").unwrap_or_else(|| "0 9 * * 1".into());
    let timezone = text_field(&body, "timezone").unwrap_or_else(|| "UTC".into());
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let next_run = crate::handlers::background::next_run_iso(&cron);
    let id = insert(env, "INSERT INTO agent_schedule (agent_id, project_id, name, prompt, cron, timezone, enabled, next_run_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", &[agent_id.into(), access.project.id.into(), name.into(), prompt.into(), cron.clone().into(), timezone.into(), enabled.into(), next_run.into()]).await?;
    Ok(ApiResponse::created(
        json!({ "id": id, "agentId": agent_id, "projectId": access.project.id }),
    ))
}

pub async fn update_project_schedule(
    env: &Env,
    access: &ProjectAccess,
    schedule_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("agent_schedules", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    if let Some(name) = text_field(&body, "name") {
        let name = require_text("name", &name, 1, 120)?;
        run(
            env,
            "UPDATE agent_schedule SET name = ? WHERE id = ? AND project_id = ?",
            &[name.into(), schedule_id.into(), access.project.id.into()],
        )
        .await?;
    }
    if let Some(prompt) = text_field(&body, "prompt") {
        let prompt = require_optional_text("prompt", &Some(prompt), 10_000)?.unwrap_or_default();
        run(
            env,
            "UPDATE agent_schedule SET prompt = ? WHERE id = ? AND project_id = ?",
            &[prompt.into(), schedule_id.into(), access.project.id.into()],
        )
        .await?;
    }
    if let Some(cron) = text_field(&body, "cron") {
        let next_run = crate::handlers::background::next_run_iso(&cron);
        run(
            env,
            "UPDATE agent_schedule SET cron = ?, next_run_at = ? WHERE id = ? AND project_id = ?",
            &[
                cron.into(),
                next_run.into(),
                schedule_id.into(),
                access.project.id.into(),
            ],
        )
        .await?;
    }
    if let Some(enabled) = body.get("enabled").and_then(|v| v.as_bool()) {
        run(
            env,
            "UPDATE agent_schedule SET enabled = ? WHERE id = ? AND project_id = ?",
            &[enabled.into(), schedule_id.into(), access.project.id.into()],
        )
        .await?;
    }
    Ok(ApiResponse::ok(
        json!({ "id": schedule_id, "projectId": access.project.id }),
    ))
}

pub async fn delete_project_schedule(
    env: &Env,
    access: &ProjectAccess,
    schedule_id: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("agent_schedules", "delete")?;
    access.ensure_writable()?;
    let result = run(
        env,
        "DELETE FROM agent_schedule WHERE id = ? AND project_id = ?",
        &[schedule_id.into(), access.project.id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Schedule"));
    }
    Ok(ApiResponse::no_content())
}

// ---------- Analytics ----------

pub async fn analytics_stats(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    #[derive(Deserialize)]
    struct Counts {
        total: i64,
        open: i64,
        completed: i64,
        canceled: i64,
        archived: i64,
    }
    let pid = access.project.id;
    let c: Option<Counts> = first(
        env,
        "SELECT COUNT(*) AS total, COALESCE(SUM(CASE WHEN i.archived_at IS NULL AND c.state_type NOT IN ('completed','canceled') THEN 1 ELSE 0 END), 0) AS open, COALESCE(SUM(CASE WHEN i.archived_at IS NULL AND c.state_type = 'completed' THEN 1 ELSE 0 END), 0) AS completed, COALESCE(SUM(CASE WHEN i.archived_at IS NULL AND c.state_type = 'canceled' THEN 1 ELSE 0 END), 0) AS canceled, COALESCE(SUM(CASE WHEN i.archived_at IS NOT NULL THEN 1 ELSE 0 END), 0) AS archived FROM issue i JOIN \"column\" c ON c.id = i.column_id WHERE i.project_id = ?",
        &[pid.into()],
    ).await?;
    let c = c.unwrap_or(Counts {
        total: 0,
        open: 0,
        completed: 0,
        canceled: 0,
        archived: 0,
    });
    Ok(ApiResponse::ok(json!({
        "total": c.total, "open": c.open, "completed": c.completed, "canceled": c.canceled, "archived": c.archived,
    })))
}

pub async fn analytics_breakdown(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    #[derive(Deserialize)]
    struct Row {
        name: String,
        count: i64,
    }
    let pid = access.project.id;
    let by_priority: Vec<Row> = all(env, "SELECT COALESCE(priority, 'none') AS name, COUNT(*) AS count FROM issue WHERE project_id = ? AND archived_at IS NULL GROUP BY priority", &[pid.into()]).await?;
    let by_column: Vec<Row> = all(env, "SELECT c.name AS name, COUNT(i.id) AS count FROM \"column\" c LEFT JOIN issue i ON i.column_id = c.id AND i.archived_at IS NULL WHERE c.project_id = ? GROUP BY c.id, c.name ORDER BY c.position", &[pid.into()]).await?;
    let by_assignee: Vec<Row> = all(env, "SELECT COALESCE(assignee_user_id, 'unassigned') AS name, COUNT(*) AS count FROM issue WHERE project_id = ? AND archived_at IS NULL GROUP BY assignee_user_id", &[pid.into()]).await?;
    let by_type: Vec<Row> = all(env, "SELECT COALESCE(t.name, 'none') AS name, COUNT(*) AS count FROM issue i LEFT JOIN issue_type t ON t.id = i.type_id WHERE i.project_id = ? AND i.archived_at IS NULL GROUP BY t.name", &[pid.into()]).await?;
    Ok(ApiResponse::ok(json!({
        "byPriority": by_priority.into_iter().map(|r| json!({"name": r.name, "count": r.count})).collect::<Vec<_>>(),
        "byColumn": by_column.into_iter().map(|r| json!({"name": r.name, "count": r.count})).collect::<Vec<_>>(),
        "byAssignee": by_assignee.into_iter().map(|r| json!({"name": r.name, "count": r.count})).collect::<Vec<_>>(),
        "byType": by_type.into_iter().map(|r| json!({"name": r.name, "count": r.count})).collect::<Vec<_>>(),
    })))
}

pub async fn analytics_pulse(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let days = query_i64(req, "days")?.unwrap_or(14).clamp(1, 90);
    #[derive(Deserialize)]
    struct Row {
        day: String,
        created: i64,
        completed: i64,
    }
    let pid = access.project.id;
    let rows: Vec<Row> = all(
        env,
        "SELECT substr(i.created_at, 1, 10) AS day, COUNT(*) AS created, SUM(CASE WHEN c.state_type = 'completed' THEN 1 ELSE 0 END) AS completed FROM issue i JOIN \"column\" c ON c.id = i.column_id WHERE i.project_id = ? AND i.created_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?) GROUP BY day ORDER BY day",
        &[pid.into(), format!("-{days} days").into()],
    ).await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| json!({"day": r.day, "created": r.created, "completed": r.completed}))
            .collect::<Vec<_>>(),
    ))
}

pub async fn analytics_activity(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let limit = crate::util::page_limit(req, 50, 100);
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        issue_id: i64,
        actor_user_id: Option<String>,
        action: String,
        subject: Option<String>,
        payload: Option<String>,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT a.id, a.issue_id, a.actor_user_id, a.action, a.subject, a.payload, a.created_at FROM issue_activity a JOIN issue i ON i.id = a.issue_id WHERE i.project_id = ? ORDER BY a.id DESC LIMIT ?",
        &[access.project.id.into(), limit.into()],
    ).await?;
    Ok(ApiResponse::ok(rows.into_iter().map(|r| json!({
        "id": r.id, "issueId": r.issue_id, "actorUserId": r.actor_user_id, "action": r.action,
        "subject": r.subject, "payload": r.payload.and_then(|p| serde_json::from_str::<Value>(&p).ok()),
        "createdAt": r.created_at,
    })).collect::<Vec<_>>()))
}

pub async fn analytics_throughput(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let days = query_i64(req, "days")?.unwrap_or(14).clamp(1, 90);
    #[derive(Deserialize)]
    struct Row {
        day: String,
        completed: i64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT substr(i.updated_at, 1, 10) AS day, COUNT(*) AS completed FROM issue i JOIN \"column\" c ON c.id = i.column_id WHERE i.project_id = ? AND c.state_type = 'completed' AND i.updated_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?) GROUP BY day ORDER BY day",
        &[access.project.id.into(), format!("-{days} days").into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| json!({ "day": r.day, "completed": r.completed }))
            .collect::<Vec<_>>(),
    ))
}

pub async fn analytics_burnup(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let days = query_i64(req, "days")?.unwrap_or(30).clamp(1, 180);
    #[derive(Deserialize)]
    struct Row {
        day: String,
        n: i64,
    }
    let created: Vec<Row> = all(
        env,
        "SELECT substr(created_at, 1, 10) AS day, COUNT(*) AS n FROM issue WHERE project_id = ? AND created_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?) GROUP BY day ORDER BY day",
        &[access.project.id.into(), format!("-{days} days").into()],
    )
    .await?;
    let completed: Vec<Row> = all(
        env,
        "SELECT substr(i.updated_at, 1, 10) AS day, COUNT(*) AS n FROM issue i JOIN \"column\" c ON c.id = i.column_id WHERE i.project_id = ? AND c.state_type = 'completed' AND i.updated_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?) GROUP BY day ORDER BY day",
        &[access.project.id.into(), format!("-{days} days").into()],
    )
    .await?;
    let mut days_list: Vec<String> = created
        .iter()
        .chain(completed.iter())
        .map(|r| r.day.clone())
        .collect();
    days_list.sort();
    days_list.dedup();
    let mut total_created = 0i64;
    let mut total_completed = 0i64;
    let mut out = Vec::new();
    for day in days_list {
        total_created += created
            .iter()
            .filter(|r| r.day == day)
            .map(|r| r.n)
            .sum::<i64>();
        total_completed += completed
            .iter()
            .filter(|r| r.day == day)
            .map(|r| r.n)
            .sum::<i64>();
        out.push(json!({
            "day": day, "created": total_created, "completed": total_completed
        }));
    }
    Ok(ApiResponse::ok(out))
}

pub async fn analytics_agent_runs(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let limit = crate::util::page_limit(req, 50, 100);
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        agent_id: i64,
        role: String,
        content: String,
        status: String,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, agent_id, role, content, status, created_at FROM agent_chat_message WHERE project_id = ? AND role IN ('user', 'system', 'assistant') ORDER BY id DESC LIMIT ?",
        &[access.project.id.into(), limit.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.id, "agentId": r.agent_id, "role": r.role,
                    "content": r.content, "status": r.status, "createdAt": r.created_at,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

pub async fn analytics_agent_workload(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    #[derive(Deserialize)]
    struct Row {
        agent_id: i64,
        name: String,
        runs: i64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT m.agent_id AS agent_id, COALESCE(a.name, 'Agent') AS name, COUNT(*) AS runs FROM agent_chat_message m LEFT JOIN agent a ON a.id = m.agent_id WHERE m.project_id = ? AND m.role IN ('user', 'system') GROUP BY m.agent_id, a.name ORDER BY runs DESC",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| json!({ "agentId": r.agent_id, "name": r.name, "runs": r.runs }))
            .collect::<Vec<_>>(),
    ))
}

pub async fn analytics_agent_run_stats(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    #[derive(Deserialize)]
    struct Row {
        status: String,
        n: i64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT status, COUNT(*) AS n FROM agent_chat_message WHERE project_id = ? AND role IN ('user', 'system') GROUP BY status",
        &[access.project.id.into()],
    )
    .await?;
    let mut counts = json!({});
    let mut total = 0i64;
    for row in rows {
        total += row.n;
        counts[&row.status] = json!(row.n);
    }
    let mut out = counts.as_object().cloned().unwrap_or_default();
    out.insert("total".into(), json!(total));
    Ok(ApiResponse::ok(Value::Object(out)))
}

pub async fn analytics_webhook_stats(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    #[derive(Deserialize)]
    struct Row {
        status: String,
        n: i64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT d.status AS status, COUNT(*) AS n FROM webhook_delivery d JOIN webhook w ON w.id = d.webhook_id WHERE w.project_id = ? GROUP BY d.status",
        &[access.project.id.into()],
    )
    .await?;
    let mut total = 0i64;
    let mut delivered = 0i64;
    let mut failed = 0i64;
    for row in rows {
        total += row.n;
        if row.status == "delivered" || row.status == "success" {
            delivered += row.n;
        } else {
            failed += row.n;
        }
    }
    Ok(ApiResponse::ok(json!({
        "total": total, "delivered": delivered, "failed": failed
    })))
}

// ---------- Project settings ----------

pub async fn get_project_settings(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("project_settings", "read")?;
    #[derive(Deserialize)]
    struct Row {
        key: String,
        value: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT key, value FROM project_setting WHERE project_id = ? ORDER BY key",
        &[access.project.id.into()],
    )
    .await?;
    let mut out = serde_json::Map::new();
    for row in rows {
        let value: Value = serde_json::from_str(&row.value).unwrap_or(Value::String(row.value));
        out.insert(row.key, value);
    }
    Ok(ApiResponse::ok(Value::Object(out)))
}

pub async fn set_project_settings(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("project_settings", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let Value::Object(map) = body else {
        return Err(ApiError::bad_request("Expected a JSON object"));
    };
    for (key, value) in map {
        if key.is_empty() || key.chars().count() > 80 {
            return Err(ApiError::bad_request("Invalid setting key"));
        }
        run(
            env,
            "INSERT INTO project_setting (project_id, key, value) VALUES (?, ?, ?) ON CONFLICT(project_id, key) DO UPDATE SET value = excluded.value",
            &[
                access.project.id.into(),
                key.into(),
                value.to_string().into(),
            ],
        )
        .await?;
    }
    get_project_settings(env, access).await
}

pub fn unused_text_field(body: &Value) -> Option<String> {
    body.get("name").and_then(|v| v.as_str()).map(String::from)
}

pub async fn resolve_key(env: &Env, user: &AuthUser, key: &str) -> Result<ProjectAccess, ApiError> {
    resolve_project_key(env, user, key).await
}
