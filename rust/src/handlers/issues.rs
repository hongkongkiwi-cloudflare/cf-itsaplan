use serde::{Deserialize, Deserializer};
use serde_json::json;
use worker::Env;

use crate::access::{accessible_projects, project_access_by_id, ProjectAccess};
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::handlers::{one_of, record_activity};
use crate::util::{
    all, batch, bucket, changes, first, insert, new_token, page_limit, page_offset, parse_json,
    prep, query_bool, query_i64, require_text, run, ApiResponse, Val,
};
use crate::HttpReq;

fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueRow {
    pub id: i64,
    pub project_id: i64,
    pub sequence_number: i64,
    pub type_id: Option<i64>,
    pub column_id: i64,
    pub parent_id: Option<i64>,
    pub cycle_id: Option<i64>,
    pub initiative_id: Option<i64>,
    pub title: String,
    pub description: String,
    pub priority: Option<String>,
    pub estimate_points: Option<f64>,
    pub estimate_minutes: Option<i64>,
    pub assignee_user_id: Option<String>,
    pub delegate_user_id: Option<String>,
    pub created_by_user_id: Option<String>,
    pub start_date: Option<String>,
    pub due_date: Option<String>,
    pub position: f64,
    pub archived_at: Option<String>,
    pub status_since: String,
    pub created_at: String,
    pub updated_at: String,
    pub project_key: String,
    pub state_type: String,
    pub team_ref: String,
    pub label_ids_json: Option<String>,
}

const ISSUE_SELECT: &str = "SELECT i.id, i.project_id, i.sequence_number, i.type_id, i.column_id, i.parent_id, i.cycle_id, i.initiative_id, i.title, i.description, i.priority, i.estimate_points, i.estimate_minutes, i.assignee_user_id, i.delegate_user_id, i.created_by_user_id, i.start_date, i.due_date, i.position, i.archived_at, i.status_since, i.created_at, i.updated_at, p.key AS project_key, c.state_type AS state_type, COALESCE(t.slug, CAST(t.id AS TEXT)) AS team_ref, (SELECT json_group_array(label_id) FROM issue_label WHERE issue_id = i.id) AS label_ids_json FROM issue i JOIN project p ON p.id = i.project_id JOIN team t ON t.id = p.team_id JOIN \"column\" c ON c.id = i.column_id";

fn parse_label_ids(raw: Option<&str>) -> Vec<i64> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Array(items)) => {
            items.into_iter().filter_map(|v| v.as_i64()).collect()
        }
        _ => Vec::new(),
    }
}

pub fn issue_dto(row: &IssueRow) -> serde_json::Value {
    json!({
        "id": row.id,
        "projectId": row.project_id,
        "projectKey": row.project_key,
        "projectPathKey": format!("{}.{}", row.team_ref, row.project_key),
        "sequenceNumber": row.sequence_number,
        "identifier": format!("{}-{}", row.project_key, row.sequence_number),
        "typeId": row.type_id,
        "columnId": row.column_id,
        "stateType": row.state_type,
        "parentId": row.parent_id,
        "cycleId": row.cycle_id,
        "initiativeId": row.initiative_id,
        "title": row.title,
        "description": row.description,
        "priority": row.priority,
        "estimatePoints": row.estimate_points,
        "estimateMinutes": row.estimate_minutes,
        "assigneeUserId": row.assignee_user_id,
        "delegateUserId": row.delegate_user_id,
        "createdByUserId": row.created_by_user_id,
        "startDate": row.start_date,
        "dueDate": row.due_date,
        "position": row.position,
        "archivedAt": row.archived_at,
        "statusSince": row.status_since,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
        "labelIds": parse_label_ids(row.label_ids_json.as_deref()),
    })
}

fn issue_ref(row: &IssueRow) -> serde_json::Value {
    json!({
        "id": row.id,
        "identifier": format!("{}-{}", row.project_key, row.sequence_number),
        "title": row.title,
        "columnId": row.column_id,
        "stateType": row.state_type,
        "assigneeUserId": row.assignee_user_id,
        "archived": row.archived_at.is_some(),
    })
}

async fn load_issue(env: &Env, issue_id: i64) -> Result<Option<IssueRow>, ApiError> {
    let sql = format!("{ISSUE_SELECT} WHERE i.id = ?");
    first(env, &sql, &[issue_id.into()]).await
}

async fn issue_access(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
) -> Result<(IssueRow, ProjectAccess), ApiError> {
    let issue = load_issue(env, issue_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Issue"))?;
    let access = project_access_by_id(env, user, issue.project_id).await?;
    Ok((issue, access))
}

#[derive(Debug, Deserialize)]
struct ColumnRow {
    id: i64,
    name: String,
    state_type: String,
    wip_limit: Option<i64>,
    position: f64,
}

async fn project_column(env: &Env, project_id: i64, column_id: i64) -> Result<ColumnRow, ApiError> {
    let row: Option<ColumnRow> = first(
        env,
        "SELECT id, name, state_type, wip_limit, position FROM \"column\" WHERE id = ? AND project_id = ?",
        &[column_id.into(), project_id.into()],
    )
    .await?;
    row.ok_or_else(|| ApiError::bad_request("That column does not belong to this project"))
}

async fn default_column(env: &Env, project_id: i64) -> Result<ColumnRow, ApiError> {
    let row: Option<ColumnRow> = first(
        env,
        "SELECT id, name, state_type, wip_limit, position FROM \"column\" WHERE project_id = ? ORDER BY position, id LIMIT 1",
        &[project_id.into()],
    )
    .await?;
    row.ok_or_else(|| ApiError::bad_request("The project has no columns"))
}

async fn check_wip_limit(
    env: &Env,
    column: &ColumnRow,
    exclude_issue_id: Option<i64>,
) -> Result<(), ApiError> {
    let Some(limit) = column.wip_limit else {
        return Ok(());
    };
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let n = match exclude_issue_id {
        Some(id) => first::<CountRow>(
            env,
            "SELECT COUNT(*) AS n FROM issue WHERE column_id = ? AND archived_at IS NULL AND id != ?",
            &[column.id.into(), id.into()],
        )
        .await?,
        None => first::<CountRow>(
            env,
            "SELECT COUNT(*) AS n FROM issue WHERE column_id = ? AND archived_at IS NULL",
            &[column.id.into()],
        )
        .await?,
    }
    .map(|r| r.n)
    .unwrap_or(0);
    if n >= limit {
        return Err(
            ApiError::new(409, "The target column reached its WIP limit")
                .code("wip_limit_exceeded"),
        );
    }
    Ok(())
}

async fn ensure_member(env: &Env, project_id: i64, user_id: &str) -> Result<(), ApiError> {
    #[derive(Deserialize)]
    struct CountRow {
        n: i64,
    }
    let n = first::<CountRow>(
        env,
        "SELECT COUNT(*) AS n FROM project_member WHERE project_id = ? AND user_id = ?",
        &[project_id.into(), user_id.into()],
    )
    .await?
    .map(|r| r.n)
    .unwrap_or(0);
    if n == 0 {
        return Err(ApiError::bad_request(
            "The person must be a member of the project",
        ));
    }
    Ok(())
}

async fn verify_labels(env: &Env, project_id: i64, label_ids: &[i64]) -> Result<(), ApiError> {
    for label_id in label_ids {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
        let row: Option<IdRow> = first(
            env,
            "SELECT id FROM label WHERE id = ? AND project_id = ?",
            &[(*label_id).into(), project_id.into()],
        )
        .await?;
        if row.is_none() {
            return Err(ApiError::bad_request(
                "A label does not belong to this project",
            ));
        }
    }
    Ok(())
}

async fn verify_issue_type(
    env: &Env,
    project_id: i64,
    type_id: Option<i64>,
) -> Result<(), ApiError> {
    if let Some(type_id) = type_id {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
        let row: Option<IdRow> = first(
            env,
            "SELECT id FROM issue_type WHERE id = ? AND project_id = ?",
            &[type_id.into(), project_id.into()],
        )
        .await?;
        if row.is_none() {
            return Err(ApiError::bad_request(
                "That issue type does not belong to this project",
            ));
        }
    }
    Ok(())
}

async fn verify_parent(
    env: &Env,
    project_id: i64,
    parent_id: i64,
    issue_id: Option<i64>,
) -> Result<(), ApiError> {
    if Some(parent_id) == issue_id {
        return Err(ApiError::bad_request("An issue cannot be its own parent"));
    }
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
        parent_id: Option<i64>,
    }
    let parent: Option<Row> = first(
        env,
        "SELECT project_id, parent_id FROM issue WHERE id = ?",
        &[parent_id.into()],
    )
    .await?;
    let Some(parent) = parent else {
        return Err(ApiError::bad_request("Parent issue not found"));
    };
    if parent.project_id != project_id {
        return Err(ApiError::bad_request(
            "The parent issue belongs to another project",
        ));
    }
    if let Some(current_id) = issue_id {
        // Walk up from the proposed parent to refuse a cycle.
        let mut cursor = parent.parent_id;
        let mut depth = 0;
        while let Some(pid) = cursor {
            if pid == current_id {
                return Err(ApiError::bad_request(
                    "That parent would create a cycle of subtasks",
                ));
            }
            let next: Option<Row> = first(
                env,
                "SELECT project_id, parent_id FROM issue WHERE id = ?",
                &[pid.into()],
            )
            .await?;
            cursor = next.and_then(|r| r.parent_id);
            depth += 1;
            if depth > 32 {
                break;
            }
        }
    }
    Ok(())
}

async fn verify_cycle(env: &Env, project_id: i64, cycle_id: Option<i64>) -> Result<(), ApiError> {
    if let Some(cycle_id) = cycle_id {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
        let row: Option<IdRow> = first(
            env,
            "SELECT id FROM cycle WHERE id = ? AND project_id = ?",
            &[cycle_id.into(), project_id.into()],
        )
        .await?;
        if row.is_none() {
            return Err(ApiError::bad_request(
                "That cycle does not belong to this project",
            ));
        }
    }
    Ok(())
}

async fn verify_initiative(
    env: &Env,
    workspace_id: i64,
    initiative_id: Option<i64>,
) -> Result<(), ApiError> {
    if let Some(initiative_id) = initiative_id {
        #[derive(Deserialize)]
        struct IdRow {
            id: i64,
        }
        let row: Option<IdRow> = first(
            env,
            "SELECT id FROM initiative WHERE id = ? AND workspace_id = ?",
            &[initiative_id.into(), workspace_id.into()],
        )
        .await?;
        if row.is_none() {
            return Err(ApiError::bad_request(
                "That initiative does not belong to this workspace",
            ));
        }
    }
    Ok(())
}

fn validate_priority(raw: &str) -> Result<String, ApiError> {
    one_of(
        "priority",
        raw,
        &["none", "low", "medium", "high", "urgent"],
    )
}

fn validate_estimate_points(v: Option<f64>) -> Result<Option<f64>, ApiError> {
    if let Some(p) = v {
        if p < 0.0 {
            return Err(ApiError::bad_request(
                "\"estimatePoints\" cannot be negative",
            ));
        }
    }
    Ok(v)
}

fn validate_estimate_minutes(v: Option<i64>) -> Result<Option<i64>, ApiError> {
    if let Some(m) = v {
        if m < 0 {
            return Err(ApiError::bad_request(
                "\"estimateMinutes\" cannot be negative",
            ));
        }
    }
    Ok(v)
}

fn validate_date(field: &str, raw: Option<&str>) -> Result<Option<String>, ApiError> {
    match raw {
        None => Ok(None),
        Some(v) if v.trim().is_empty() => Ok(None),
        Some(v) => {
            let value = v.trim().to_string();
            if value.len() > 40 {
                return Err(ApiError::bad_request(format!("\"{field}\" is too long")));
            }
            Ok(Some(value))
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateIssueBody {
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    column_id: Option<i64>,
    #[serde(default)]
    position: Option<f64>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    assignee_user_id: Option<String>,
    #[serde(default)]
    delegate_user_id: Option<String>,
    #[serde(default)]
    type_id: Option<i64>,
    #[serde(default)]
    parent_id: Option<i64>,
    #[serde(default)]
    cycle_id: Option<i64>,
    #[serde(default)]
    initiative_id: Option<i64>,
    #[serde(default)]
    estimate_points: Option<f64>,
    #[serde(default)]
    estimate_minutes: Option<i64>,
    #[serde(default)]
    start_date: Option<String>,
    #[serde(default)]
    due_date: Option<String>,
    #[serde(default)]
    label_ids: Vec<i64>,
}

pub async fn create_issue(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "create")?;
    access.ensure_writable()?;
    let body: CreateIssueBody = parse_json(&req.body)?;
    let title = require_text("title", &body.title, 1, 500)?;
    let description = body.description.unwrap_or_default();
    if description.chars().count() > 50_000 {
        return Err(ApiError::bad_request("\"description\" is too long"));
    }
    let project_id = access.project.id;

    let column = match body.column_id {
        Some(id) => project_column(env, project_id, id).await?,
        None => default_column(env, project_id).await?,
    };
    check_wip_limit(env, &column, None).await?;

    let priority = match body.priority.as_deref() {
        Some(p) if !p.is_empty() => Some(validate_priority(p)?),
        _ => None,
    };
    if let Some(assignee) = &body.assignee_user_id {
        ensure_member(env, project_id, assignee).await?;
    }
    if let Some(delegate) = &body.delegate_user_id {
        ensure_member(env, project_id, delegate).await?;
    }
    verify_issue_type(env, project_id, body.type_id).await?;
    if let Some(parent_id) = body.parent_id {
        verify_parent(env, project_id, parent_id, None).await?;
    }
    verify_cycle(env, project_id, body.cycle_id).await?;
    verify_initiative(env, access.project.workspace_id, body.initiative_id).await?;
    verify_labels(env, project_id, &body.label_ids).await?;
    let estimate_points = validate_estimate_points(body.estimate_points)?;
    let estimate_minutes = validate_estimate_minutes(body.estimate_minutes)?;
    let start_date = validate_date("startDate", body.start_date.as_deref())?;
    let due_date = validate_date("dueDate", body.due_date.as_deref())?;

    let position = match body.position {
        Some(p) => p,
        None => {
            #[derive(Deserialize)]
            struct MaxRow {
                max_pos: Option<f64>,
            }
            first::<MaxRow>(
                env,
                "SELECT MAX(position) AS max_pos FROM issue WHERE project_id = ? AND column_id = ?",
                &[project_id.into(), column.id.into()],
            )
            .await?
            .and_then(|r| r.max_pos)
            .unwrap_or(0.0)
                + 1000.0
        }
    };

    #[derive(Deserialize)]
    struct SeqRow {
        seq: i64,
    }
    let seq = first::<SeqRow>(
        env,
        "UPDATE project SET next_sequence = next_sequence + 1 WHERE id = ? RETURNING next_sequence - 1 AS seq",
        &[project_id.into()],
    )
    .await?
    .map(|r| r.seq)
    .ok_or_else(|| ApiError::not_found("Project"))?;

    let issue_id = insert(
        env,
        "INSERT INTO issue (project_id, sequence_number, type_id, column_id, parent_id, cycle_id, initiative_id, title, description, priority, estimate_points, estimate_minutes, assignee_user_id, delegate_user_id, created_by_user_id, start_date, due_date, position) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            project_id.into(),
            seq.into(),
            Val::from(body.type_id),
            column.id.into(),
            Val::from(body.parent_id),
            Val::from(body.cycle_id),
            Val::from(body.initiative_id),
            title.clone().into(),
            description.into(),
            Val::from(priority),
            Val::from(estimate_points),
            Val::from(estimate_minutes),
            Val::from(body.assignee_user_id),
            Val::from(body.delegate_user_id),
            user.id.clone().into(),
            Val::from(start_date),
            Val::from(due_date),
            position.into(),
        ],
    )
    .await?;

    if !body.label_ids.is_empty() {
        let mut unique: Vec<i64> = body.label_ids.clone();
        unique.sort_unstable();
        unique.dedup();
        let db = crate::util::db(env)?;
        let mut stmts = Vec::new();
        for label_id in unique {
            stmts.push(prep(
                &db,
                "INSERT OR IGNORE INTO issue_label (issue_id, label_id) VALUES (?, ?)",
                &[issue_id.into(), label_id.into()],
            )?);
        }
        batch(env, stmts).await?;
    }

    record_activity(
        env,
        issue_id,
        &user.id,
        "created",
        None,
        Some(json!({ "title": title, "column": column.name })),
    )
    .await?;

    let row = load_issue(env, issue_id)
        .await?
        .ok_or_else(|| ApiError::internal("created issue missing"))?;
    crate::handlers::platform::emit_issue_event(env, project_id, "issue.created", issue_id).await;
    let issue_label = format!("{}-{}", row.project_key, row.sequence_number);
    if let Some(assignee) = &row.assignee_user_id {
        crate::handlers::notify::on_issue_assigned(
            env,
            access,
            issue_id,
            user,
            &issue_label,
            assignee,
        )
        .await;
    }
    if !row.description.is_empty() {
        crate::handlers::notify::on_issue_mentions(env, access, issue_id, user, &row.description)
            .await;
    }
    Ok(ApiResponse::created(issue_dto(&row)))
}

fn finish_query(req: &HttpReq, extra: bool) -> Result<(), ApiError> {
    let _ = query_bool(req, "includeArchived");
    let _ = extra;
    Ok(())
}

pub async fn list_issues(
    env: &Env,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    finish_query(req, false)?;
    let project_id = access.project.id;
    let mut sql = String::from(ISSUE_SELECT);
    sql.push_str(" WHERE i.project_id = ?");
    let mut vals: Vec<Val> = vec![project_id.into()];
    if !query_bool(req, "includeArchived") {
        sql.push_str(" AND i.archived_at IS NULL");
    }
    if let Some(column_id) = query_i64(req, "columnId")? {
        sql.push_str(" AND i.column_id = ?");
        vals.push(column_id.into());
    }
    if let Some(type_id) = query_i64(req, "typeId")? {
        sql.push_str(" AND i.type_id = ?");
        vals.push(type_id.into());
    }
    if let Some(parent_id) = query_i64(req, "parentId")? {
        sql.push_str(" AND i.parent_id = ?");
        vals.push(parent_id.into());
    }
    if let Some(cycle_id) = query_i64(req, "cycleId")? {
        sql.push_str(" AND i.cycle_id = ?");
        vals.push(cycle_id.into());
    }
    if let Some(initiative_id) = query_i64(req, "initiativeId")? {
        sql.push_str(" AND i.initiative_id = ?");
        vals.push(initiative_id.into());
    }
    if let Some(assignee) = req.query.get("assigneeUserId").filter(|v| !v.is_empty()) {
        sql.push_str(" AND i.assignee_user_id = ?");
        vals.push(assignee.clone().into());
    }
    if let Some(delegate) = req.query.get("delegateUserId").filter(|v| !v.is_empty()) {
        sql.push_str(" AND i.delegate_user_id = ?");
        vals.push(delegate.clone().into());
    }
    if let Some(priority) = req.query.get("priority").filter(|v| !v.is_empty()) {
        validate_priority(priority)?;
        sql.push_str(" AND i.priority = ?");
        vals.push(priority.clone().into());
    }
    if let Some(state_types) = req.query.get("stateTypes").filter(|v| !v.is_empty()) {
        let parts: Vec<&str> = state_types
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !parts.is_empty() {
            let placeholders = vec!["?"; parts.len()].join(", ");
            sql.push_str(&format!(" AND c.state_type IN ({placeholders})"));
            for p in parts {
                match p {
                    "backlog" | "unstarted" | "started" | "completed" | "canceled" => {
                        vals.push(p.into())
                    }
                    other => {
                        return Err(ApiError::bad_request(format!(
                            "Unknown state type: {other}"
                        )))
                    }
                }
            }
        }
    }
    if let Some(label_csv) = req.query.get("labelIds").filter(|v| !v.is_empty()) {
        let ids: Vec<i64> = label_csv
            .split(',')
            .filter_map(|s| s.trim().parse::<i64>().ok())
            .collect();
        if !ids.is_empty() {
            let placeholders = vec!["?"; ids.len()].join(", ");
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM issue_label il WHERE il.issue_id = i.id AND il.label_id IN ({placeholders}))"
            ));
            for id in ids {
                vals.push(id.into());
            }
        }
    }
    if let Some(q) = req
        .query
        .get("q")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let pattern = format!("%{q}%");
        sql.push_str(" AND (i.title LIKE ? OR i.description LIKE ?)");
        vals.push(pattern.clone().into());
        vals.push(pattern.into());
    }
    if req.query.get("sort").map(String::as_str) == Some("position") {
        sql.push_str(" ORDER BY i.column_id, i.position, i.id");
    } else {
        sql.push_str(" ORDER BY i.updated_at DESC, i.id DESC");
    }
    let limit = page_limit(req, 100, 500);
    let offset = page_offset(req);
    sql.push_str(" LIMIT ? OFFSET ?");
    vals.push(limit.into());
    vals.push(offset.into());

    let rows: Vec<IssueRow> = all(env, &sql, &vals).await?;
    let items: Vec<_> = rows.iter().map(issue_dto).collect();
    Ok(ApiResponse::ok(items))
}

pub async fn board_issues(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let sql = format!(
        "{ISSUE_SELECT} WHERE i.project_id = ? AND i.archived_at IS NULL ORDER BY i.column_id, i.position, i.id"
    );
    let rows: Vec<IssueRow> = all(env, &sql, &[access.project.id.into()]).await?;
    let items: Vec<_> = rows.iter().map(issue_dto).collect();
    Ok(ApiResponse::ok(items))
}

pub async fn archived_issues(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let sql = format!(
        "{ISSUE_SELECT} WHERE i.project_id = ? AND i.archived_at IS NOT NULL ORDER BY i.archived_at DESC"
    );
    let rows: Vec<IssueRow> = all(env, &sql, &[access.project.id.into()]).await?;
    let items: Vec<_> = rows.iter().map(issue_dto).collect();
    Ok(ApiResponse::ok(items))
}

async fn comments_json(env: &Env, issue_id: i64) -> Result<Vec<serde_json::Value>, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        body: String,
        author_user_id: Option<String>,
        author_name: Option<String>,
        author_image: Option<String>,
        created_at: String,
        updated_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT c.id, c.body, c.author_user_id, u.name AS author_name, u.image AS author_image, c.created_at, c.updated_at FROM issue_comment c LEFT JOIN \"user\" u ON u.id = c.author_user_id WHERE c.issue_id = ? ORDER BY c.created_at, c.id",
        &[issue_id.into()],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "body": r.body,
                "authorUserId": r.author_user_id,
                "authorName": r.author_name,
                "authorImage": r.author_image,
                "createdAt": r.created_at,
                "updatedAt": r.updated_at,
            })
        })
        .collect())
}

async fn links_json(env: &Env, issue_id: i64) -> Result<Vec<serde_json::Value>, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        kind: String,
        other_id: i64,
        other_seq: i64,
        other_title: String,
        other_project_key: String,
        other_archived_at: Option<String>,
    }
    let outward: Vec<Row> = all(
        env,
        "SELECT l.id, l.kind, t.id AS other_id, t.sequence_number AS other_seq, t.title AS other_title, p.key AS other_project_key, t.archived_at AS other_archived_at FROM issue_link l JOIN issue t ON t.id = l.target_issue_id JOIN project p ON p.id = t.project_id WHERE l.issue_id = ? ORDER BY l.id",
        &[issue_id.into()],
    )
    .await?;
    let inward: Vec<Row> = all(
        env,
        "SELECT l.id, l.kind, t.id AS other_id, t.sequence_number AS other_seq, t.title AS other_title, p.key AS other_project_key, t.archived_at AS other_archived_at FROM issue_link l JOIN issue t ON t.id = l.issue_id JOIN project p ON p.id = t.project_id WHERE l.target_issue_id = ? ORDER BY l.id",
        &[issue_id.into()],
    )
    .await?;
    let mut out = Vec::new();
    for r in outward {
        out.push(json!({
            "id": r.id,
            "kind": r.kind,
            "direction": "outward",
            "issue": {
                "id": r.other_id,
                "identifier": format!("{}-{}", r.other_project_key, r.other_seq),
                "title": r.other_title,
                "archived": r.other_archived_at.is_some(),
            },
        }));
    }
    for r in inward {
        let kind = match r.kind.as_str() {
            "blocks" => "blocked_by",
            "duplicates" => "duplicated_by",
            other => other,
        };
        out.push(json!({
            "id": r.id,
            "kind": kind,
            "direction": "inward",
            "issue": {
                "id": r.other_id,
                "identifier": format!("{}-{}", r.other_project_key, r.other_seq),
                "title": r.other_title,
                "archived": r.other_archived_at.is_some(),
            },
        }));
    }
    Ok(out)
}

async fn subtasks_json(env: &Env, issue: &IssueRow) -> Result<Vec<serde_json::Value>, ApiError> {
    let sql = format!(
        "{ISSUE_SELECT} WHERE i.parent_id = ? AND i.archived_at IS NULL ORDER BY i.position, i.id LIMIT 200"
    );
    let rows: Vec<IssueRow> = all(env, &sql, &[issue.id.into()]).await?;
    Ok(rows.iter().map(issue_ref).collect())
}

async fn attachments_json(env: &Env, issue_id: i64) -> Result<Vec<serde_json::Value>, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        public_id: String,
        name: String,
        content_type: String,
        size: i64,
        uploaded_by_user_id: Option<String>,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, public_id, name, content_type, size, uploaded_by_user_id, created_at FROM attachment WHERE issue_id = ? ORDER BY id",
        &[issue_id.into()],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "publicId": r.public_id,
                "name": r.name,
                "contentType": r.content_type,
                "size": r.size,
                "uploadedByUserId": r.uploaded_by_user_id,
                "createdAt": r.created_at,
                "url": format!("/attachments/{}/raw", r.public_id),
            })
        })
        .collect())
}

async fn issue_detail(env: &Env, row: IssueRow) -> Result<serde_json::Value, ApiError> {
    let comments = comments_json(env, row.id).await?;
    let links = links_json(env, row.id).await?;
    let subtasks = subtasks_json(env, &row).await?;
    let attachments = attachments_json(env, row.id).await?;
    let activity = activity_json(env, row.id).await?;
    let parent = match row.parent_id {
        Some(parent_id) => match load_issue(env, parent_id).await? {
            Some(parent) => Some(issue_ref(&parent)),
            None => None,
        },
        None => None,
    };
    let mut dto = issue_dto(&row);
    if let Some(obj) = dto.as_object_mut() {
        obj.insert("comments".into(), json!(comments));
        obj.insert("links".into(), json!(links));
        obj.insert("subtasks".into(), json!(subtasks));
        obj.insert("attachments".into(), json!(attachments));
        obj.insert("activity".into(), json!(activity));
        obj.insert("parent".into(), json!(parent));
    }
    Ok(dto)
}

pub async fn get_issue_by_sequence(
    env: &Env,
    access: &ProjectAccess,
    sequence_number: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("work_items", "read")?;
    let sql = format!("{ISSUE_SELECT} WHERE i.project_id = ? AND i.sequence_number = ?");
    let row: Option<IssueRow> = first(
        env,
        &sql,
        &[access.project.id.into(), sequence_number.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Issue"))?;
    Ok(ApiResponse::ok(issue_detail(env, row).await?))
}

pub async fn get_issue(env: &Env, user: &AuthUser, issue_id: i64) -> Result<ApiResponse, ApiError> {
    let (row, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "read")?;
    Ok(ApiResponse::ok(issue_detail(env, row).await?))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateIssueBody {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    column_id: Option<i64>,
    #[serde(default)]
    position: Option<f64>,
    #[serde(default, deserialize_with = "double_option")]
    priority: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    assignee_user_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    delegate_user_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    type_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    parent_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    cycle_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    initiative_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    estimate_points: Option<Option<f64>>,
    #[serde(default, deserialize_with = "double_option")]
    estimate_minutes: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    start_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    due_date: Option<Option<String>>,
    #[serde(default)]
    label_ids: Option<Vec<i64>>,
}

pub async fn update_issue(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    let body: UpdateIssueBody = parse_json(&req.body)?;
    let project_id = issue.project_id;

    let mut sets: Vec<&str> = Vec::new();
    let mut vals: Vec<Val> = Vec::new();
    let mut events: Vec<(String, serde_json::Value, serde_json::Value)> = Vec::new();

    if let Some(title) = &body.title {
        let title = require_text("title", title, 1, 500)?;
        if title != issue.title {
            events.push(("title".into(), json!(issue.title), json!(title)));
            sets.push("title = ?");
            vals.push(title.into());
        }
    }
    if let Some(description) = &body.description {
        if description.chars().count() > 50_000 {
            return Err(ApiError::bad_request("\"description\" is too long"));
        }
        if description != &issue.description {
            events.push((
                "description".into(),
                json!(issue.description),
                json!(description),
            ));
            sets.push("description = ?");
            vals.push(description.clone().into());
        }
    }
    let mut column_changed_name: Option<(String, String)> = None;
    let mut assignee_changed: Option<String> = None;
    if let Some(column_id) = body.column_id {
        if column_id != issue.column_id {
            let column = project_column(env, project_id, column_id).await?;
            check_wip_limit(env, &column, Some(issue.id)).await?;
            let old_column = project_column(env, project_id, issue.column_id).await?;
            column_changed_name = Some((old_column.name, column.name));
            sets.push("column_id = ?");
            vals.push(column_id.into());
            sets.push("status_since = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')");
        }
    }
    if let Some(position) = body.position {
        sets.push("position = ?");
        vals.push(position.into());
    }
    if let Some(priority) = &body.priority {
        let new_priority = match priority {
            Some(p) => Some(validate_priority(p)?),
            None => None,
        };
        if new_priority != issue.priority {
            events.push((
                "priority".into(),
                json!(issue.priority),
                json!(new_priority),
            ));
            sets.push("priority = ?");
            vals.push(Val::from(new_priority));
        }
    }
    if let Some(assignee) = &body.assignee_user_id {
        if let Some(user_id) = assignee {
            ensure_member(env, project_id, user_id).await?;
        }
        if assignee != &issue.assignee_user_id {
            events.push((
                "assignee".into(),
                json!(issue.assignee_user_id),
                json!(assignee),
            ));
            sets.push("assignee_user_id = ?");
            vals.push(Val::from(assignee.clone()));
            assignee_changed = assignee.clone();
        }
    }
    if let Some(delegate) = &body.delegate_user_id {
        if let Some(user_id) = delegate {
            ensure_member(env, project_id, user_id).await?;
        }
        if delegate != &issue.delegate_user_id {
            events.push((
                "delegate".into(),
                json!(issue.delegate_user_id),
                json!(delegate),
            ));
            sets.push("delegate_user_id = ?");
            vals.push(Val::from(delegate.clone()));
        }
    }
    if let Some(type_id) = body.type_id {
        verify_issue_type(env, project_id, type_id).await?;
        if type_id != issue.type_id {
            events.push(("type".into(), json!(issue.type_id), json!(type_id)));
            sets.push("type_id = ?");
            vals.push(Val::from(type_id));
        }
    }
    if let Some(parent_id) = body.parent_id {
        if let Some(pid) = parent_id {
            verify_parent(env, project_id, pid, Some(issue.id)).await?;
        }
        if parent_id != issue.parent_id {
            events.push(("parent".into(), json!(issue.parent_id), json!(parent_id)));
            sets.push("parent_id = ?");
            vals.push(Val::from(parent_id));
        }
    }
    if let Some(cycle_id) = body.cycle_id {
        verify_cycle(env, project_id, cycle_id).await?;
        if cycle_id != issue.cycle_id {
            events.push(("cycle".into(), json!(issue.cycle_id), json!(cycle_id)));
            sets.push("cycle_id = ?");
            vals.push(Val::from(cycle_id));
        }
    }
    if let Some(initiative_id) = body.initiative_id {
        verify_initiative(env, access.project.workspace_id, initiative_id).await?;
        if initiative_id != issue.initiative_id {
            events.push((
                "initiative".into(),
                json!(issue.initiative_id),
                json!(initiative_id),
            ));
            sets.push("initiative_id = ?");
            vals.push(Val::from(initiative_id));
        }
    }
    if let Some(points) = body.estimate_points {
        validate_estimate_points(points)?;
        if points != issue.estimate_points {
            events.push((
                "estimatePoints".into(),
                json!(issue.estimate_points),
                json!(points),
            ));
            sets.push("estimate_points = ?");
            vals.push(Val::from(points));
        }
    }
    if let Some(minutes) = body.estimate_minutes {
        validate_estimate_minutes(minutes)?;
        if minutes != issue.estimate_minutes {
            events.push((
                "estimateMinutes".into(),
                json!(issue.estimate_minutes),
                json!(minutes),
            ));
            sets.push("estimate_minutes = ?");
            vals.push(Val::from(minutes));
        }
    }
    if let Some(start_date) = &body.start_date {
        let value = validate_date("startDate", start_date.as_deref())?;
        if value != issue.start_date {
            events.push(("startDate".into(), json!(issue.start_date), json!(value)));
            sets.push("start_date = ?");
            vals.push(Val::from(value));
        }
    }
    if let Some(due_date) = &body.due_date {
        let value = validate_date("dueDate", due_date.as_deref())?;
        if value != issue.due_date {
            events.push(("dueDate".into(), json!(issue.due_date), json!(value)));
            sets.push("due_date = ?");
            vals.push(Val::from(value));
        }
    }

    if let Some(label_ids) = &body.label_ids {
        verify_labels(env, project_id, label_ids).await?;
        let db = crate::util::db(env)?;
        let mut stmts = vec![prep(
            &db,
            "DELETE FROM issue_label WHERE issue_id = ?",
            &[issue.id.into()],
        )?];
        let mut unique = label_ids.clone();
        unique.sort_unstable();
        unique.dedup();
        for label_id in unique {
            stmts.push(prep(
                &db,
                "INSERT OR IGNORE INTO issue_label (issue_id, label_id) VALUES (?, ?)",
                &[issue.id.into(), label_id.into()],
            )?);
        }
        batch(env, stmts).await?;
    }

    if sets.is_empty() && body.label_ids.is_none() {
        return Ok(ApiResponse::ok(issue_dto(&issue)));
    }
    sets.push("updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')");
    vals.push(issue.id.into());
    let sql = format!("UPDATE issue SET {} WHERE id = ?", sets.join(", "));
    run(env, &sql, &vals).await?;

    if let Some((from, to)) = &column_changed_name {
        record_activity(
            env,
            issue.id,
            &user.id,
            "moved",
            Some("status"),
            Some(json!({ "from": from, "to": to })),
        )
        .await?;
    }
    for (field, from, to) in events {
        record_activity(
            env,
            issue.id,
            &user.id,
            "updated",
            Some(&field),
            Some(json!({ "from": from, "to": to })),
        )
        .await?;
    }
    if body.label_ids.is_some() {
        record_activity(
            env,
            issue.id,
            &user.id,
            "labels_changed",
            Some("labels"),
            None,
        )
        .await?;
    }

    let row = load_issue(env, issue.id)
        .await?
        .ok_or_else(|| ApiError::not_found("Issue"))?;
    let issue_label = format!("{}-{}", row.project_key, row.sequence_number);
    if let Some(assignee) = &assignee_changed {
        crate::handlers::notify::on_issue_assigned(
            env,
            &access,
            issue.id,
            user,
            &issue_label,
            assignee,
        )
        .await;
    }
    if let Some((_, to)) = &column_changed_name {
        crate::handlers::notify::on_issue_status_changed(
            env,
            &access,
            issue.id,
            user,
            &issue_label,
            to,
        )
        .await;
    }
    if let Some(desc) = &body.description {
        if desc != &issue.description {
            crate::handlers::notify::on_issue_mentions(env, &access, issue.id, user, desc).await;
        }
    }
    crate::handlers::platform::emit_issue_event(env, row.project_id, "issue.updated", row.id).await;
    Ok(ApiResponse::ok(issue_dto(&row)))
}

pub async fn delete_issue(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "delete")?;
    access.ensure_writable()?;
    #[derive(Deserialize)]
    struct AttachmentRow {
        r2_key: String,
    }
    let keys: Vec<AttachmentRow> = all(
        env,
        "SELECT r2_key FROM attachment WHERE issue_id = ?",
        &[issue_id.into()],
    )
    .await?;
    crate::handlers::platform::emit_issue_event(env, access.project.id, "issue.deleted", issue_id)
        .await;
    run(env, "DELETE FROM issue WHERE id = ?", &[issue_id.into()]).await?;
    if let Ok(bucket) = bucket(env) {
        for key in keys {
            let _ = bucket.delete(key.r2_key).await;
        }
    }
    let _ = issue;
    Ok(ApiResponse::no_content())
}

pub async fn set_issue_archived(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    archived: bool,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    if archived {
        run(
            env,
            "UPDATE issue SET archived_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
            &[issue.id.into()],
        )
        .await?;
        record_activity(env, issue.id, &user.id, "archived", None, None).await?;
    } else {
        run(
            env,
            "UPDATE issue SET archived_at = NULL, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
            &[issue.id.into()],
        )
        .await?;
        record_activity(env, issue.id, &user.id, "restored", None, None).await?;
    }
    let row = load_issue(env, issue.id)
        .await?
        .ok_or_else(|| ApiError::not_found("Issue"))?;
    Ok(ApiResponse::ok(issue_dto(&row)))
}

// --- Cross-project lists and search ---------------------------------------

pub async fn search_issues_all(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let q = req
        .query
        .get("q")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let exclude = query_i64(req, "excludeProjectId")?;
    let limit = page_limit(req, 30, 100);
    let accessible = accessible_projects(env, user).await?;
    let mut hits: Vec<serde_json::Value> = Vec::new();
    for access in accessible {
        if !access.allows("work_items", "read") {
            continue;
        }
        if Some(access.project.id) == exclude {
            continue;
        }
        let mut sql = format!("{ISSUE_SELECT} WHERE i.project_id = ?");
        let mut vals: Vec<Val> = vec![access.project.id.into()];
        if let Some(q) = &q {
            sql.push_str(" AND (i.title LIKE ? OR i.description LIKE ?)");
            let pattern = format!("%{q}%");
            vals.push(pattern.clone().into());
            vals.push(pattern.into());
        }
        sql.push_str(" ORDER BY i.updated_at DESC LIMIT ?");
        vals.push(limit.into());
        let rows: Vec<IssueRow> = all(env, &sql, &vals).await?;
        for row in rows {
            let mut dto = issue_dto(&row);
            if let Some(obj) = dto.as_object_mut() {
                obj.insert("projectName".into(), json!(access.project.name));
            }
            hits.push(dto);
            if hits.len() as i64 >= limit {
                return Ok(ApiResponse::ok(hits));
            }
        }
    }
    Ok(ApiResponse::ok(hits))
}

pub async fn list_issues_all(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let limit = page_limit(req, 100, 500);
    let accessible = accessible_projects(env, user).await?;
    let mut out: Vec<serde_json::Value> = Vec::new();
    for access in accessible {
        if !access.allows("work_items", "read") {
            continue;
        }
        let mut sql = format!("{ISSUE_SELECT} WHERE i.project_id = ?");
        let mut vals: Vec<Val> = vec![access.project.id.into()];
        if !query_bool(req, "includeArchived") {
            sql.push_str(" AND i.archived_at IS NULL");
        }
        if let Some(assignee) = req.query.get("assigneeUserId").filter(|v| !v.is_empty()) {
            sql.push_str(" AND i.assignee_user_id = ?");
            vals.push(assignee.clone().into());
        }
        if let Some(priority) = req.query.get("priority").filter(|v| !v.is_empty()) {
            validate_priority(priority)?;
            sql.push_str(" AND i.priority = ?");
            vals.push(priority.clone().into());
        }
        sql.push_str(" ORDER BY i.updated_at DESC LIMIT ?");
        vals.push(limit.into());
        let rows: Vec<IssueRow> = all(env, &sql, &vals).await?;
        for row in rows {
            let mut dto = issue_dto(&row);
            if let Some(obj) = dto.as_object_mut() {
                obj.insert("projectName".into(), json!(access.project.name));
            }
            out.push(dto);
        }
    }
    out.sort_by(|a, b| {
        let au = a.get("updatedAt").and_then(|v| v.as_str()).unwrap_or("");
        let bu = b.get("updatedAt").and_then(|v| v.as_str()).unwrap_or("");
        bu.cmp(au)
    });
    out.truncate(limit as usize);
    Ok(ApiResponse::ok(out))
}

// --- Comments --------------------------------------------------------------

pub async fn list_comments(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "read")?;
    Ok(ApiResponse::ok(comments_json(env, issue.id).await?))
}

#[derive(Debug, Deserialize)]
struct CreateCommentBody {
    #[serde(default)]
    body: String,
}

pub async fn create_comment(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    let body: CreateCommentBody = parse_json(&req.body)?;
    let text = require_text("body", &body.body, 1, 50_000)?;
    let comment_id = insert(
        env,
        "INSERT INTO issue_comment (issue_id, author_user_id, body) VALUES (?, ?, ?)",
        &[issue.id.into(), user.id.clone().into(), text.clone().into()],
    )
    .await?;
    record_activity(
        env,
        issue.id,
        &user.id,
        "commented",
        None,
        Some(json!({ "commentId": comment_id })),
    )
    .await?;
    crate::handlers::platform::emit_issue_event(
        env,
        access.project.id,
        "comment.created",
        issue.id,
    )
    .await;
    let issue_label = format!("{}-{}", issue.project_key, issue.sequence_number);
    crate::handlers::notify::on_comment(env, &access, issue.id, &issue_label, user, &text).await;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        body: String,
        author_user_id: Option<String>,
        created_at: String,
        updated_at: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT id, body, author_user_id, created_at, updated_at FROM issue_comment WHERE id = ?",
        &[comment_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::internal("comment missing"))?;
    Ok(ApiResponse::created(json!({
        "id": row.id,
        "body": row.body,
        "authorUserId": row.author_user_id,
        "authorName": user.name,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
    })))
}

async fn comment_access(
    env: &Env,
    user: &AuthUser,
    comment_id: i64,
) -> Result<(i64, i64, Option<String>), ApiError> {
    #[derive(Deserialize)]
    struct Row {
        issue_id: i64,
        author_user_id: Option<String>,
    }
    let row: Option<Row> = first(
        env,
        "SELECT c.issue_id, c.author_user_id FROM issue_comment c WHERE c.id = ?",
        &[comment_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Comment"))?;
    let issue = load_issue(env, row.issue_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Issue"))?;
    let access = project_access_by_id(env, user, issue.project_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    let is_owner = row.author_user_id.as_deref() == Some(user.id.as_str());
    if !is_owner && !access.is_owner {
        return Err(ApiError::forbidden(
            "Only the author or an owner can change this comment",
        ));
    }
    Ok((row.issue_id, issue.id, row.author_user_id))
}

#[derive(Debug, Deserialize)]
struct UpdateCommentBody {
    #[serde(default)]
    body: String,
}

pub async fn update_comment(
    env: &Env,
    user: &AuthUser,
    comment_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (issue_id, _, _) = comment_access(env, user, comment_id).await?;
    let body: UpdateCommentBody = parse_json(&req.body)?;
    let text = require_text("body", &body.body, 1, 50_000)?;
    run(
        env,
        "UPDATE issue_comment SET body = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[text.clone().into(), comment_id.into()],
    )
    .await?;
    record_activity(env, issue_id, &user.id, "comment_edited", None, None).await?;
    Ok(ApiResponse::ok(json!({ "id": comment_id, "body": text })))
}

pub async fn delete_comment(
    env: &Env,
    user: &AuthUser,
    comment_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (issue_id, _, _) = comment_access(env, user, comment_id).await?;
    run(
        env,
        "DELETE FROM issue_comment WHERE id = ?",
        &[comment_id.into()],
    )
    .await?;
    record_activity(env, issue_id, &user.id, "comment_deleted", None, None).await?;
    Ok(ApiResponse::no_content())
}

async fn activity_json(env: &Env, issue_id: i64) -> Result<Vec<serde_json::Value>, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        actor_user_id: Option<String>,
        actor_name: Option<String>,
        action: String,
        subject: Option<String>,
        payload: Option<String>,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT a.id, a.actor_user_id, u.name AS actor_name, a.action, a.subject, a.payload, a.created_at FROM issue_activity a LEFT JOIN \"user\" u ON u.id = a.actor_user_id WHERE a.issue_id = ? ORDER BY a.created_at, a.id",
        &[issue_id.into()],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "actorUserId": r.actor_user_id,
                "actorName": r.actor_name,
                "action": r.action,
                "subject": r.subject,
                "payload": r.payload.and_then(|p| serde_json::from_str::<serde_json::Value>(&p).ok()),
                "createdAt": r.created_at,
            })
        })
        .collect())
}

pub async fn list_activity(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "read")?;
    Ok(ApiResponse::ok(activity_json(env, issue.id).await?))
}

// --- Issue links -----------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddLinkBody {
    #[serde(default)]
    target_issue_id: i64,
    #[serde(default)]
    kind: String,
}

pub async fn add_link(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    let body: AddLinkBody = parse_json(&req.body)?;
    let kind = one_of("kind", &body.kind, &["blocks", "relates", "duplicates"])?;
    if body.target_issue_id == issue.id {
        return Err(ApiError::bad_request("An issue cannot link to itself"));
    }
    let target = load_issue(env, body.target_issue_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Target issue"))?;
    if target.project_id != issue.project_id {
        return Err(ApiError::bad_request(
            "Linked issues must belong to the same project",
        ));
    }
    let link_id = insert(
        env,
        "INSERT INTO issue_link (issue_id, target_issue_id, kind, created_by_user_id) VALUES (?, ?, ?, ?)",
        &[
            issue.id.into(),
            target.id.into(),
            kind.clone().into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    record_activity(
        env,
        issue.id,
        &user.id,
        "linked",
        Some(&kind),
        Some(json!({ "target": format!("{}-{}", target.project_key, target.sequence_number) })),
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": link_id,
        "kind": kind,
        "direction": "outward",
        "issue": issue_ref(&target),
    })))
}

pub async fn remove_link(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    link_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    let result = run(
        env,
        "DELETE FROM issue_link WHERE id = ? AND issue_id = ?",
        &[link_id.into(), issue.id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Link"));
    }
    Ok(ApiResponse::no_content())
}

// --- Share links -----------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateShareBody {
    #[serde(default)]
    expires_at: Option<String>,
}

pub async fn create_share(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    if access.project.archived_at.is_some() {
        return Err(ApiError::conflict("The project is archived"));
    }
    let body: CreateShareBody = if req.body.is_empty() {
        CreateShareBody { expires_at: None }
    } else {
        parse_json(&req.body)?
    };
    let token = new_token(16)?;
    run(
        env,
        "INSERT INTO share_link (token, resource_type, resource_id, created_by_user_id, expires_at) VALUES (?, 'issue', ?, ?, ?)",
        &[
            token.clone().into(),
            issue.id.into(),
            user.id.clone().into(),
            Val::from(body.expires_at.clone()),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "token": token,
        "url": format!("/share/issue/{token}"),
        "expiresAt": body.expires_at,
    })))
}

pub async fn revoke_share(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("work_items", "edit")?;
    run(
        env,
        "DELETE FROM share_link WHERE resource_type = 'issue' AND resource_id = ?",
        &[issue.id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn get_shared_issue(env: &Env, token: &str) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        resource_id: i64,
    }
    let share: Option<Row> = first(
        env,
        "SELECT resource_id FROM share_link WHERE token = ? AND resource_type = 'issue' AND (expires_at IS NULL OR expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
        &[token.into()],
    )
    .await?;
    let share = share.ok_or_else(|| ApiError::not_found("Shared issue"))?;
    let issue = load_issue(env, share.resource_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Shared issue"))?;
    let comments = comments_json(env, issue.id).await?;
    let mut dto = issue_dto(&issue);
    if let Some(obj) = dto.as_object_mut() {
        obj.insert("comments".into(), json!(comments));
        obj.insert(
            "projectName".into(),
            json!(format!("{}.{}", issue.team_ref, issue.project_key)),
        );
    }
    Ok(ApiResponse::ok(dto))
}

// --- Attachments -----------------------------------------------------------

#[derive(Debug, Deserialize)]
struct AttachmentRow {
    id: i64,
    public_id: String,
    issue_id: i64,
    project_id: i64,
    name: String,
    content_type: String,
    size: i64,
    r2_key: String,
    uploaded_by_user_id: Option<String>,
    created_at: String,
}

pub async fn list_attachments(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("attachments", "read")?;
    Ok(ApiResponse::ok(attachments_json(env, issue.id).await?))
}

pub async fn create_attachment(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (issue, access) = issue_access(env, user, issue_id).await?;
    access.require("attachments", "create")?;
    access.ensure_writable()?;
    const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
    if req.body.is_empty() {
        return Err(ApiError::bad_request("The request body is empty"));
    }
    if req.body.len() > MAX_ATTACHMENT_BYTES {
        return Err(ApiError::bad_request("Attachments are limited to 10 MB"));
    }
    let name = req
        .query
        .get("name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string());
    if name.chars().count() > 200 {
        return Err(ApiError::bad_request("\"name\" is too long"));
    }
    let content_type = req
        .query
        .get("contentType")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let public_id = new_token(16)?;
    let r2_key = format!("attachments/{}/{}", issue.id, public_id);
    let bucket = bucket(env)?;
    bucket
        .put(r2_key.clone(), req.body.clone())
        .execute()
        .await
        .map_err(|e| ApiError::internal(format!("R2 put: {e}")))?;
    let id = insert(
        env,
        "INSERT INTO attachment (public_id, issue_id, project_id, name, content_type, size, r2_key, uploaded_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            public_id.clone().into(),
            issue.id.into(),
            issue.project_id.into(),
            name.clone().into(),
            content_type.clone().into(),
            (req.body.len() as i64).into(),
            r2_key.into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    record_activity(
        env,
        issue.id,
        &user.id,
        "attachment_added",
        Some(&name),
        Some(json!({ "attachmentId": id })),
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "publicId": public_id,
        "name": name,
        "contentType": content_type,
        "size": req.body.len(),
        "url": format!("/attachments/{}/raw", public_id),
    })))
}

pub async fn get_attachment_raw(env: &Env, public_id: &str) -> Result<ApiResponse, ApiError> {
    let row: Option<AttachmentRow> = first(
        env,
        "SELECT id, public_id, issue_id, project_id, name, content_type, size, r2_key, uploaded_by_user_id, created_at FROM attachment WHERE public_id = ?",
        &[public_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Attachment"))?;
    let bucket = bucket(env)?;
    let object = bucket
        .get(row.r2_key.clone())
        .execute()
        .await
        .map_err(|e| ApiError::internal(format!("R2 get: {e}")))?
        .ok_or_else(|| ApiError::not_found("Attachment"))?;
    let body = object
        .body()
        .ok_or_else(|| ApiError::internal("attachment body missing"))?
        .bytes()
        .await
        .map_err(|e| ApiError::internal(format!("R2 body: {e}")))?;
    let inline_types = [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "application/pdf",
        "text/plain",
    ];
    let disposition = if inline_types.contains(&row.content_type.as_str()) {
        "inline"
    } else {
        "attachment"
    };
    Ok(ApiResponse::bytes(200, &row.content_type, body)
        .header("x-content-type-options", "nosniff")
        .header("content-security-policy", "default-src 'none'; sandbox")
        .header(
            "content-disposition",
            &format!("{disposition}; filename=\"{}\"", row.name.replace('"', "")),
        )
        .header("cache-control", "private, max-age=3600"))
}

pub async fn delete_attachment(
    env: &Env,
    user: &AuthUser,
    attachment_id: i64,
) -> Result<ApiResponse, ApiError> {
    let row: Option<AttachmentRow> = first(
        env,
        "SELECT id, public_id, issue_id, project_id, name, content_type, size, r2_key, uploaded_by_user_id, created_at FROM attachment WHERE id = ?",
        &[attachment_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Attachment"))?;
    let access = project_access_by_id(env, user, row.project_id).await?;
    access.require("attachments", "delete")?;
    access.ensure_writable()?;
    if row.uploaded_by_user_id.as_deref() != Some(user.id.as_str()) && !access.is_owner {
        return Err(ApiError::forbidden(
            "Only the uploader or a project owner can delete this attachment",
        ));
    }
    run(
        env,
        "DELETE FROM attachment WHERE id = ?",
        &[attachment_id.into()],
    )
    .await?;
    if let Ok(bucket) = bucket(env) {
        let _ = bucket.delete(row.r2_key).await;
    }
    record_activity(
        env,
        row.issue_id,
        &user.id,
        "attachment_removed",
        Some(&row.name),
        Some(json!({ "attachmentId": row.id })),
    )
    .await?;
    Ok(ApiResponse::no_content())
}
