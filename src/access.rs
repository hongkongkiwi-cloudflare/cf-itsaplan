use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use worker::Env;

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::util::{all, first};

pub const DEFAULT_ROLE_PERMISSIONS: &[&str] = &[
    "work_items:read",
    "work_items:create",
    "work_items:edit",
    "work_items:delete",
    "views:read",
    "views:create",
    "views:edit",
    "views:delete",
    "cycles:read",
    "cycles:create",
    "cycles:edit",
    "cycles:delete",
    "initiatives:read",
    "initiatives:create",
    "initiatives:edit",
    "initiatives:delete",
    "labels:read",
    "labels:create",
    "labels:edit",
    "labels:delete",
    "columns:read",
    "columns:edit",
    "issue_types:read",
    "issue_types:edit",
    "members_manage:read",
    "roles:read",
    "project_settings:read",
    "project_settings:edit",
    "attachments:read",
    "attachments:create",
    "attachments:delete",
    "webhooks:read",
    "webhooks:create",
    "webhooks:delete",
    "custom_fields:read",
    "custom_fields:create",
    "custom_fields:edit",
    "custom_fields:delete",
    "issue_templates:read",
    "issue_templates:create",
    "issue_templates:edit",
    "issue_templates:delete",
    "actions:read",
    "actions:create",
    "actions:edit",
    "actions:delete",
    "documents:read",
    "documents:create",
    "documents:edit",
    "documents:delete",
    "dashboards:read",
    "dashboards:create",
    "dashboards:edit",
    "dashboards:delete",
    "note_boards:read",
    "note_boards:create",
    "note_boards:edit",
    "note_boards:delete",
    "ai_agents:read",
    "ai_agents:create",
    "ai_agents:edit",
    "ai_agents:delete",
    "agent_schedules:read",
    "agent_schedules:create",
    "agent_schedules:edit",
    "agent_schedules:delete",
    "agent_skills:read",
    "agent_skills:create",
    "agent_skills:edit",
    "agent_skills:delete",
    "import_export:read",
    "import_export:create",
    "import_export:edit",
    "import_export:delete",
    "repositories:edit",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRow {
    pub id: i64,
    pub team_id: i64,
    pub key: String,
    pub name: String,
    pub description: String,
    pub next_sequence: i64,
    pub mcp_enabled: i64,
    pub cycles_enabled: i64,
    pub initiatives_enabled: i64,
    pub subtasks_enabled: i64,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub workspace_id: i64,
    pub team_name: String,
    pub team_slug: Option<String>,
    pub workspace_slug: String,
    pub workspace_name: String,
}

const PROJECT_SELECT: &str = "SELECT p.id, p.team_id, p.key, p.name, p.description, p.next_sequence, p.mcp_enabled, p.cycles_enabled, p.initiatives_enabled, p.subtasks_enabled, p.archived_at, p.created_at, t.workspace_id AS workspace_id, t.name AS team_name, t.slug AS team_slug, w.slug AS workspace_slug, w.name AS workspace_name FROM project p JOIN team t ON t.id = p.team_id JOIN workspace w ON w.id = t.workspace_id";

#[derive(Debug, Clone)]
pub struct ProjectAccess {
    pub project: ProjectRow,
    pub is_owner: bool,
    pub read_only: bool,
    pub permissions: HashSet<String>,
}

impl ProjectAccess {
    pub fn allows(&self, resource: &str, action: &str) -> bool {
        if self.is_owner {
            return true;
        }
        self.permissions.contains(&format!("{resource}:{action}"))
            || (self.read_only && action == "read")
    }

    pub fn require(&self, resource: &str, action: &str) -> Result<(), ApiError> {
        if self.allows(resource, action) {
            Ok(())
        } else {
            Err(ApiError::forbidden(format!(
                "Missing permission: {resource} {action}"
            )))
        }
    }

    pub fn ensure_writable(&self) -> Result<(), ApiError> {
        if self.project.archived_at.is_some() {
            return Err(ApiError::conflict("The project is archived"));
        }
        Ok(())
    }

    pub fn team_prefix(&self) -> String {
        self.project
            .team_slug
            .clone()
            .unwrap_or_else(|| self.project.team_id.to_string())
    }

    pub fn path_key(&self) -> String {
        format!("{}.{}", self.team_prefix(), self.project.key)
    }
}

#[derive(Debug, Deserialize)]
struct RoleRow {
    role: String,
}

#[derive(Debug, Deserialize)]
struct ProjectMemberRow {
    role: String,
    role_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RolePermissionsRow {
    permissions: String,
    is_default: i64,
}

pub async fn project_by_id(env: &Env, id: i64) -> Result<Option<ProjectRow>, ApiError> {
    let sql = format!("{PROJECT_SELECT} WHERE p.id = ?");
    first(env, &sql, &[id.into()]).await
}

fn parse_permissions(raw: &str) -> HashSet<String> {
    serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

async fn project_permissions(
    env: &Env,
    project_id: i64,
    role_id: Option<i64>,
) -> Result<HashSet<String>, ApiError> {
    match role_id {
        Some(rid) => {
            let row: Option<RolePermissionsRow> = first(
                env,
                "SELECT permissions, is_default FROM project_role WHERE id = ? AND project_id = ?",
                &[rid.into(), project_id.into()],
            )
            .await?;
            Ok(row
                .map(|r| parse_permissions(&r.permissions))
                .unwrap_or_else(|| {
                    DEFAULT_ROLE_PERMISSIONS
                        .iter()
                        .map(|p| p.to_string())
                        .collect()
                }))
        }
        None => {
            let row: Option<RolePermissionsRow> = first(
                env,
                "SELECT permissions, is_default FROM project_role WHERE project_id = ? AND is_default = 1 LIMIT 1",
                &[project_id.into()],
            )
            .await?;
            Ok(row
                .map(|r| parse_permissions(&r.permissions))
                .unwrap_or_else(|| {
                    DEFAULT_ROLE_PERMISSIONS
                        .iter()
                        .map(|p| p.to_string())
                        .collect()
                }))
        }
    }
}

pub async fn compute_access(
    env: &Env,
    user: &AuthUser,
    project: ProjectRow,
) -> Result<Option<ProjectAccess>, ApiError> {
    let wm: Option<RoleRow> = first(
        env,
        "SELECT role FROM workspace_manager WHERE workspace_id = ? AND user_id = ?",
        &[project.workspace_id.into(), user.id.clone().into()],
    )
    .await?;
    let tm: Option<RoleRow> = first(
        env,
        "SELECT role FROM team_member WHERE team_id = ? AND user_id = ?",
        &[project.team_id.into(), user.id.clone().into()],
    )
    .await?;
    let pm: Option<ProjectMemberRow> = first(
        env,
        "SELECT role, role_id FROM project_member WHERE project_id = ? AND user_id = ?",
        &[project.id.into(), user.id.clone().into()],
    )
    .await?;

    if wm.as_ref().map(|r| r.role.as_str()) == Some("owner")
        || tm.as_ref().map(|r| r.role.as_str()) == Some("owner")
        || pm.as_ref().map(|r| r.role.as_str()) == Some("owner")
    {
        let mut permissions = HashSet::new();
        for p in DEFAULT_ROLE_PERMISSIONS {
            permissions.insert(p.to_string());
        }
        return Ok(Some(ProjectAccess {
            project,
            is_owner: true,
            read_only: false,
            permissions,
        }));
    }

    let mut read_only = false;
    if wm.as_ref().map(|r| r.role.as_str()) == Some("admin") {
        read_only = true;
    }
    if tm.as_ref().map(|r| r.role.as_str()) == Some("manager") {
        read_only = true;
    }

    let mut permissions = HashSet::new();
    let mut reached = read_only;
    if let Some(member) = &pm {
        if member.role == "member" {
            reached = true;
            permissions = project_permissions(env, project.id, member.role_id).await?;
        }
    }

    if !reached {
        return Ok(None);
    }
    Ok(Some(ProjectAccess {
        project,
        is_owner: false,
        read_only,
        permissions,
    }))
}

pub async fn project_access_by_id(
    env: &Env,
    user: &AuthUser,
    project_id: i64,
) -> Result<ProjectAccess, ApiError> {
    let project = project_by_id(env, project_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Project"))?;
    compute_access(env, user, project)
        .await?
        .ok_or_else(|| ApiError::forbidden("You do not have access to this project"))
}

pub async fn resolve_project_key(
    env: &Env,
    user: &AuthUser,
    key_param: &str,
) -> Result<ProjectAccess, ApiError> {
    let candidates: Vec<ProjectRow> = if let Some((team_ref, key)) = key_param.split_once('.') {
        let sql =
            format!("{PROJECT_SELECT} WHERE p.key = ? AND (t.slug = ? OR CAST(t.id AS TEXT) = ?)");
        all(
            env,
            &sql,
            &[
                key.to_uppercase().into(),
                team_ref.to_lowercase().into(),
                team_ref.to_string().into(),
            ],
        )
        .await?
    } else {
        let sql = format!("{PROJECT_SELECT} WHERE p.key = ?");
        all(env, &sql, &[key_param.to_uppercase().into()]).await?
    };

    if candidates.is_empty() {
        return Err(ApiError::not_found("Project"));
    }
    let mut found: Option<ProjectAccess> = None;
    for project in candidates {
        if let Some(access) = compute_access(env, user, project).await? {
            if found.is_none() {
                found = Some(access);
            }
        }
    }
    found.ok_or_else(|| ApiError::forbidden("You do not have access to this project"))
}

#[derive(Debug, Deserialize)]
struct WmRow {
    workspace_id: i64,
    role: String,
}

#[derive(Debug, Deserialize)]
struct TmRow {
    team_id: i64,
    role: String,
}

#[derive(Debug, Deserialize)]
struct PmRow {
    project_id: i64,
    role: String,
    role_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RoleListRow {
    id: i64,
    project_id: i64,
    permissions: String,
    is_default: i64,
}

/// Every project the caller can reach, with effective permissions.
pub async fn accessible_projects(
    env: &Env,
    user: &AuthUser,
) -> Result<Vec<ProjectAccess>, ApiError> {
    let projects: Vec<ProjectRow> = all(env, PROJECT_SELECT, &[]).await?;
    let wm_rows: Vec<WmRow> = all(
        env,
        "SELECT workspace_id, role FROM workspace_manager WHERE user_id = ?",
        &[user.id.clone().into()],
    )
    .await?;
    let tm_rows: Vec<TmRow> = all(
        env,
        "SELECT team_id, role FROM team_member WHERE user_id = ?",
        &[user.id.clone().into()],
    )
    .await?;
    let pm_rows: Vec<PmRow> = all(
        env,
        "SELECT project_id, role, role_id FROM project_member WHERE user_id = ?",
        &[user.id.clone().into()],
    )
    .await?;
    let role_rows: Vec<RoleListRow> = all(
        env,
        "SELECT id, project_id, permissions, is_default FROM project_role",
        &[],
    )
    .await?;

    let wm: HashMap<i64, String> = wm_rows
        .into_iter()
        .map(|r| (r.workspace_id, r.role))
        .collect();
    let tm: HashMap<i64, String> = tm_rows.into_iter().map(|r| (r.team_id, r.role)).collect();
    let pm: HashMap<i64, PmRow> = pm_rows.into_iter().map(|r| (r.project_id, r)).collect();
    let roles_by_id: HashMap<i64, RoleListRow> = role_rows
        .iter()
        .map(|r| {
            (
                r.id,
                RoleListRow {
                    id: r.id,
                    project_id: r.project_id,
                    permissions: r.permissions.clone(),
                    is_default: r.is_default,
                },
            )
        })
        .collect();
    let mut defaults: HashMap<i64, String> = HashMap::new();
    for r in &role_rows {
        if r.is_default != 0 {
            defaults.insert(r.project_id, r.permissions.clone());
        }
    }

    let mut out = Vec::new();
    for project in projects {
        let wm_role = wm.get(&project.workspace_id).map(String::as_str);
        let tm_role = tm.get(&project.team_id).map(String::as_str);
        let member = pm.get(&project.id);

        let is_owner = wm_role == Some("owner")
            || tm_role == Some("owner")
            || member.map(|m| m.role.as_str()) == Some("owner");
        if is_owner {
            let mut permissions = HashSet::new();
            for p in DEFAULT_ROLE_PERMISSIONS {
                permissions.insert(p.to_string());
            }
            out.push(ProjectAccess {
                project,
                is_owner: true,
                read_only: false,
                permissions,
            });
            continue;
        }

        let read_only = wm_role == Some("admin") || tm_role == Some("manager");
        let mut permissions: HashSet<String> = HashSet::new();
        let mut reached = read_only;
        if let Some(m) = member {
            reached = true;
            let raw = m
                .role_id
                .and_then(|rid| roles_by_id.get(&rid).filter(|r| r.project_id == project.id))
                .map(|r| r.permissions.clone())
                .or_else(|| defaults.get(&project.id).cloned());
            match raw {
                Some(p) => permissions = parse_permissions(&p),
                None => {
                    for p in DEFAULT_ROLE_PERMISSIONS {
                        permissions.insert(p.to_string());
                    }
                }
            }
        }
        if reached {
            out.push(ProjectAccess {
                project,
                is_owner: false,
                read_only,
                permissions,
            });
        }
    }
    Ok(out)
}

pub async fn workspace_role(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<Option<String>, ApiError> {
    let row: Option<RoleRow> = first(
        env,
        "SELECT role FROM workspace_manager WHERE workspace_id = ? AND user_id = ?",
        &[workspace_id.into(), user.id.clone().into()],
    )
    .await?;
    Ok(row.map(|r| r.role))
}

pub async fn require_workspace(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
) -> Result<String, ApiError> {
    #[derive(Deserialize)]
    struct ExistsRow {
        id: i64,
    }
    let exists: Option<ExistsRow> = first(
        env,
        "SELECT id FROM workspace WHERE id = ?",
        &[workspace_id.into()],
    )
    .await?;
    if exists.is_none() {
        return Err(ApiError::not_found("Workspace"));
    }
    workspace_role(env, user, workspace_id)
        .await?
        .ok_or_else(|| ApiError::forbidden("You are not a manager of this workspace"))
}

pub async fn team_role(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<Option<String>, ApiError> {
    let row: Option<RoleRow> = first(
        env,
        "SELECT role FROM team_member WHERE team_id = ? AND user_id = ?",
        &[team_id.into(), user.id.clone().into()],
    )
    .await?;
    Ok(row.map(|r| r.role))
}

#[derive(Debug, Clone, Deserialize)]
pub struct TeamRow {
    pub id: i64,
    pub workspace_id: i64,
    pub name: String,
    pub slug: Option<String>,
    pub mcp_enabled: i64,
    pub team_cycles: i64,
    pub created_at: String,
}

pub async fn team_by_id(env: &Env, team_id: i64) -> Result<Option<TeamRow>, ApiError> {
    first(
        env,
        "SELECT id, workspace_id, name, slug, mcp_enabled, team_cycles, created_at FROM team WHERE id = ?",
        &[team_id.into()],
    )
    .await
}
