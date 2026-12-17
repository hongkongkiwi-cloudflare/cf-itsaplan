use serde::Deserialize;
use serde_json::{json, Value};
use worker::Env;

use crate::access::project_access_by_id;
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::handlers::record_activity;
use crate::util::{
    all, first, insert, parse_id, parse_json, require_optional_text, require_text, run, ApiResponse,
};
use crate::HttpReq;

fn body_json(req: &HttpReq) -> Result<Value, ApiError> {
    parse_json::<Value>(&req.body)
}

fn text_field(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(|v| v.as_str()).map(String::from)
}

fn opt_i64(body: &Value, key: &str) -> Option<i64> {
    body.get(key).and_then(|v| v.as_i64())
}

async fn issue_project(env: &Env, issue_id: i64) -> Result<i64, ApiError> {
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
    row.map(|r| r.project_id)
        .ok_or_else(|| ApiError::not_found("Issue"))
}

// ---------- Custom fields ----------

#[derive(Debug, Deserialize)]
struct CustomFieldRow {
    id: i64,
    issue_type_id: Option<i64>,
    name: String,
    field_type: String,
    member_scope: Option<String>,
    show_in_body: i64,
    position: f64,
}

#[derive(Debug, Deserialize)]
struct OptionRow {
    id: i64,
    value: String,
    color: String,
    position: f64,
}

const FIELD_TYPES: &[&str] = &[
    "text",
    "markdown",
    "url",
    "number",
    "boolean",
    "date",
    "datetime",
    "datetime_range",
    "select",
    "multi_select",
    "member",
    "multi_member",
];

async fn field_dto(env: &Env, row: CustomFieldRow) -> Result<Value, ApiError> {
    let options: Vec<OptionRow> = all(
        env,
        "SELECT id, value, color, position FROM custom_field_option WHERE field_id = ? ORDER BY position, id",
        &[row.id.into()],
    )
    .await?;
    Ok(json!({
        "id": row.id,
        "issueTypeId": row.issue_type_id,
        "name": row.name,
        "fieldType": row.field_type,
        "memberScope": row.member_scope,
        "showInBody": row.show_in_body != 0,
        "position": row.position,
        "options": options.iter().map(|o| json!({
            "id": o.id,
            "value": o.value,
            "color": o.color,
            "position": o.position,
        })).collect::<Vec<_>>(),
    }))
}

pub async fn list_custom_fields(
    env: &Env,
    access: &crate::access::ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("custom_fields", "read")?;
    let type_filter = crate::util::query_i64(req, "issueTypeId")?;
    let rows: Vec<CustomFieldRow> = if let Some(tid) = type_filter {
        all(
            env,
            "SELECT id, issue_type_id, name, field_type, member_scope, show_in_body, position FROM custom_field WHERE project_id = ? AND (issue_type_id IS NULL OR issue_type_id = ?) ORDER BY position, id",
            &[access.project.id.into(), tid.into()],
        )
        .await?
    } else {
        all(
            env,
            "SELECT id, issue_type_id, name, field_type, member_scope, show_in_body, position FROM custom_field WHERE project_id = ? ORDER BY position, id",
            &[access.project.id.into()],
        )
        .await?
    };
    let mut out = Vec::new();
    for row in rows {
        out.push(field_dto(env, row).await?);
    }
    Ok(ApiResponse::ok(out))
}

pub async fn create_custom_field(
    env: &Env,
    access: &crate::access::ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("custom_fields", "create")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let name = require_text(
        "name",
        &text_field(&body, "name").unwrap_or_default(),
        1,
        120,
    )?;
    let field_type = text_field(&body, "fieldType").unwrap_or_default();
    if !FIELD_TYPES.contains(&field_type.as_str()) {
        return Err(ApiError::bad_request("Invalid field type"));
    }
    let issue_type_id = opt_i64(&body, "issueTypeId");
    if let Some(tid) = issue_type_id {
        #[derive(Deserialize)]
        struct T {
            id: i64,
        }
        let found: Option<T> = first(
            env,
            "SELECT id FROM issue_type WHERE id = ? AND project_id = ?",
            &[tid.into(), access.project.id.into()],
        )
        .await?;
        if found.is_none() {
            return Err(ApiError::not_found("Issue type"));
        }
    }
    let member_scope = if field_type == "member" || field_type == "multi_member" {
        Some(
            text_field(&body, "memberScope")
                .filter(|s| ["all", "humans", "agents"].contains(&s.as_str()))
                .unwrap_or_else(|| "all".into()),
        )
    } else {
        None
    };
    let show_in_body = body
        .get("showInBody")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let field_id = insert(
        env,
        "INSERT INTO custom_field (project_id, issue_type_id, name, field_type, member_scope, show_in_body) VALUES (?, ?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            issue_type_id.into(),
            name.into(),
            field_type.into(),
            member_scope.into(),
            show_in_body.into(),
        ],
    )
    .await?;
    if let Some(options) = body.get("options").and_then(|v| v.as_array()) {
        for (idx, opt) in options.iter().enumerate() {
            let value = match opt {
                Value::String(s) => s.trim().to_string(),
                Value::Object(map) => map
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                _ => continue,
            };
            if value.is_empty() {
                continue;
            }
            let color = opt
                .get("color")
                .and_then(|v| v.as_str())
                .unwrap_or("#6b7280");
            run(
                env,
                "INSERT OR IGNORE INTO custom_field_option (field_id, value, color, position) VALUES (?, ?, ?, ?)",
                &[
                    field_id.into(),
                    value.into(),
                    color.into(),
                    ((idx as f64) * 1000.0).into(),
                ],
            )
            .await?;
        }
    }
    let row: CustomFieldRow = first(
        env,
        "SELECT id, issue_type_id, name, field_type, member_scope, show_in_body, position FROM custom_field WHERE id = ?",
        &[field_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("custom field missing"))?;
    Ok(ApiResponse::created(field_dto(env, row).await?))
}

pub async fn update_custom_field(
    env: &Env,
    access: &crate::access::ProjectAccess,
    field_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("custom_fields", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let row: Option<CustomFieldRow> = first(
        env,
        "SELECT id, issue_type_id, name, field_type, member_scope, show_in_body, position FROM custom_field WHERE id = ? AND project_id = ?",
        &[field_id.into(), access.project.id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Custom field"))?;
    let name = match text_field(&body, "name") {
        Some(n) => require_text("name", &n, 1, 120)?,
        None => row.name,
    };
    let field_type = match text_field(&body, "fieldType") {
        Some(t) if t != row.field_type => {
            if !FIELD_TYPES.contains(&t.as_str()) {
                return Err(ApiError::bad_request("Invalid field type"));
            }
            run(
                env,
                "DELETE FROM issue_custom_value WHERE field_id = ?",
                &[field_id.into()],
            )
            .await?;
            t
        }
        _ => row.field_type,
    };
    let show_in_body = body
        .get("showInBody")
        .and_then(|v| v.as_bool())
        .map(|b| if b { 1i64 } else { 0i64 })
        .unwrap_or(row.show_in_body);
    let member_scope = match text_field(&body, "memberScope") {
        Some(s) if ["all", "humans", "agents"].contains(&s.as_str()) => Some(s),
        _ => row.member_scope,
    };
    run(
        env,
        "UPDATE custom_field SET name = ?, field_type = ?, member_scope = ?, show_in_body = ? WHERE id = ?",
        &[
            name.into(),
            field_type.into(),
            member_scope.into(),
            show_in_body.into(),
            field_id.into(),
        ],
    )
    .await?;
    if let Some(options) = body.get("options").and_then(|v| v.as_array()) {
        let mut kept: Vec<i64> = Vec::new();
        for (idx, opt) in options.iter().enumerate() {
            let existing_id = opt.get("id").and_then(|v| v.as_i64());
            let value = opt
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if value.is_empty() {
                continue;
            }
            let color = opt
                .get("color")
                .and_then(|v| v.as_str())
                .unwrap_or("#6b7280");
            if let Some(oid) = existing_id {
                run(
                    env,
                    "UPDATE custom_field_option SET value = ?, color = ?, position = ? WHERE id = ? AND field_id = ?",
                    &[value.into(), color.into(), ((idx as f64) * 1000.0).into(), oid.into(), field_id.into()],
                )
                .await?;
                kept.push(oid);
            } else {
                run(
                    env,
                    "INSERT OR IGNORE INTO custom_field_option (field_id, value, color, position) VALUES (?, ?, ?, ?)",
                    &[field_id.into(), value.into(), color.into(), ((idx as f64) * 1000.0).into()],
                )
                .await?;
                #[derive(Deserialize)]
                struct IdRow {
                    id: i64,
                }
                if let Some(r) = first::<IdRow>(
                    env,
                    "SELECT id FROM custom_field_option WHERE field_id = ? AND value = ?",
                    &[
                        field_id.into(),
                        opt.get("value")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .into(),
                    ],
                )
                .await?
                {
                    kept.push(r.id);
                }
            }
        }
        let existing: Vec<OptionRow> = all(
            env,
            "SELECT id, value, color, position FROM custom_field_option WHERE field_id = ?",
            &[field_id.into()],
        )
        .await?;
        for opt in existing {
            if !kept.contains(&opt.id) {
                run(
                    env,
                    "DELETE FROM custom_field_option WHERE id = ?",
                    &[opt.id.into()],
                )
                .await?;
            }
        }
    }
    let row: CustomFieldRow = first(
        env,
        "SELECT id, issue_type_id, name, field_type, member_scope, show_in_body, position FROM custom_field WHERE id = ?",
        &[field_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("custom field missing"))?;
    Ok(ApiResponse::ok(field_dto(env, row).await?))
}

pub async fn delete_custom_field(
    env: &Env,
    access: &crate::access::ProjectAccess,
    field_id: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("custom_fields", "delete")?;
    access.ensure_writable()?;
    let result = run(
        env,
        "DELETE FROM custom_field WHERE id = ? AND project_id = ?",
        &[field_id.into(), access.project.id.into()],
    )
    .await?;
    if crate::util::changes(&result) == 0 {
        return Err(ApiError::not_found("Custom field"));
    }
    Ok(ApiResponse::no_content())
}

pub async fn set_issue_custom_value(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    field_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let project_id = issue_project(env, issue_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    #[derive(Deserialize)]
    struct FieldRow {
        id: i64,
        project_id: i64,
        field_type: String,
    }
    let field: Option<FieldRow> = first(
        env,
        "SELECT id, project_id, field_type FROM custom_field WHERE id = ?",
        &[field_id.into()],
    )
    .await?;
    let field = field
        .filter(|f| f.project_id == project_id)
        .ok_or_else(|| ApiError::not_found("Custom field"))?;
    let body = body_json(req)?;
    let value = body.get("value").cloned().unwrap_or(Value::Null);
    if value.is_null() || value.as_str() == Some("") {
        run(
            env,
            "DELETE FROM issue_custom_value WHERE issue_id = ? AND field_id = ?",
            &[issue_id.into(), field_id.into()],
        )
        .await?;
        return Ok(ApiResponse::no_content());
    }
    let stored = match field.field_type.as_str() {
        "multi_select" | "multi_member" => value.to_string(),
        _ => match &value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        },
    };
    run(
        env,
        "INSERT INTO issue_custom_value (issue_id, field_id, value) VALUES (?, ?, ?) ON CONFLICT(issue_id, field_id) DO UPDATE SET value = excluded.value",
        &[issue_id.into(), field_id.into(), stored.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        json!({ "issueId": issue_id, "fieldId": field_id, "value": value }),
    ))
}

// ---------- Checklists ----------

#[derive(Debug, Deserialize)]
struct ChecklistRow {
    id: i64,
    issue_id: i64,
    title: String,
    position: f64,
}

#[derive(Debug, Deserialize)]
struct ChecklistItemRow {
    id: i64,
    checklist_id: i64,
    text: String,
    done: i64,
    position: f64,
    assignee_user_id: Option<String>,
    due_date: Option<String>,
}

async fn checklist_json(env: &Env, row: &ChecklistRow) -> Result<Value, ApiError> {
    let items: Vec<ChecklistItemRow> = all(
        env,
        "SELECT id, checklist_id, text, done, position, assignee_user_id, due_date FROM checklist_item WHERE checklist_id = ? ORDER BY position, id",
        &[row.id.into()],
    )
    .await?;
    Ok(json!({
        "id": row.id,
        "issueId": row.issue_id,
        "title": row.title,
        "position": row.position,
        "items": items.iter().map(|i| json!({
            "id": i.id,
            "checklistId": i.checklist_id,
            "text": i.text,
            "done": i.done != 0,
            "position": i.position,
            "assigneeUserId": i.assignee_user_id,
            "dueDate": i.due_date,
        })).collect::<Vec<_>>(),
    }))
}

async fn issue_edit(env: &Env, user: &AuthUser, issue_id: i64) -> Result<(), ApiError> {
    let project_id = issue_project(env, issue_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()
}

async fn issue_read(env: &Env, user: &AuthUser, issue_id: i64) -> Result<(), ApiError> {
    let project_id = issue_project(env, issue_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("work_items", "read")
}

pub async fn list_checklists(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
) -> Result<ApiResponse, ApiError> {
    issue_read(env, user, issue_id).await?;
    let rows: Vec<ChecklistRow> = all(
        env,
        "SELECT id, issue_id, title, position FROM checklist WHERE issue_id = ? ORDER BY position, id",
        &[issue_id.into()],
    )
    .await?;
    let mut out = Vec::new();
    for r in rows {
        out.push(checklist_json(env, &r).await?);
    }
    Ok(ApiResponse::ok(out))
}

pub async fn create_checklist(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    let title =
        require_optional_text("title", &text_field(&body, "title"), 200)?.unwrap_or_default();
    #[derive(Deserialize)]
    struct MaxRow {
        m: Option<f64>,
    }
    let max: Option<MaxRow> = first(
        env,
        "SELECT MAX(position) AS m FROM checklist WHERE issue_id = ?",
        &[issue_id.into()],
    )
    .await?;
    let position = max.and_then(|m| m.m).unwrap_or(0.0) + 1000.0;
    let id = insert(
        env,
        "INSERT INTO checklist (issue_id, title, position) VALUES (?, ?, ?)",
        &[issue_id.into(), title.clone().into(), position.into()],
    )
    .await?;
    if let Some(items) = body.get("items").and_then(|v| v.as_array()) {
        for (idx, item) in items.iter().enumerate() {
            let text = item
                .as_str()
                .map(String::from)
                .or_else(|| item.get("text").and_then(|v| v.as_str()).map(String::from))
                .unwrap_or_default();
            if text.trim().is_empty() {
                continue;
            }
            run(
                env,
                "INSERT INTO checklist_item (checklist_id, text, done, position) VALUES (?, ?, ?, ?)",
                &[
                    id.into(),
                    text.into(),
                    item.get("done").and_then(|v| v.as_bool()).unwrap_or(false).into(),
                    ((idx as f64) * 1000.0).into(),
                ],
            )
            .await?;
        }
    }
    record_activity(
        env,
        issue_id,
        &user.id,
        "checklist_added",
        Some(&title),
        None,
    )
    .await?;
    let row: ChecklistRow = first(
        env,
        "SELECT id, issue_id, title, position FROM checklist WHERE id = ?",
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("checklist missing"))?;
    Ok(ApiResponse::created(checklist_json(env, &row).await?))
}

async fn checklist_issue(env: &Env, checklist_id: i64) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        issue_id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT issue_id FROM checklist WHERE id = ?",
        &[checklist_id.into()],
    )
    .await?;
    row.map(|r| r.issue_id)
        .ok_or_else(|| ApiError::not_found("Checklist"))
}

pub async fn update_checklist(
    env: &Env,
    user: &AuthUser,
    checklist_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let issue_id = checklist_issue(env, checklist_id).await?;
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    if let Some(title) = text_field(&body, "title") {
        let title = require_optional_text("title", &Some(title), 200)?.unwrap_or_default();
        run(
            env,
            "UPDATE checklist SET title = ? WHERE id = ?",
            &[title.into(), checklist_id.into()],
        )
        .await?;
    }
    if let Some(position) = body.get("position").and_then(|v| v.as_f64()) {
        run(
            env,
            "UPDATE checklist SET position = ? WHERE id = ?",
            &[position.into(), checklist_id.into()],
        )
        .await?;
    }
    let row: ChecklistRow = first(
        env,
        "SELECT id, issue_id, title, position FROM checklist WHERE id = ?",
        &[checklist_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Checklist"))?;
    Ok(ApiResponse::ok(checklist_json(env, &row).await?))
}

pub async fn delete_checklist(
    env: &Env,
    user: &AuthUser,
    checklist_id: i64,
) -> Result<ApiResponse, ApiError> {
    let issue_id = checklist_issue(env, checklist_id).await?;
    issue_edit(env, user, issue_id).await?;
    run(
        env,
        "DELETE FROM checklist WHERE id = ?",
        &[checklist_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn reorder_checklists(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    let ids = body
        .get("ids")
        .or_else(|| body.get("checklistIds"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for (idx, idv) in ids.iter().enumerate() {
        if let Some(id) = idv.as_i64() {
            run(
                env,
                "UPDATE checklist SET position = ? WHERE id = ? AND issue_id = ?",
                &[((idx as f64) * 1000.0).into(), id.into(), issue_id.into()],
            )
            .await?;
        }
    }
    list_checklists(env, user, issue_id).await
}

pub async fn add_checklist_item(
    env: &Env,
    user: &AuthUser,
    checklist_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let issue_id = checklist_issue(env, checklist_id).await?;
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    let text = require_text(
        "text",
        &text_field(&body, "text").unwrap_or_default(),
        1,
        500,
    )?;
    #[derive(Deserialize)]
    struct MaxRow {
        m: Option<f64>,
    }
    let max: Option<MaxRow> = first(
        env,
        "SELECT MAX(position) AS m FROM checklist_item WHERE checklist_id = ?",
        &[checklist_id.into()],
    )
    .await?;
    let position = max.and_then(|m| m.m).unwrap_or(0.0) + 1000.0;
    let id = insert(
        env,
        "INSERT INTO checklist_item (checklist_id, text, position, done, assignee_user_id, due_date) VALUES (?, ?, ?, ?, ?, ?)",
        &[
            checklist_id.into(),
            text.clone().into(),
            position.into(),
            body.get("done").and_then(|v| v.as_bool()).unwrap_or(false).into(),
            text_field(&body, "assigneeUserId").into(),
            text_field(&body, "dueDate").into(),
        ],
    )
    .await?;
    Ok(ApiResponse::created(json!({
        "id": id,
        "checklistId": checklist_id,
        "text": text,
        "done": body.get("done").and_then(|v| v.as_bool()).unwrap_or(false),
        "position": position,
    })))
}

pub async fn batch_checklist_items(
    env: &Env,
    user: &AuthUser,
    checklist_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let issue_id = checklist_issue(env, checklist_id).await?;
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    if let Some(items) = body.get("items").and_then(|v| v.as_array()) {
        let mut idx = 0usize;
        for item in items {
            let text = item
                .as_str()
                .map(String::from)
                .or_else(|| item.get("text").and_then(|v| v.as_str()).map(String::from))
                .unwrap_or_default();
            if text.trim().is_empty() {
                continue;
            }
            run(
                env,
                "INSERT INTO checklist_item (checklist_id, text, done, position) VALUES (?, ?, ?, ?)",
                &[
                    checklist_id.into(),
                    text.into(),
                    item.get("done").and_then(|v| v.as_bool()).unwrap_or(false).into(),
                    ((idx as f64) * 1000.0).into(),
                ],
            )
            .await?;
            idx += 1;
        }
    }
    let row: ChecklistRow = first(
        env,
        "SELECT id, issue_id, title, position FROM checklist WHERE id = ?",
        &[checklist_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Checklist"))?;
    Ok(ApiResponse::ok(checklist_json(env, &row).await?))
}

async fn item_checklist(env: &Env, item_id: i64) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        checklist_id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT checklist_id FROM checklist_item WHERE id = ?",
        &[item_id.into()],
    )
    .await?;
    row.map(|r| r.checklist_id)
        .ok_or_else(|| ApiError::not_found("Checklist item"))
}

pub async fn update_checklist_item(
    env: &Env,
    user: &AuthUser,
    item_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let checklist_id = item_checklist(env, item_id).await?;
    let issue_id = checklist_issue(env, checklist_id).await?;
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    if let Some(text) = text_field(&body, "text") {
        let text = require_text("text", &text, 1, 500)?;
        run(
            env,
            "UPDATE checklist_item SET text = ? WHERE id = ?",
            &[text.into(), item_id.into()],
        )
        .await?;
    }
    if let Some(done) = body.get("done").and_then(|v| v.as_bool()) {
        run(
            env,
            "UPDATE checklist_item SET done = ? WHERE id = ?",
            &[done.into(), item_id.into()],
        )
        .await?;
    }
    if let Some(position) = body.get("position").and_then(|v| v.as_f64()) {
        run(
            env,
            "UPDATE checklist_item SET position = ? WHERE id = ?",
            &[position.into(), item_id.into()],
        )
        .await?;
    }
    if body.get("assigneeUserId").is_some() {
        run(
            env,
            "UPDATE checklist_item SET assignee_user_id = ? WHERE id = ?",
            &[text_field(&body, "assigneeUserId").into(), item_id.into()],
        )
        .await?;
    }
    if body.get("dueDate").is_some() {
        run(
            env,
            "UPDATE checklist_item SET due_date = ? WHERE id = ?",
            &[text_field(&body, "dueDate").into(), item_id.into()],
        )
        .await?;
    }
    let row: ChecklistItemRow = first(
        env,
        "SELECT id, checklist_id, text, done, position, assignee_user_id, due_date FROM checklist_item WHERE id = ?",
        &[item_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Checklist item"))?;
    Ok(ApiResponse::ok(json!({
        "id": row.id,
        "checklistId": row.checklist_id,
        "text": row.text,
        "done": row.done != 0,
        "position": row.position,
        "assigneeUserId": row.assignee_user_id,
        "dueDate": row.due_date,
    })))
}

pub async fn delete_checklist_item(
    env: &Env,
    user: &AuthUser,
    item_id: i64,
) -> Result<ApiResponse, ApiError> {
    let checklist_id = item_checklist(env, item_id).await?;
    let issue_id = checklist_issue(env, checklist_id).await?;
    issue_edit(env, user, issue_id).await?;
    run(
        env,
        "DELETE FROM checklist_item WHERE id = ?",
        &[item_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn reorder_checklist_items(
    env: &Env,
    user: &AuthUser,
    checklist_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let issue_id = checklist_issue(env, checklist_id).await?;
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    let ids = body
        .get("ids")
        .or_else(|| body.get("itemIds"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for (idx, idv) in ids.iter().enumerate() {
        if let Some(id) = idv.as_i64() {
            run(
                env,
                "UPDATE checklist_item SET position = ? WHERE id = ? AND checklist_id = ?",
                &[
                    ((idx as f64) * 1000.0).into(),
                    id.into(),
                    checklist_id.into(),
                ],
            )
            .await?;
        }
    }
    let row: ChecklistRow = first(
        env,
        "SELECT id, issue_id, title, position FROM checklist WHERE id = ?",
        &[checklist_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Checklist"))?;
    Ok(ApiResponse::ok(checklist_json(env, &row).await?))
}

// ---------- Work logs ----------

#[derive(Debug, Deserialize)]
struct WorkLogRow {
    id: i64,
    issue_id: i64,
    user_id: Option<String>,
    minutes: i64,
    note: String,
    started_at: String,
    created_at: String,
}

fn worklog_json(r: &WorkLogRow) -> Value {
    json!({
        "id": r.id,
        "issueId": r.issue_id,
        "userId": r.user_id,
        "minutes": r.minutes,
        "note": r.note,
        "startedAt": r.started_at,
        "createdAt": r.created_at,
    })
}

pub async fn list_worklogs(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
) -> Result<ApiResponse, ApiError> {
    issue_read(env, user, issue_id).await?;
    let rows: Vec<WorkLogRow> = all(
        env,
        "SELECT id, issue_id, user_id, minutes, note, started_at, created_at FROM work_log WHERE issue_id = ? ORDER BY started_at DESC, id DESC",
        &[issue_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(worklog_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_worklog(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    let minutes = body.get("minutes").and_then(|v| v.as_i64()).unwrap_or(0);
    if !(1..=1440).contains(&minutes) {
        return Err(ApiError::bad_request(
            "\"minutes\" must be between 1 and 1440",
        ));
    }
    let note = require_optional_text("note", &text_field(&body, "note"), 2000)?.unwrap_or_default();
    let started_at = text_field(&body, "startedAt");
    let id = if let Some(started) = started_at {
        insert(
            env,
            "INSERT INTO work_log (issue_id, user_id, minutes, note, started_at) VALUES (?, ?, ?, ?, ?)",
            &[issue_id.into(), user.id.clone().into(), minutes.into(), note.into(), started.into()],
        )
        .await?
    } else {
        insert(
            env,
            "INSERT INTO work_log (issue_id, user_id, minutes, note) VALUES (?, ?, ?, ?)",
            &[
                issue_id.into(),
                user.id.clone().into(),
                minutes.into(),
                note.into(),
            ],
        )
        .await?
    };
    let row: WorkLogRow = first(
        env,
        "SELECT id, issue_id, user_id, minutes, note, started_at, created_at FROM work_log WHERE id = ?",
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("work log missing"))?;
    Ok(ApiResponse::created(worklog_json(&row)))
}

async fn worklog_issue(env: &Env, worklog_id: i64) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        issue_id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT issue_id FROM work_log WHERE id = ?",
        &[worklog_id.into()],
    )
    .await?;
    row.map(|r| r.issue_id)
        .ok_or_else(|| ApiError::not_found("Work log"))
}

pub async fn update_worklog(
    env: &Env,
    user: &AuthUser,
    worklog_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let issue_id = worklog_issue(env, worklog_id).await?;
    issue_edit(env, user, issue_id).await?;
    let body = body_json(req)?;
    if let Some(minutes) = body.get("minutes").and_then(|v| v.as_i64()) {
        if !(1..=1440).contains(&minutes) {
            return Err(ApiError::bad_request(
                "\"minutes\" must be between 1 and 1440",
            ));
        }
        run(
            env,
            "UPDATE work_log SET minutes = ? WHERE id = ?",
            &[minutes.into(), worklog_id.into()],
        )
        .await?;
    }
    if let Some(note) = text_field(&body, "note") {
        let note = require_optional_text("note", &Some(note), 2000)?.unwrap_or_default();
        run(
            env,
            "UPDATE work_log SET note = ? WHERE id = ?",
            &[note.into(), worklog_id.into()],
        )
        .await?;
    }
    if let Some(started) = text_field(&body, "startedAt") {
        run(
            env,
            "UPDATE work_log SET started_at = ? WHERE id = ?",
            &[started.into(), worklog_id.into()],
        )
        .await?;
    }
    let row: WorkLogRow = first(
        env,
        "SELECT id, issue_id, user_id, minutes, note, started_at, created_at FROM work_log WHERE id = ?",
        &[worklog_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Work log"))?;
    Ok(ApiResponse::ok(worklog_json(&row)))
}

pub async fn delete_worklog(
    env: &Env,
    user: &AuthUser,
    worklog_id: i64,
) -> Result<ApiResponse, ApiError> {
    let issue_id = worklog_issue(env, worklog_id).await?;
    issue_edit(env, user, issue_id).await?;
    run(
        env,
        "DELETE FROM work_log WHERE id = ?",
        &[worklog_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

// ---------- Issue templates ----------

#[derive(Debug, Deserialize)]
struct TemplateRow {
    id: i64,
    project_id: i64,
    name: String,
    description: String,
    defaults: String,
    position: f64,
}

fn template_json(r: &TemplateRow) -> Value {
    let defaults: Value = serde_json::from_str(&r.defaults).unwrap_or(json!({}));
    json!({
        "id": r.id,
        "projectId": r.project_id,
        "name": r.name,
        "description": r.description,
        "defaults": defaults,
        "position": r.position,
    })
}

pub async fn list_issue_templates(
    env: &Env,
    access: &crate::access::ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("issue_templates", "read")?;
    let rows: Vec<TemplateRow> = all(
        env,
        "SELECT id, project_id, name, description, defaults, position FROM issue_template WHERE project_id = ? ORDER BY position, id",
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(template_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_issue_template(
    env: &Env,
    user: &AuthUser,
    access: &crate::access::ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("issue_templates", "create")?;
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
    let defaults = body
        .get("defaults")
        .cloned()
        .unwrap_or(json!({}))
        .to_string();
    let id = insert(
        env,
        "INSERT INTO issue_template (project_id, name, description, defaults, created_by_user_id) VALUES (?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            name.into(),
            description.into(),
            defaults.into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    let row: TemplateRow = first(
        env,
        "SELECT id, project_id, name, description, defaults, position FROM issue_template WHERE id = ?",
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("template missing"))?;
    Ok(ApiResponse::created(template_json(&row)))
}

pub async fn update_issue_template(
    env: &Env,
    access: &crate::access::ProjectAccess,
    template_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("issue_templates", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    if let Some(name) = text_field(&body, "name") {
        let name = require_text("name", &name, 1, 120)?;
        run(
            env,
            "UPDATE issue_template SET name = ? WHERE id = ? AND project_id = ?",
            &[name.into(), template_id.into(), access.project.id.into()],
        )
        .await?;
    }
    if let Some(description) = text_field(&body, "description") {
        let description =
            require_optional_text("description", &Some(description), 2000)?.unwrap_or_default();
        run(
            env,
            "UPDATE issue_template SET description = ? WHERE id = ? AND project_id = ?",
            &[
                description.into(),
                template_id.into(),
                access.project.id.into(),
            ],
        )
        .await?;
    }
    if let Some(defaults) = body.get("defaults") {
        run(
            env,
            "UPDATE issue_template SET defaults = ? WHERE id = ? AND project_id = ?",
            &[
                defaults.to_string().into(),
                template_id.into(),
                access.project.id.into(),
            ],
        )
        .await?;
    }
    let row: Option<TemplateRow> = first(
        env,
        "SELECT id, project_id, name, description, defaults, position FROM issue_template WHERE id = ? AND project_id = ?",
        &[template_id.into(), access.project.id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Issue template"))?;
    Ok(ApiResponse::ok(template_json(&row)))
}

pub async fn delete_issue_template(
    env: &Env,
    access: &crate::access::ProjectAccess,
    template_id: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("issue_templates", "delete")?;
    access.ensure_writable()?;
    let result = run(
        env,
        "DELETE FROM issue_template WHERE id = ? AND project_id = ?",
        &[template_id.into(), access.project.id.into()],
    )
    .await?;
    if crate::util::changes(&result) == 0 {
        return Err(ApiError::not_found("Issue template"));
    }
    Ok(ApiResponse::no_content())
}

// ---------- Issue move, watchers, favorites, reactions ----------

pub async fn move_issue(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let project_id = issue_project(env, issue_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("work_items", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let column_id = opt_i64(&body, "columnId")
        .ok_or_else(|| ApiError::bad_request("\"columnId\" is required"))?;
    #[derive(Deserialize)]
    struct ColRow {
        id: i64,
    }
    let col: Option<ColRow> = first(
        env,
        "SELECT id FROM \"column\" WHERE id = ? AND project_id = ?",
        &[column_id.into(), project_id.into()],
    )
    .await?;
    if col.is_none() {
        return Err(ApiError::not_found("Column"));
    }
    let position = body.get("position").and_then(|v| v.as_f64()).unwrap_or(0.0);
    run(
        env,
        "UPDATE issue SET column_id = ?, position = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[column_id.into(), position.into(), issue_id.into()],
    )
    .await?;
    record_activity(
        env,
        issue_id,
        &user.id,
        "moved",
        None,
        Some(json!({ "columnId": column_id, "position": position })),
    )
    .await?;
    Ok(ApiResponse::ok(
        json!({ "id": issue_id, "columnId": column_id, "position": position }),
    ))
}

async fn issue_workspace(env: &Env, issue_id: i64) -> Result<(i64, i64), ApiError> {
    #[derive(Deserialize)]
    struct Row {
        project_id: i64,
        workspace_id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT p.id AS project_id, t.workspace_id AS workspace_id FROM issue i JOIN project p ON p.id = i.project_id JOIN team t ON t.id = p.team_id WHERE i.id = ?",
        &[issue_id.into()],
    )
    .await?;
    row.map(|r| (r.project_id, r.workspace_id))
        .ok_or_else(|| ApiError::not_found("Issue"))
}

pub async fn favorite_issue(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    add: bool,
) -> Result<ApiResponse, ApiError> {
    let (project_id, workspace_id) = issue_workspace(env, issue_id).await?;
    let access = project_access_by_id(env, user, project_id).await?;
    access.require("work_items", "read")?;
    if add {
        run(
            env,
            "INSERT OR IGNORE INTO favorite (workspace_id, user_id, kind, target_id, project_id, position) VALUES (?, ?, 'issue', ?, ?, 0)",
            &[workspace_id.into(), user.id.clone().into(), issue_id.to_string().into(), project_id.into()],
        )
        .await?;
    } else {
        run(
            env,
            "DELETE FROM favorite WHERE user_id = ? AND workspace_id = ? AND kind = 'issue' AND target_id = ?",
            &[user.id.clone().into(), workspace_id.into(), issue_id.to_string().into()],
        )
        .await?;
    }
    Ok(ApiResponse::no_content())
}

pub async fn watch_issue(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    add: bool,
) -> Result<ApiResponse, ApiError> {
    issue_read(env, user, issue_id).await?;
    if add {
        run(
            env,
            "INSERT OR IGNORE INTO issue_watcher (issue_id, user_id) VALUES (?, ?)",
            &[issue_id.into(), user.id.clone().into()],
        )
        .await?;
    } else {
        run(
            env,
            "DELETE FROM issue_watcher WHERE issue_id = ? AND user_id = ?",
            &[issue_id.into(), user.id.clone().into()],
        )
        .await?;
    }
    Ok(ApiResponse::no_content())
}

pub async fn set_watcher(
    env: &Env,
    user: &AuthUser,
    issue_id: i64,
    target: &str,
    add: bool,
) -> Result<ApiResponse, ApiError> {
    issue_edit(env, user, issue_id).await?;
    if add {
        run(
            env,
            "INSERT OR IGNORE INTO issue_watcher (issue_id, user_id) VALUES (?, ?)",
            &[issue_id.into(), target.into()],
        )
        .await?;
    } else {
        run(
            env,
            "DELETE FROM issue_watcher WHERE issue_id = ? AND user_id = ?",
            &[issue_id.into(), target.into()],
        )
        .await?;
    }
    Ok(ApiResponse::no_content())
}

async fn comment_issue(env: &Env, comment_id: i64) -> Result<i64, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        issue_id: i64,
    }
    let row: Option<Row> = first(
        env,
        "SELECT issue_id FROM issue_comment WHERE id = ?",
        &[comment_id.into()],
    )
    .await?;
    row.map(|r| r.issue_id)
        .ok_or_else(|| ApiError::not_found("Comment"))
}

pub async fn add_reaction(
    env: &Env,
    user: &AuthUser,
    comment_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let issue_id = comment_issue(env, comment_id).await?;
    issue_read(env, user, issue_id).await?;
    let body = body_json(req)?;
    let emoji = text_field(&body, "emoji")
        .filter(|e| !e.is_empty() && e.chars().count() <= 16)
        .ok_or_else(|| ApiError::bad_request("A short emoji is required"))?;
    run(
        env,
        "INSERT OR IGNORE INTO comment_reaction (comment_id, user_id, emoji) VALUES (?, ?, ?)",
        &[comment_id.into(), user.id.clone().into(), emoji.into()],
    )
    .await?;
    reaction_list(env, comment_id).await
}

pub async fn remove_reaction(
    env: &Env,
    user: &AuthUser,
    comment_id: i64,
    emoji: &str,
) -> Result<ApiResponse, ApiError> {
    let issue_id = comment_issue(env, comment_id).await?;
    issue_read(env, user, issue_id).await?;
    run(
        env,
        "DELETE FROM comment_reaction WHERE comment_id = ? AND user_id = ? AND emoji = ?",
        &[comment_id.into(), user.id.clone().into(), emoji.into()],
    )
    .await?;
    reaction_list(env, comment_id).await
}

async fn reaction_list(env: &Env, comment_id: i64) -> Result<ApiResponse, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        emoji: String,
        n: i64,
        mine: i64,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT emoji, COUNT(*) AS n, MAX(1) AS mine FROM comment_reaction WHERE comment_id = ? GROUP BY emoji ORDER BY emoji",
        &[comment_id.into()],
    )
    .await?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|r| json!({ "emoji": r.emoji, "count": r.n, "mine": r.mine != 0 }))
        .collect();
    Ok(ApiResponse::ok(out))
}

pub async fn parse_id_or_404(raw: &str, what: &str) -> Result<i64, ApiError> {
    parse_id(raw, what)
}
