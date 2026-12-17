use serde::Deserialize;
use serde_json::{json, Value};
use worker::Env;

use crate::access::{
    accessible_projects, project_access_by_id, require_workspace, team_by_id, team_role,
    ProjectAccess,
};
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::util::{
    all, changes, first, insert, parse_id, parse_json, query_i64, require_optional_text,
    require_text, run, ApiResponse,
};
use crate::HttpReq;

fn body_json(req: &HttpReq) -> Result<Value, ApiError> {
    parse_json::<Value>(&req.body)
}

fn text_field(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(|v| v.as_str()).map(String::from)
}

// ---------- Documents ----------

#[derive(Debug, Clone, Deserialize)]
struct DocRow {
    id: i64,
    project_id: Option<i64>,
    team_id: Option<i64>,
    workspace_id: Option<i64>,
    parent_id: Option<i64>,
    title: String,
    icon: Option<String>,
    content: String,
    revision: i64,
    archived_at: Option<String>,
    created_by_user_id: Option<String>,
    updated_by_user_id: Option<String>,
    created_at: String,
    updated_at: String,
}

fn doc_json(r: &DocRow) -> Value {
    json!({
        "id": r.id,
        "projectId": r.project_id,
        "teamId": r.team_id,
        "workspaceId": r.workspace_id,
        "parentId": r.parent_id,
        "title": r.title,
        "icon": r.icon,
        "content": r.content,
        "revision": r.revision,
        "archived": r.archived_at.is_some(),
        "archivedAt": r.archived_at,
        "createdByUserId": r.created_by_user_id,
        "updatedByUserId": r.updated_by_user_id,
        "createdAt": r.created_at,
        "updatedAt": r.updated_at,
    })
}

const DOC_COLS: &str = "id, project_id, team_id, workspace_id, parent_id, title, icon, content, revision, archived_at, created_by_user_id, updated_by_user_id, created_at, updated_at";

async fn load_doc(env: &Env, id: i64) -> Result<Option<DocRow>, ApiError> {
    let sql = format!("SELECT {DOC_COLS} FROM document WHERE id = ?");
    first(env, &sql, &[id.into()]).await
}

enum DocAccess {
    Project(ProjectAccess),
    Team { write: bool },
    Workspace { write: bool },
}

async fn doc_access(env: &Env, user: &AuthUser, doc: &DocRow) -> Result<DocAccess, ApiError> {
    if let Some(project_id) = doc.project_id {
        let access = project_access_by_id(env, user, project_id).await?;
        access.require("documents", "read")?;
        return Ok(DocAccess::Project(access));
    }
    if let Some(team_id) = doc.team_id {
        let team = team_by_id(env, team_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Team"))?;
        let ws_role = crate::access::workspace_role(env, user, team.workspace_id).await?;
        let tm_role = team_role(env, user, team_id).await?;
        if ws_role.is_some() || tm_role.is_some() {
            let write = ws_role.is_some()
                || tm_role.as_deref() == Some("owner")
                || tm_role.as_deref() == Some("manager");
            return Ok(DocAccess::Team { write });
        }
        return Err(ApiError::forbidden(
            "You do not have access to this document",
        ));
    }
    if let Some(workspace_id) = doc.workspace_id {
        let role = require_workspace(env, user, workspace_id).await?;
        return Ok(DocAccess::Workspace {
            write: role == "owner" || role == "admin",
        });
    }
    Err(ApiError::not_found("Document"))
}

fn can_write_doc(access: &DocAccess) -> Result<(), ApiError> {
    match access {
        DocAccess::Project(a) => {
            a.require("documents", "edit")?;
            a.ensure_writable()
        }
        DocAccess::Team { write: true } => Ok(()),
        DocAccess::Workspace { write: true } => Ok(()),
        _ => Err(ApiError::forbidden("Missing permission: documents edit")),
    }
}

async fn require_doc(env: &Env, user: &AuthUser, id: i64) -> Result<(DocRow, DocAccess), ApiError> {
    let doc = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Document"))?;
    let access = doc_access(env, user, &doc).await?;
    Ok((doc, access))
}

pub async fn list_project_documents(
    env: &Env,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("documents", "read")?;
    let docs: Vec<DocRow> = all(
        env,
        &format!("SELECT {DOC_COLS} FROM document WHERE project_id = ? AND archived_at IS NULL ORDER BY updated_at DESC, id DESC"),
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        docs.iter().map(doc_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_project_document(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("documents", "create")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let title = require_text(
        "title",
        &text_field(&body, "title").unwrap_or_else(|| "Untitled".into()),
        1,
        200,
    )?;
    let content = require_optional_text("content", &text_field(&body, "content"), 500_000)?
        .unwrap_or_default();
    let parent_id = body.get("parentId").and_then(|v| v.as_i64());
    let id = insert(
        env,
        "INSERT INTO document (project_id, parent_id, title, icon, content, created_by_user_id, updated_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            parent_id.into(),
            title.clone().into(),
            text_field(&body, "icon").into(),
            content.into(),
            user.id.clone().into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    let doc = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::internal("document missing"))?;
    Ok(ApiResponse::created(doc_json(&doc)))
}

async fn create_scoped_document(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
    project_id: Option<i64>,
    team_id: Option<i64>,
    workspace_id: Option<i64>,
) -> Result<ApiResponse, ApiError> {
    let body = body_json(req)?;
    let title = require_text(
        "title",
        &text_field(&body, "title").unwrap_or_else(|| "Untitled".into()),
        1,
        200,
    )?;
    let content = require_optional_text("content", &text_field(&body, "content"), 500_000)?
        .unwrap_or_default();
    let id = insert(
        env,
        "INSERT INTO document (project_id, team_id, workspace_id, parent_id, title, content, created_by_user_id, updated_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            project_id.into(),
            team_id.into(),
            workspace_id.into(),
            body.get("parentId").and_then(|v| v.as_i64()).into(),
            title.into(),
            content.into(),
            user.id.clone().into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    let doc = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::internal("document missing"))?;
    Ok(ApiResponse::created(doc_json(&doc)))
}

pub async fn list_workspace_documents(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    let query = req
        .query
        .get("query")
        .or_else(|| req.query.get("q"))
        .cloned()
        .unwrap_or_default();
    let like = format!("%{}%", query.trim());
    let docs: Vec<DocRow> = all(
        env,
        &format!("SELECT {DOC_COLS} FROM document WHERE workspace_id = ? AND archived_at IS NULL AND (? = '%%' OR title LIKE ? OR content LIKE ?) ORDER BY updated_at DESC, id DESC"),
        &[workspace_id.into(), like.clone().into(), like.clone().into(), like.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        docs.iter().map(doc_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_workspace_document(
    env: &Env,
    user: &AuthUser,
    workspace_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_workspace(env, user, workspace_id).await?;
    create_scoped_document(env, user, req, None, None, Some(workspace_id)).await
}

pub async fn list_team_documents(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
) -> Result<ApiResponse, ApiError> {
    let team = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let ws_role = crate::access::workspace_role(env, user, team.workspace_id).await?;
    let tm_role = team_role(env, user, team_id).await?;
    if ws_role.is_none() && tm_role.is_none() {
        return Err(ApiError::forbidden("You do not have access to this team"));
    }
    let docs: Vec<DocRow> = all(
        env,
        &format!("SELECT {DOC_COLS} FROM document WHERE team_id = ? AND archived_at IS NULL ORDER BY updated_at DESC, id DESC"),
        &[team_id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        docs.iter().map(doc_json).collect::<Vec<_>>(),
    ))
}

pub async fn create_team_document(
    env: &Env,
    user: &AuthUser,
    team_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let team = team_by_id(env, team_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Team"))?;
    let ws_role = crate::access::workspace_role(env, user, team.workspace_id).await?;
    let tm_role = team_role(env, user, team_id).await?;
    let allowed =
        ws_role.is_some() || matches!(tm_role.as_deref(), Some("owner") | Some("manager"));
    if !allowed {
        return Err(ApiError::forbidden("Missing permission: documents create"));
    }
    create_scoped_document(env, user, req, None, Some(team_id), None).await
}

pub async fn get_document(env: &Env, user: &AuthUser, id: i64) -> Result<ApiResponse, ApiError> {
    let (doc, _) = require_doc(env, user, id).await?;
    Ok(ApiResponse::ok(doc_json(&doc)))
}

pub async fn update_document(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    let body = body_json(req)?;
    let title = match text_field(&body, "title") {
        Some(t) => require_text("title", &t, 1, 200)?,
        None => doc.title.clone(),
    };
    let content = match text_field(&body, "content") {
        Some(c) => require_optional_text("content", &Some(c), 500_000)?.unwrap_or_default(),
        None => doc.content.clone(),
    };
    let icon = match body.get("icon") {
        Some(Value::Null) => None,
        Some(v) => v.as_str().map(String::from),
        None => doc.icon.clone(),
    };
    let parent_id = body
        .get("parentId")
        .and_then(|v| v.as_i64())
        .or(doc.parent_id);
    if content != doc.content || title != doc.title {
        run(
            env,
            "INSERT INTO document_revision (document_id, title, content, author_user_id) VALUES (?, ?, ?, ?)",
            &[id.into(), doc.title.clone().into(), doc.content.clone().into(), user.id.clone().into()],
        )
        .await?;
    }
    let revision = if content != doc.content {
        doc.revision + 1
    } else {
        doc.revision
    };
    run(
        env,
        "UPDATE document SET title = ?, icon = ?, content = ?, parent_id = ?, revision = ?, updated_by_user_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[title.into(), icon.into(), content.into(), parent_id.into(), revision.into(), user.id.clone().into(), id.into()],
    )
    .await?;
    let updated = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Document"))?;
    Ok(ApiResponse::ok(doc_json(&updated)))
}

pub async fn delete_document(env: &Env, user: &AuthUser, id: i64) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    match &access {
        DocAccess::Project(a) => {
            a.require("documents", "delete")?;
            a.ensure_writable()?;
        }
        DocAccess::Team { write: true } | DocAccess::Workspace { write: true } => {}
        _ => return Err(ApiError::forbidden("Missing permission: documents delete")),
    }
    if let Some(pid) = doc.project_id {
        if let DocAccess::Project(a) = &access {
            if !a.is_owner && doc.created_by_user_id.as_deref() != Some(user.id.as_str()) {
                return Err(ApiError::forbidden(
                    "Only the creator or a project owner can delete this document",
                ));
            }
        }
        let _ = pid;
    }
    run(env, "DELETE FROM document WHERE id = ?", &[id.into()]).await?;
    Ok(ApiResponse::no_content())
}

pub async fn archive_document(
    env: &Env,
    user: &AuthUser,
    id: i64,
    archive: bool,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    if archive {
        run(
            env,
            "UPDATE document SET archived_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
            &[id.into()],
        )
        .await?;
    } else {
        run(
            env,
            "UPDATE document SET archived_at = NULL WHERE id = ?",
            &[id.into()],
        )
        .await?;
    }
    let doc = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Document"))?;
    Ok(ApiResponse::ok(doc_json(&doc)))
}

pub async fn duplicate_document(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    let new_id = insert(
        env,
        "INSERT INTO document (project_id, team_id, workspace_id, parent_id, title, icon, content, created_by_user_id, updated_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            doc.project_id.into(),
            doc.team_id.into(),
            doc.workspace_id.into(),
            doc.parent_id.into(),
            format!("{} (copy)", doc.title).into(),
            doc.icon.into(),
            doc.content.into(),
            user.id.clone().into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    let copy = load_doc(env, new_id)
        .await?
        .ok_or_else(|| ApiError::internal("document missing"))?;
    Ok(ApiResponse::created(doc_json(&copy)))
}

pub async fn list_document_revisions(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        title: String,
        author_user_id: Option<String>,
        created_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, title, author_user_id, created_at FROM document_revision WHERE document_id = ? ORDER BY id DESC",
        &[id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(rows.into_iter().map(|r| json!({
        "id": r.id, "title": r.title, "authorUserId": r.author_user_id, "createdAt": r.created_at
    })).collect::<Vec<_>>()))
}

pub async fn get_document_revision(
    env: &Env,
    user: &AuthUser,
    id: i64,
    revision_id: i64,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        title: String,
        content: String,
        author_user_id: Option<String>,
        created_at: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT id, title, content, author_user_id, created_at FROM document_revision WHERE id = ? AND document_id = ?",
        &[revision_id.into(), id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Document revision"))?;
    Ok(ApiResponse::ok(json!({
        "id": row.id, "documentId": id, "title": row.title, "content": row.content,
        "authorUserId": row.author_user_id, "createdAt": row.created_at
    })))
}

pub async fn restore_document_revision(
    env: &Env,
    user: &AuthUser,
    id: i64,
    revision_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    #[derive(Deserialize)]
    struct Row {
        title: String,
        content: String,
    }
    let row: Option<Row> = first(
        env,
        "SELECT title, content FROM document_revision WHERE id = ? AND document_id = ?",
        &[revision_id.into(), id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Document revision"))?;
    run(
        env,
        "INSERT INTO document_revision (document_id, title, content, author_user_id) VALUES (?, ?, ?, ?)",
        &[id.into(), doc.title.clone().into(), doc.content.clone().into(), user.id.clone().into()],
    )
    .await?;
    run(
        env,
        "UPDATE document SET title = ?, content = ?, revision = revision + 1, updated_by_user_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[row.title.into(), row.content.into(), user.id.clone().into(), id.into()],
    )
    .await?;
    let doc = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Document"))?;
    Ok(ApiResponse::ok(doc_json(&doc)))
}

pub async fn list_document_comments(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        author_user_id: Option<String>,
        body: String,
        resolved: i64,
        created_at: String,
        updated_at: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, author_user_id, body, resolved, created_at, updated_at FROM document_comment WHERE document_id = ? ORDER BY id",
        &[id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(rows.into_iter().map(|r| json!({
        "id": r.id, "documentId": id, "authorUserId": r.author_user_id, "body": r.body,
        "resolved": r.resolved != 0, "createdAt": r.created_at, "updatedAt": r.updated_at
    })).collect::<Vec<_>>()))
}

pub async fn create_document_comment(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    let body = body_json(req)?;
    let text = require_text(
        "body",
        &text_field(&body, "body").unwrap_or_default(),
        1,
        10_000,
    )?;
    let cid = insert(
        env,
        "INSERT INTO document_comment (document_id, author_user_id, body) VALUES (?, ?, ?)",
        &[id.into(), user.id.clone().into(), text.clone().into()],
    )
    .await?;
    Ok(ApiResponse::created(
        json!({ "id": cid, "documentId": id, "body": text }),
    ))
}

pub async fn update_document_comment(
    env: &Env,
    user: &AuthUser,
    doc_id: i64,
    comment_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = require_doc(env, user, doc_id).await?;
    can_write_doc(&access)?;
    let body = body_json(req)?;
    if let Some(text) = text_field(&body, "body") {
        let text = require_text("body", &text, 1, 10_000)?;
        run(env, "UPDATE document_comment SET body = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ? AND document_id = ?", &[text.into(), comment_id.into(), doc_id.into()]).await?;
    }
    if let Some(resolved) = body.get("resolved").and_then(|v| v.as_bool()) {
        run(
            env,
            "UPDATE document_comment SET resolved = ? WHERE id = ? AND document_id = ?",
            &[resolved.into(), comment_id.into(), doc_id.into()],
        )
        .await?;
    }
    Ok(ApiResponse::ok(
        json!({ "id": comment_id, "documentId": doc_id }),
    ))
}

pub async fn delete_document_comment(
    env: &Env,
    user: &AuthUser,
    doc_id: i64,
    comment_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = require_doc(env, user, doc_id).await?;
    can_write_doc(&access)?;
    run(
        env,
        "DELETE FROM document_comment WHERE id = ? AND document_id = ?",
        &[comment_id.into(), doc_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn list_document_issues(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        project_key: String,
        sequence_number: i64,
        title: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT i.id, p.key AS project_key, i.sequence_number, i.title FROM document_issue di JOIN issue i ON i.id = di.issue_id JOIN project p ON p.id = i.project_id WHERE di.document_id = ? ORDER BY i.id",
        &[id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(rows.into_iter().map(|r| json!({
        "id": r.id, "identifier": format!("{}-{}", r.project_key, r.sequence_number), "title": r.title
    })).collect::<Vec<_>>()))
}

pub async fn add_document_issue(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    let body = body_json(req)?;
    let issue_id = body
        .get("issueId")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| ApiError::bad_request("\"issueId\" is required"))?;
    run(
        env,
        "INSERT OR IGNORE INTO document_issue (document_id, issue_id) VALUES (?, ?)",
        &[id.into(), issue_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn remove_document_issue(
    env: &Env,
    user: &AuthUser,
    id: i64,
    issue_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    run(
        env,
        "DELETE FROM document_issue WHERE document_id = ? AND issue_id = ?",
        &[id.into(), issue_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn list_document_initiatives(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        title: String,
        status: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT i.id, i.title, i.status FROM document_initiative di JOIN initiative i ON i.id = di.initiative_id WHERE di.document_id = ? ORDER BY i.id",
        &[id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|r| json!({ "id": r.id, "title": r.title, "status": r.status }))
            .collect::<Vec<_>>(),
    ))
}

pub async fn add_document_initiative(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    let body = body_json(req)?;
    let initiative_id = body
        .get("initiativeId")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| ApiError::bad_request("\"initiativeId\" is required"))?;
    run(
        env,
        "INSERT OR IGNORE INTO document_initiative (document_id, initiative_id) VALUES (?, ?)",
        &[id.into(), initiative_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn remove_document_initiative(
    env: &Env,
    user: &AuthUser,
    id: i64,
    initiative_id: i64,
) -> Result<ApiResponse, ApiError> {
    let (_, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    run(
        env,
        "DELETE FROM document_initiative WHERE document_id = ? AND initiative_id = ?",
        &[id.into(), initiative_id.into()],
    )
    .await?;
    Ok(ApiResponse::no_content())
}

pub async fn export_document(env: &Env, user: &AuthUser, id: i64) -> Result<ApiResponse, ApiError> {
    let (doc, _) = require_doc(env, user, id).await?;
    let body = json!({
        "title": doc.title,
        "content": doc.content,
        "markdown": format!("# {}\n\n{}", doc.title, doc.content),
        "revision": doc.revision,
    });
    Ok(ApiResponse::ok(body))
}

pub async fn mention_candidates(
    env: &Env,
    user: &AuthUser,
    req: &HttpReq,
    project_key: &str,
) -> Result<ApiResponse, ApiError> {
    let access = crate::access::resolve_project_key(env, user, project_key).await?;
    access.require("work_items", "read")?;
    let q = req
        .query
        .get("q")
        .cloned()
        .unwrap_or_default()
        .to_lowercase();
    let members: Vec<crate::handlers::UserLookupRow> = all(
        env,
        "SELECT u.id, u.name, u.email, u.username, u.image FROM project_member pm JOIN \"user\" u ON u.id = pm.user_id WHERE pm.project_id = ? ORDER BY u.name",
        &[access.project.id.into()],
    )
    .await?;
    let out: Vec<Value> = members
        .into_iter()
        .filter(|m| {
            q.is_empty()
                || m.name.to_lowercase().contains(&q)
                || m.email.to_lowercase().contains(&q)
                || m.username
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&q)
        })
        .map(|m| json!({ "id": m.id, "name": m.name, "username": m.username, "image": m.image }))
        .collect();
    Ok(ApiResponse::ok(out))
}

// ---------- Note boards ----------

#[derive(Debug, Deserialize)]
struct NoteBoardRow {
    id: i64,
    project_id: i64,
    title: String,
    description: String,
    notes: String,
    created_by_user_id: Option<String>,
    updated_by_user_id: Option<String>,
    created_at: String,
    updated_at: String,
}

fn note_board_json(r: &NoteBoardRow) -> Value {
    let notes: Value = serde_json::from_str(&r.notes).unwrap_or_else(|_| json!([]));
    json!({
        "id": r.id,
        "projectId": r.project_id,
        "title": r.title,
        "description": r.description,
        "notes": notes,
        "createdByUserId": r.created_by_user_id,
        "updatedByUserId": r.updated_by_user_id,
        "createdAt": r.created_at,
        "updatedAt": r.updated_at,
    })
}

const NOTE_BOARD_COLS: &str = "id, project_id, title, description, notes, created_by_user_id, updated_by_user_id, created_at, updated_at";

pub async fn list_note_boards(env: &Env, access: &ProjectAccess) -> Result<ApiResponse, ApiError> {
    access.require("note_boards", "read")?;
    let rows: Vec<NoteBoardRow> = all(
        env,
        &format!("SELECT {NOTE_BOARD_COLS} FROM note_board WHERE project_id = ? ORDER BY updated_at DESC, id DESC"),
        &[access.project.id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(note_board_json).collect::<Vec<_>>(),
    ))
}

pub async fn list_all_note_boards(env: &Env, user: &AuthUser) -> Result<ApiResponse, ApiError> {
    let projects = accessible_projects(env, user).await?;
    let mut out = Vec::new();
    for p in projects {
        if !p.allows("note_boards", "read") {
            continue;
        }
        let rows: Vec<NoteBoardRow> = all(
            env,
            &format!("SELECT {NOTE_BOARD_COLS} FROM note_board WHERE project_id = ? ORDER BY updated_at DESC, id DESC"),
            &[p.project.id.into()],
        )
        .await?;
        for r in rows {
            let mut v = note_board_json(&r);
            v["projectKey"] = json!(p.path_key());
            out.push(v);
        }
    }
    Ok(ApiResponse::ok(out))
}

pub async fn get_note_board(
    env: &Env,
    access: &ProjectAccess,
    board_id: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("note_boards", "read")?;
    let row: Option<NoteBoardRow> = first(
        env,
        &format!("SELECT {NOTE_BOARD_COLS} FROM note_board WHERE id = ? AND project_id = ?"),
        &[board_id.into(), access.project.id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Note board"))?;
    Ok(ApiResponse::ok(note_board_json(&row)))
}

pub async fn create_note_board(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("note_boards", "create")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let title = require_text(
        "title",
        &text_field(&body, "title").unwrap_or_else(|| "Untitled board".into()),
        1,
        200,
    )?;
    let description =
        require_optional_text("description", &text_field(&body, "description"), 4000)?
            .unwrap_or_default();
    let notes = body.get("notes").cloned().unwrap_or(json!([])).to_string();
    let id = insert(
        env,
        "INSERT INTO note_board (project_id, title, description, notes, created_by_user_id, updated_by_user_id) VALUES (?, ?, ?, ?, ?, ?)",
        &[access.project.id.into(), title.into(), description.into(), notes.into(), user.id.clone().into(), user.id.clone().into()],
    )
    .await?;
    let row: NoteBoardRow = first(
        env,
        &format!("SELECT {NOTE_BOARD_COLS} FROM note_board WHERE id = ?"),
        &[id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("note board missing"))?;
    Ok(ApiResponse::created(note_board_json(&row)))
}

pub async fn update_note_board(
    env: &Env,
    user: &AuthUser,
    access: &ProjectAccess,
    board_id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    access.require("note_boards", "edit")?;
    access.ensure_writable()?;
    let body = body_json(req)?;
    let row: Option<NoteBoardRow> = first(
        env,
        &format!("SELECT {NOTE_BOARD_COLS} FROM note_board WHERE id = ? AND project_id = ?"),
        &[board_id.into(), access.project.id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Note board"))?;
    let title = match text_field(&body, "title") {
        Some(t) => require_text("title", &t, 1, 200)?,
        None => row.title,
    };
    let description = match text_field(&body, "description") {
        Some(d) => require_optional_text("description", &Some(d), 4000)?.unwrap_or_default(),
        None => row.description,
    };
    let notes = match body.get("notes") {
        Some(n) => n.to_string(),
        None => row.notes,
    };
    run(
        env,
        "UPDATE note_board SET title = ?, description = ?, notes = ?, updated_by_user_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[title.into(), description.into(), notes.into(), user.id.clone().into(), board_id.into()],
    )
    .await?;
    let row: NoteBoardRow = first(
        env,
        &format!("SELECT {NOTE_BOARD_COLS} FROM note_board WHERE id = ?"),
        &[board_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::not_found("Note board"))?;
    Ok(ApiResponse::ok(note_board_json(&row)))
}

pub async fn delete_note_board(
    env: &Env,
    access: &ProjectAccess,
    board_id: i64,
) -> Result<ApiResponse, ApiError> {
    access.require("note_boards", "delete")?;
    access.ensure_writable()?;
    let result = run(
        env,
        "DELETE FROM note_board WHERE id = ? AND project_id = ?",
        &[board_id.into(), access.project.id.into()],
    )
    .await?;
    if changes(&result) == 0 {
        return Err(ApiError::not_found("Note board"));
    }
    Ok(ApiResponse::no_content())
}

pub fn parse_doc_id(raw: &str) -> Result<i64, ApiError> {
    parse_id(raw, "document")
}

pub fn unused_query_i64(req: &HttpReq) -> Result<Option<i64>, ApiError> {
    query_i64(req, "projectId")
}
