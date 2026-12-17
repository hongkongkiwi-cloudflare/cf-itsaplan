use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::Env;

use crate::access::{
    accessible_projects, require_workspace, team_by_id, team_role, workspace_role, ProjectAccess,
    TeamRow,
};
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::handlers::{find_user_by_email, find_user_by_id, one_of, UserLookupRow};
use crate::util::{
    all, changes, first, insert, new_token, parse_json, require_optional_text, require_text, run,
    slugify, ApiResponse, Val,
};
use crate::HttpReq;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDto {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub color: Option<String>,
    pub team_creation: String,
    pub sharing_enabled: bool,
    pub sharing_teams_only: bool,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
struct WorkspaceRow {
    id: i64,
    name: String,
    slug: String,
    color: Option<String>,
    team_creation: String,
    sharing_enabled: i64,
    sharing_teams_only: i64,
    created_at: String,
}

impl From<WorkspaceRow> for WorkspaceDto {
    fn from(r: WorkspaceRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            slug: r.slug,
            color: r.color,
            team_creation: r.team_creation,
            sharing_enabled: r.sharing_enabled != 0,
            sharing_teams_only: r.sharing_teams_only != 0,
            created_at: r.created_at,
        }
    }
}

const WORKSPACE_COLS: &str =
    "id, name, slug, color, team_creation, sharing_enabled, sharing_teams_only, created_at";

async fn unique_workspace_slug(env: &Env, base: &str) -> Result<String, ApiError> {
    let base = slugify(base);
    let mut candidate = base.clone();
    let mut n = 2;
    loop {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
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

pub async fn list_workspaces(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        name: String,
        slug: String,
        color: Option<String>,
        team_creation: String,
        sharing_enabled: i64,
        sharing_teams_only: i64,
        created_at: String,
        role: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT w.id, w.name, w.slug, w.color, w.team_creation, w.sharing_enabled, w.sharing_teams_only, w.created_at, wm.role AS role FROM workspace w JOIN workspace_manager wm ON wm.workspace_id = w.id WHERE wm.user_id = ? ORDER BY w.id",
        &[user.id.clone().into()],
    )
    .await?;
    let items: Vec<_> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "slug": r.slug,
                "color": r.color,
                "teamCreation": r.team_creation,
                "sharingEnabled": r.sharing_enabled != 0,
                "sharingTeamsOnly": r.sharing_teams_only != 0,
                "createdAt": r.created_at,
                "role": r.role,
                "locked": false,
            })
        })
        .collect();
    Ok(ApiResponse::ok(items))
}

#[derive(Debug, Deserialize)]
struct CreateWorkspaceBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    color: Option<String>,
}

pub async fn create_workspace(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let body: CreateWorkspaceBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 120)?;
    let base = match &body.slug {
        Some(slug) if !slug.trim().is_empty() => slugify(slug),
        _ => slugify(&name),
    };
    let slug = unique_workspace_slug(env, &base).await?;
    let color = require_optional_text("color", &body.color, 16)?;
    let id = insert(
        env,
        "INSERT INTO workspace (name, slug, color) VALUES (?, ?, ?)",
        &[
            name.clone().into(),
            slug.clone().into(),
            color.clone().into(),
        ],
    )
    .await?;
    run(
        env,
        "INSERT INTO workspace_manager (workspace_id, user_id, role) VALUES (?, ?, 'owner')",
        &[id.into(), user.id.clone().into()],
    )
    .await?;
    let row: Option<WorkspaceRow> = first(
        env,
        &format!("SELECT {WORKSPACE_COLS} FROM workspace WHERE id = ?"),
        &[id.into()],
    )
    .await?;
    let dto = WorkspaceDto::from(row.ok_or_else(|| ApiError::internal("workspace missing"))?);
    Ok(ApiResponse::json(
        201,
        &json!({ "workspace": dto, "role": "owner" }),
    ))
}

pub async fn get_workspace(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<ApiResponse, ApiError> {
    let role = require_workspace(env, user, workspace_id).await?;
    let row: Option<WorkspaceRow> = first(
        env,
        &format!("SELECT {WORKSPACE_COLS} FROM workspace WHERE id = ?"),
        &[workspace_id.into()],
    )
    .await?;
    let workspace = WorkspaceDto::from(row.ok_or_else(|| ApiError::not_found("Workspace"))?);

    #[derive(Deserialize)]
    struct ManagerRow {
        user_id: String,
        role: String,
        name: String,
        email: String,
        image: Option<String>,
        created_at: String,
    }
    let managers: Vec<ManagerRow> = all(
        env,
        "SELECT wm.user_id, wm.role, u.name, u.email, u.image, wm.created_at FROM workspace_manager wm JOIN \"user\" u ON u.id = wm.user_id WHERE wm.workspace_id = ? ORDER BY wm.created_at",
        &[workspace_id.into()],
    )
    .await?;
    let managers: Vec<_> = managers
        .into_iter()
        .map(|m| {
            json!({
                "userId": m.user_id,
                "role": m.role,
                "name": m.name,
                "email": m.email,
                "image": m.image,
                "createdAt": m.created_at,
            })
        })
        .collect();

    #[derive(Deserialize)]
    struct TeamRowDto {
        id: i64,
        name: String,
        slug: Option<String>,
        created_at: String,
    }
    let teams: Vec<TeamRowDto> = all(
        env,
        "SELECT id, name, slug, created_at FROM team WHERE workspace_id = ? ORDER BY id",
        &[workspace_id.into()],
    )
    .await?;
    let teams: Vec<_> = teams
        .into_iter()
        .map(|t| {
            json!({
                "id": t.id,
                "name": t.name,
                "slug": t.slug,
                "createdAt": t.created_at,
            })
        })
        .collect();

    Ok(ApiResponse::ok(json!({
        "workspace": workspace,
        "role": role,
        "managers": managers,
        "teams": teams,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateWorkspaceBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    team_creation: Option<String>,
}

pub async fn update_workspace(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let role = require_workspace(env, user, workspace_id).await?;
    if role != "owner" {
        return Err(ApiError::forbidden(
            "Only the workspace owner can change it",
        ));
    }
    let body: UpdateWorkspaceBody = parse_json(&req.body)?;
    let current: Option<WorkspaceRow> = first(
        env,
        &format!("SELECT {WORKSPACE_COLS} FROM workspace WHERE id = ?"),
        &[workspace_id.into()],
    )
    .await?;
    let current = current.ok_or_else(|| ApiError::not_found("Workspace"))?;

    let name = match body.name {
        Some(v) => require_text("name", &v, 1, 120)?,
        None => current.name,
    };
    let color = match body.color {
        Some(v) => require_optional_text("color", &Some(v), 16)?,
        None => current.color,
    };
    let team_creation = match body.team_creation {
        Some(v) => one_of("teamCreation", &v, &["owner", "managers", "members"])?,
        None => current.team_creation,
    };
    run(
        env,
        "UPDATE workspace SET name = ?, color = ?, team_creation = ? WHERE id = ?",
        &[
            name.into(),
            Val::from(color),
            team_creation.into(),
            workspace_id.into(),
        ],
    )
    .await?;
    let row: Option<WorkspaceRow> = first(
        env,
        &format!("SELECT {WORKSPACE_COLS} FROM workspace WHERE id = ?"),
        &[workspace_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(WorkspaceDto::from(
        row.ok_or_else(|| ApiError::internal("workspace missing"))?,
    )))
}

#[derive(Debug, Deserialize)]
struct AddManagerBody {
    #[serde(default)]
    email: String,
    #[serde(default)]
    role: Option<String>,
}

pub async fn add_workspace_manager(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let role = require_workspace(env, user, workspace_id).await?;
    if role != "owner" {
        return Err(ApiError::forbidden(
            "Only the workspace owner can add managers",
        ));
    }
    let body: AddManagerBody = parse_json(&req.body)?;
    let email = body.email.trim().to_lowercase();
    let target = find_user_by_email(env, &email)
        .await?
        .ok_or_else(|| ApiError::not_found("User"))?;
    let new_role = one_of(
        "role",
        body.role.as_deref().unwrap_or("admin"),
        &["admin", "owner"],
    )?;
    if new_role == "owner" {
        // Keep one owner per workspace.
        run(
            env,
            "UPDATE workspace_manager SET role = 'admin' WHERE workspace_id = ? AND role = 'owner' AND user_id != ?",
            &[workspace_id.into(), target.id.clone().into()],
        )
        .await?;
    }
    run(
        env,
        "INSERT INTO workspace_manager (workspace_id, user_id, role) VALUES (?, ?, ?) ON CONFLICT(workspace_id, user_id) DO UPDATE SET role = excluded.role",
        &[workspace_id.into(), target.id.clone().into(), new_role.clone().into()],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "userId": target.id,
        "name": target.name,
        "email": target.email,
        "role": new_role,
    })))
}

pub async fn remove_workspace_manager(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    target_user_id: &str,
) -> Result<ApiResponse, ApiError> {
    let role = require_workspace(env, user, workspace_id).await?;
    if role != "owner" && user.id != target_user_id {
        return Err(ApiError::forbidden(
            "Only the workspace owner can remove managers",
        ));
    }
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let owners: i64 = first::<CountRow>(
        env,
        "SELECT COUNT(*) AS n FROM workspace_manager WHERE workspace_id = ? AND role = 'owner'",
        &[workspace_id.into()],
    )
    .await?
    .map(|r| r.n)
    .unwrap_or(0);
    #[derive(Deserialize)]
    struct TargetRow {
        role: String,
    }
    let target: Option<TargetRow> = first(
        env,
        "SELECT role FROM workspace_manager WHERE workspace_id = ? AND user_id = ?",
        &[workspace_id.into(), target_user_id.into()],
    )
    .await?;
    let Some(target) = target else {
        return Err(ApiError::not_found("Workspace manager"));
    };
    if target.role == "owner" && owners <= 1 {
        return Err(ApiError::conflict("A workspace needs at least one owner"));
    }
    run(
        env,
        "DELETE FROM workspace_manager WHERE workspace_id = ? AND user_id = ?",
        &[workspace_id.into(), target_user_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

#[derive(Debug, Deserialize)]
struct CreateTeamBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    slug: Option<String>,
}

pub async fn create_team(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct WsRow {
        team_creation: String,
    }
    let ws: Option<WsRow> = first(
        env,
        "SELECT team_creation FROM workspace WHERE id = ?",
        &[workspace_id.into()],
    )
    .await?;
    let ws = ws.ok_or_else(|| ApiError::not_found("Workspace"))?;
    let role = workspace_role(env, user, workspace_id).await?;

    let allowed = match ws.team_creation.as_str() {
        "owner" => role.as_deref() == Some("owner"),
        "managers" => role.is_some(),
        _ => {
            if role.is_some() {
                true
            } else {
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
                n > 0
            }
        }
    };
    if !allowed {
        return Err(ApiError::forbidden(
            "You are not allowed to create teams in this workspace",
        ));
    }

    let body: CreateTeamBody = parse_json(&req.body)?;
    let name = require_text("name", &body.name, 1, 120)?;
    let slug = match body.slug {
        Some(s) if !s.trim().is_empty() => Some(slugify(&s)),
        _ => None,
    };
    if let Some(slug) = &slug {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
        let exists: Option<IdRow> = first(
            env,
            "SELECT id FROM team WHERE slug = ?",
            &[slug.clone().into()],
        )
        .await?;
        if exists.is_some() {
            return Err(ApiError::conflict("That team slug is already taken"));
        }
    }
    let team_id = insert(
        env,
        "INSERT INTO team (workspace_id, name, slug) VALUES (?, ?, ?)",
        &[
            workspace_id.into(),
            name.clone().into(),
            Val::from(slug.clone()),
        ],
    )
    .await?;
    run(
        env,
        "INSERT INTO team_member (team_id, user_id, role) VALUES (?, ?, 'owner')",
        &[team_id.into(), user.id.clone().into()],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": team_id,
        "workspaceId": workspace_id,
        "name": name,
        "slug": slug,
    })))
}

pub async fn list_teams(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        workspace_id: i64,
        name: String,
        slug: Option<String>,
        mcp_enabled: i64,
        team_cycles: i64,
        created_at: String,
        workspace_slug: String,
        workspace_name: String,
        my_role: Option<String>,
        manager_role: Option<String>,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT DISTINCT t.id, t.workspace_id, t.name, t.slug, t.mcp_enabled, t.team_cycles, t.created_at, w.slug AS workspace_slug, w.name AS workspace_name, tm.role AS my_role, wm.role AS manager_role FROM team t JOIN workspace w ON w.id = t.workspace_id LEFT JOIN team_member tm ON tm.team_id = t.id AND tm.user_id = ? LEFT JOIN workspace_manager wm ON wm.workspace_id = t.workspace_id AND wm.user_id = ? WHERE tm.user_id IS NOT NULL OR wm.user_id IS NOT NULL ORDER BY t.id",
        &[user.id.clone().into(), user.id.clone().into()],
    )
    .await?;
    let items: Vec<_> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "workspaceId": r.workspace_id,
                "workspaceSlug": r.workspace_slug,
                "workspaceName": r.workspace_name,
                "name": r.name,
                "slug": r.slug,
                "mcpEnabled": r.mcp_enabled != 0,
                "teamCycles": r.team_cycles != 0,
                "createdAt": r.created_at,
                "role": r.my_role.or(r.manager_role),
            })
        })
        .collect();
    Ok(ApiResponse::ok(items))
}

pub async fn is_workspace_member(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<bool, ApiError> {
    if workspace_role(env, user, workspace_id).await?.is_some() {
        return Ok(true);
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
    Ok(n > 0)
}

pub async fn require_team_access(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<(TeamRow, Option<String>), ApiError> {
    let team = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let member_role = team_role(env, user, team_id).await?;
    let manager_role = workspace_role(env, user, team.workspace_id).await?;
    if member_role.is_none() && manager_role.is_none() {
        return Err(ApiError::forbidden("You do not have access to this team"));
    }
    Ok((team, member_role))
}

pub async fn get_team(env: &Env, user: &AuthUser, team_id: i64) -> Result<ApiResponse, ApiError> {
    let (team, member_role) = require_team_access(env, user, team_id).await?;
    let manager_role = workspace_role(env, user, team.workspace_id).await?;
    let projects: Vec<_> = accessible_projects(env, user)
        .await?
        .into_iter()
        .filter(|p| p.project.team_id == team_id)
        .map(|p| {
            json!({
                "id": p.project.id,
                "key": p.project.key,
                "name": p.project.name,
                "archivedAt": p.project.archived_at,
                "pathKey": p.path_key(),
            })
        })
        .collect();
    Ok(ApiResponse::ok(json!({
        "id": team.id,
        "workspaceId": team.workspace_id,
        "name": team.name,
        "slug": team.slug,
        "mcpEnabled": team.mcp_enabled != 0,
        "teamCycles": team.team_cycles != 0,
        "createdAt": team.created_at,
        "role": member_role,
        "managerRole": manager_role,
        "projects": projects,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateTeamBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    mcp_enabled: Option<bool>,
    #[serde(default)]
    team_cycles: Option<bool>,
}

pub async fn update_team(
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
            "Only team owners and managers can change a team",
        ));
    }
    let body: UpdateTeamBody = parse_json(&req.body)?;
    let name = match body.name {
        Some(v) => require_text("name", &v, 1, 120)?,
        None => team.name.clone(),
    };
    let slug = match body.slug {
        Some(v) if !v.trim().is_empty() => Some(slugify(&v)),
        Some(_) => None,
        None => team.slug.clone(),
    };
    if let Some(slug) = &slug {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
        let existing: Option<IdRow> = first(
            env,
            "SELECT id FROM team WHERE slug = ? AND id != ?",
            &[slug.clone().into(), team_id.into()],
        )
        .await?;
        if existing.is_some() {
            return Err(ApiError::conflict("That team slug is already taken"));
        }
    }
    let mcp_enabled = body.mcp_enabled.unwrap_or(team.mcp_enabled != 0);
    let team_cycles = body.team_cycles.unwrap_or(team.team_cycles != 0);
    run(
        env,
        "UPDATE team SET name = ?, slug = ?, mcp_enabled = ?, team_cycles = ? WHERE id = ?",
        &[
            name.into(),
            Val::from(slug),
            mcp_enabled.into(),
            team_cycles.into(),
            team_id.into(),
        ],
    )
    .await?;
    let updated = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    Ok(ApiResponse::ok(json!({
        "id": updated.id,
        "workspaceId": updated.workspace_id,
        "name": updated.name,
        "slug": updated.slug,
        "mcpEnabled": updated.mcp_enabled != 0,
        "teamCycles": updated.team_cycles != 0,
        "createdAt": updated.created_at,
    })))
}

pub async fn delete_team(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    let team = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let member_role = team_role(env, user, team_id).await?;
    let manager_role = workspace_role(env, user, team.workspace_id).await?;
    let allowed =
        member_role.as_deref() == Some("owner") || (manager_role.as_deref() == Some("owner"));
    if !allowed {
        return Err(ApiError::forbidden("Only a team owner can delete it"));
    }
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let projects = first::<CountRow>(
        env,
        "SELECT COUNT(*) AS n FROM project WHERE team_id = ?",
        &[team_id.into()],
    )
    .await?
    .map(|r| r.n)
    .unwrap_or(0);
    if projects > 0 {
        return Err(ApiError::conflict(
            "Delete or move the team's projects first",
        ));
    }
    run(env, "DELETE FROM team WHERE id = ?", &[team_id.into()]).await?;
    Ok(ApiResponse::no_content())
}

pub async fn list_team_members(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_team_access(env, user, team_id).await?;
    #[derive(Deserialize)]
    struct Row {
        user_id: String,
        name: String,
        email: String,
        username: Option<String>,
        image: Option<String>,
        role: String,
        source: String,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT tm.user_id, u.name, u.email, u.username, u.image, tm.role, tm.source, tm.created_at FROM team_member tm JOIN \"user\" u ON u.id = tm.user_id WHERE tm.team_id = ? ORDER BY tm.created_at",
        &[team_id.into()],
    )
    .await?;
    let items: Vec<_> = rows
        .into_iter()
        .map(|r| {
            json!({
                "userId": r.user_id,
                "name": r.name,
                "email": r.email,
                "username": r.username,
                "image": r.image,
                "role": r.role,
                "source": r.source,
                "createdAt": r.created_at,
            })
        })
        .collect();
    Ok(ApiResponse::ok(items))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddTeamMemberBody {
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

pub async fn add_team_member(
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
            "Only team owners and managers can add members",
        ));
    }
    let body: AddTeamMemberBody = parse_json(&req.body)?;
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
        &["owner", "manager", "member"],
    )?;
    if role == "owner"
        && member_role.as_deref() != Some("owner")
        && manager_role.as_deref() != Some("owner")
    {
        return Err(ApiError::forbidden("Only a team owner can grant owner"));
    }
    run(
        env,
        "INSERT INTO team_member (team_id, user_id, role) VALUES (?, ?, ?)",
        &[
            team_id.into(),
            target.id.clone().into(),
            role.clone().into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "userId": target.id,
        "name": target.name,
        "email": target.email,
        "role": role,
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateTeamMemberBody {
    #[serde(default)]
    role: String,
}

pub async fn update_team_member(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    target_user_id: &str,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let team = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let role = team_role(env, user, team_id).await?;
    let manager_role = workspace_role(env, user, team.workspace_id).await?;
    if role.as_deref() != Some("owner") && manager_role.as_deref() != Some("owner") {
        return Err(ApiError::forbidden("Only a team owner can change ranks"));
    }
    let body: UpdateTeamMemberBody = parse_json(&req.body)?;
    let new_role = one_of("role", &body.role, &["owner", "manager", "member"])?;
    #[derive(Deserialize)]
    struct TargetRow {
        role: String,
    }
    let target: Option<TargetRow> = first(
        env,
        "SELECT role FROM team_member WHERE team_id = ? AND user_id = ?",
        &[team_id.into(), target_user_id.into()],
    )
    .await?;
    let Some(target) = target else {
        return Err(ApiError::not_found("Team member"));
    };
    if target.role == "owner" && new_role != "owner" {
        #[derive(Deserialize)]
        struct CountRow {
            n: i64,
        }
        let owners = first::<CountRow>(
            env,
            "SELECT COUNT(*) AS n FROM team_member WHERE team_id = ? AND role = 'owner'",
            &[team_id.into()],
        )
        .await?
        .map(|r| r.n)
        .unwrap_or(0);
        if owners <= 1 {
            return Err(ApiError::conflict("A team needs at least one owner"));
        }
    }
    run(
        env,
        "UPDATE team_member SET role = ? WHERE team_id = ? AND user_id = ?",
        &[
            new_role.clone().into(),
            team_id.into(),
            target_user_id.into(),
        ],
    )
    .await?;
    Ok(ApiResponse::ok(
        json!({ "userId": target_user_id, "role": new_role }),
    ))
}

pub async fn remove_team_member(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    target_user_id: &str,
) -> Result<ApiResponse, ApiError> {
    let team = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let my_role = team_role(env, user, team_id).await?;
    let manager_role = workspace_role(env, user, team.workspace_id).await?;
    let allowed = user.id == target_user_id
        || matches!(my_role.as_deref(), Some("owner") | Some("manager"))
        || manager_role.is_some();
    if !allowed {
        return Err(ApiError::forbidden("You cannot remove this member"));
    }
    #[derive(Deserialize)]
    struct TargetRow {
        role: String,
    }
    let target: Option<TargetRow> = first(
        env,
        "SELECT role FROM team_member WHERE team_id = ? AND user_id = ?",
        &[team_id.into(), target_user_id.into()],
    )
    .await?;
    let Some(target) = target else {
        return Err(ApiError::not_found("Team member"));
    };
    if target.role == "owner" {
        #[derive(Deserialize)]
        struct CountRow {
            n: i64,
        }
        let owners = first::<CountRow>(
            env,
            "SELECT COUNT(*) AS n FROM team_member WHERE team_id = ? AND role = 'owner'",
            &[team_id.into()],
        )
        .await?
        .map(|r| r.n)
        .unwrap_or(0);
        if owners <= 1 {
            return Err(ApiError::conflict("A team needs at least one owner"));
        }
    }
    run(
        env,
        "DELETE FROM team_member WHERE team_id = ? AND user_id = ?",
        &[team_id.into(), target_user_id.into()],
    )
    .await?;
    run(
        env,
        "DELETE FROM project_member WHERE user_id = ? AND project_id IN (SELECT id FROM project WHERE team_id = ?)",
        &[target_user_id.into(), team_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

#[derive(Debug, Deserialize)]
struct CreateInviteBody {
    #[serde(default)]
    email: String,
    #[serde(default)]
    role: Option<String>,
}

pub async fn create_invite(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("members_manage", "create")?;
    let body: CreateInviteBody = parse_json(&req.body)?;
    let email = body.email.trim().to_lowercase();
    if !email.contains('@') {
        return Err(ApiError::bad_request("A valid email address is required"));
    }
    let role = one_of(
        "role",
        body.role.as_deref().unwrap_or("member"),
        &["owner", "member"],
    )?;
    if role == "owner" && !access.is_owner {
        return Err(ApiError::forbidden("Only an owner can invite an owner"));
    }
    let token = new_token(16)?;
    run(
        env,
        "INSERT INTO invite (token, project_id, email, role, invited_by_user_id) VALUES (?, ?, ?, ?, ?)",
        &[
            token.clone().into(),
            access.project.id.into(),
            email.clone().into(),
            role.clone().into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "token": token,
        "email": email,
        "role": role,
        "acceptUrl": format!("/invites/{token}"),
    })))
}

pub async fn get_invite(env: &Env, token: &str) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        token: String,
        email: String,
        role: String,
        status: String,
        project_id: i64,
        project_key: String,
        project_name: String,
        workspace_name: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT i.token, i.email, i.role, i.status, i.project_id, p.key AS project_key, p.name AS project_name, w.name AS workspace_name FROM invite i JOIN project p ON p.id = i.project_id JOIN team t ON t.id = p.team_id JOIN workspace w ON w.id = t.workspace_id WHERE i.token = ?",
        &[token.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Invite"))?;
    Ok(ApiResponse::ok(json!({
        "token": row.token,
        "email": row.email,
        "role": row.role,
        "status": row.status,
        "projectId": row.project_id,
        "projectKey": row.project_key,
        "projectName": row.project_name,
        "workspaceName": row.workspace_name,
    })))
}

pub async fn accept_invite(
    env: &Env,
    user: &AuthUser,
    token: &str,
) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
        email: String,
        role: String,
        status: String,
        team_id: i64,
        project_key: String,
        workspace_slug: String,
        team_ref: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT i.project_id, i.email, i.role, i.status, p.team_id, p.key AS project_key, w.slug AS workspace_slug, COALESCE(t.slug, CAST(t.id AS TEXT)) AS team_ref FROM invite i JOIN project p ON p.id = i.project_id JOIN team t ON t.id = p.team_id JOIN workspace w ON w.id = t.workspace_id WHERE i.token = ?",
        &[token.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Invite"))?;
    if row.status != "pending" {
        return Err(ApiError::conflict("This invite was already used"));
    }
    if row.email.to_lowercase() != user.email.to_lowercase() {
        return Err(ApiError::forbidden(
            "This invite is for another email address",
        ));
    }
    run(
        env,
        "INSERT INTO team_member (team_id, user_id, role) VALUES (?, ?, 'member') ON CONFLICT(team_id, user_id) DO NOTHING",
        &[row.team_id.into(), user.id.clone().into()],
    )
    .await?;
    run(
        env,
        "INSERT INTO project_member (project_id, user_id, role) VALUES (?, ?, ?) ON CONFLICT(project_id, user_id) DO NOTHING",
        &[row.project_id.into(), user.id.clone().into(), row.role.clone().into()],
    )
    .await?;
    run(
        env,
        "UPDATE invite SET status = 'accepted' WHERE token = ?",
        &[token.into()],
    )
    .await?;
    Ok(ApiResponse::ok(json!({
        "status": "accepted",
        "projectKey": format!("{}.{}", row.team_ref, row.project_key),
        "workspaceSlug": row.workspace_slug,
    })))
}

pub async fn reject_invite(env: &Env, token: &str) -> Result<ApiResponse, ApiError> {
    let result = run(
        env,
        "UPDATE invite SET status = 'rejected' WHERE token = ? AND status = 'pending'",
        &[token.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Invite"));
    }
    Ok(ApiResponse::no_content())
}
