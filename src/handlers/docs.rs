use serde::Deserialize;
use serde_json::{json, Value};
use worker::wasm_bindgen::JsValue;
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

use crate::access::{
    accessible_projects, project_access_by_id, require_workspace, team_by_id, team_role,
    ProjectAccess,
};
use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::util::{
    all, bucket, changes, first, insert, new_token, parse_id, parse_json, query_i64,
    require_optional_text, require_text, run, ApiResponse,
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
    is_private: i64,
    owner_user_id: Option<String>,
    is_locked: i64,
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
        "isPrivate": r.is_private != 0,
        "ownerUserId": r.owner_user_id,
        "isLocked": r.is_locked != 0,
        "visibility": if r.is_private != 0 { "private" } else { "public" },
        "createdByUserId": r.created_by_user_id,
        "updatedByUserId": r.updated_by_user_id,
        "createdAt": r.created_at,
        "updatedAt": r.updated_at,
    })
}

const DOC_COLS: &str = "id, project_id, team_id, workspace_id, parent_id, title, icon, content, revision, archived_at, is_private, owner_user_id, is_locked, created_by_user_id, updated_by_user_id, created_at, updated_at";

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
    if doc.is_private != 0 && user.role != "god" {
        let is_owner = doc.owner_user_id.as_deref() == Some(user.id.as_str())
            || doc.created_by_user_id.as_deref() == Some(user.id.as_str());
        if !is_owner {
            #[derive(Deserialize)]
            struct MemberRow {
                user_id: String,
            }
            let member: Option<MemberRow> = first(
                env,
                "SELECT user_id FROM document_member WHERE document_id = ? AND user_id = ?",
                &[doc.id.into(), user.id.clone().into()],
            )
            .await?;
            if member.is_none() {
                return Err(ApiError::not_found("Document"));
            }
        }
    }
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
    user: &AuthUser,
    access: &ProjectAccess,
) -> Result<ApiResponse, ApiError> {
    access.require("documents", "read")?;
    let docs: Vec<DocRow> = all(
        env,
        &format!("SELECT {DOC_COLS} FROM document WHERE project_id = ? AND archived_at IS NULL AND (is_private = 0 OR owner_user_id = ? OR created_by_user_id = ? OR ? = 'god' OR EXISTS (SELECT 1 FROM document_member dm WHERE dm.document_id = document.id AND dm.user_id = ?)) ORDER BY updated_at DESC, id DESC"),
        &[
            access.project.id.into(),
            user.id.clone().into(),
            user.id.clone().into(),
            user.role.clone().into(),
            user.id.clone().into(),
        ],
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
        "INSERT INTO document (project_id, parent_id, title, icon, content, owner_user_id, created_by_user_id, updated_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            access.project.id.into(),
            parent_id.into(),
            title.clone().into(),
            text_field(&body, "icon").into(),
            content.into(),
            user.id.clone().into(),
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
        "INSERT INTO document (project_id, team_id, workspace_id, parent_id, title, content, owner_user_id, created_by_user_id, updated_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            project_id.into(),
            team_id.into(),
            workspace_id.into(),
            body.get("parentId").and_then(|v| v.as_i64()).into(),
            title.into(),
            content.into(),
            user.id.clone().into(),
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
        &format!("SELECT {DOC_COLS} FROM document WHERE workspace_id = ? AND archived_at IS NULL AND (is_private = 0 OR owner_user_id = ? OR created_by_user_id = ? OR ? = 'god' OR EXISTS (SELECT 1 FROM document_member dm WHERE dm.document_id = document.id AND dm.user_id = ?)) AND (? = '%%' OR title LIKE ? OR content LIKE ?) ORDER BY updated_at DESC, id DESC"),
        &[
            workspace_id.into(),
            user.id.clone().into(),
            user.id.clone().into(),
            user.role.clone().into(),
            user.id.clone().into(),
            like.clone().into(),
            like.clone().into(),
            like.into(),
        ],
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
        &format!("SELECT {DOC_COLS} FROM document WHERE team_id = ? AND archived_at IS NULL AND (is_private = 0 OR owner_user_id = ? OR created_by_user_id = ? OR ? = 'god' OR EXISTS (SELECT 1 FROM document_member dm WHERE dm.document_id = document.id AND dm.user_id = ?)) ORDER BY updated_at DESC, id DESC"),
        &[
            team_id.into(),
            user.id.clone().into(),
            user.id.clone().into(),
            user.role.clone().into(),
            user.id.clone().into(),
        ],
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
    let mut value = doc_json(&doc);
    value["memberIds"] = json!(doc_member_ids(env, id).await?);
    Ok(ApiResponse::ok(value))
}

pub async fn update_document(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    if doc.is_locked != 0 {
        return Err(ApiError::conflict("This document is locked"));
    }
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
    let changed = content != doc.content || title != doc.title;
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
    if changed {
        run(
            env,
            "DELETE FROM document_collab WHERE document_id = ?",
            &[id.into()],
        )
        .await?;
        run(
            env,
            "DELETE FROM document_step WHERE document_id = ?",
            &[id.into()],
        )
        .await?;
    }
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
        "INSERT INTO document (project_id, team_id, workspace_id, parent_id, title, icon, content, owner_user_id, created_by_user_id, updated_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
    if doc.is_locked != 0 {
        return Err(ApiError::conflict("This document is locked"));
    }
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

fn can_manage_doc(doc: &DocRow, user: &AuthUser, access: &DocAccess) -> bool {
    if user.role == "god" {
        return true;
    }
    if doc.owner_user_id.as_deref() == Some(user.id.as_str())
        || doc.created_by_user_id.as_deref() == Some(user.id.as_str())
    {
        return true;
    }
    match access {
        DocAccess::Project(a) => a.is_owner,
        DocAccess::Team { write: true } | DocAccess::Workspace { write: true } => true,
        _ => false,
    }
}

async fn can_share_doc_with(env: &Env, doc: &DocRow, user_id: &str) -> bool {
    #[derive(Deserialize)]
    struct IdRow {
        id: String,
    }
    let exists: Option<IdRow> = match first(
        env,
        "SELECT id FROM \"user\" WHERE id = ?",
        &[user_id.into()],
    )
    .await
    {
        Ok(v) => v,
        Err(_) => return false,
    };
    if exists.is_none() {
        return false;
    }
    if let Some(pid) = doc.project_id {
        let row: Result<Option<IdRow>, _> = first(
            env,
            "SELECT user_id AS id FROM project_member WHERE project_id = ? AND user_id = ?",
            &[pid.into(), user_id.into()],
        )
        .await;
        return matches!(row, Ok(Some(_)));
    }
    if let Some(tid) = doc.team_id {
        let row: Result<Option<IdRow>, _> = first(
            env,
            "SELECT user_id AS id FROM team_member WHERE team_id = ? AND user_id = ? UNION SELECT user_id AS id FROM workspace_manager WHERE workspace_id = (SELECT workspace_id FROM team WHERE id = ?) AND user_id = ? LIMIT 1",
            &[tid.into(), user_id.into(), tid.into(), user_id.into()],
        )
        .await;
        return matches!(row, Ok(Some(_)));
    }
    if let Some(wid) = doc.workspace_id {
        let row: Result<Option<IdRow>, _> = first(
            env,
            "SELECT user_id AS id FROM workspace_manager WHERE workspace_id = ? AND user_id = ? UNION SELECT tm.user_id AS id FROM team_member tm JOIN team t ON t.id = tm.team_id WHERE t.workspace_id = ? AND tm.user_id = ? LIMIT 1",
            &[wid.into(), user_id.into(), wid.into(), user_id.into()],
        )
        .await;
        return matches!(row, Ok(Some(_)));
    }
    false
}

async fn doc_member_ids(env: &Env, doc_id: i64) -> Result<Vec<String>, ApiError> {
    #[derive(Deserialize)]
    struct Row {
        user_id: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT user_id FROM document_member WHERE document_id = ? ORDER BY user_id",
        &[doc_id.into()],
    )
    .await?;
    Ok(rows.into_iter().map(|r| r.user_id).collect())
}

pub async fn set_document_access(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    if !can_manage_doc(&doc, user, &access) {
        return Err(ApiError::forbidden(
            "Only the document owner or a space owner can change access",
        ));
    }
    let body = body_json(req)?;
    let is_private = body
        .get("isPrivate")
        .and_then(|v| v.as_bool())
        .unwrap_or(doc.is_private != 0);
    let requested: Option<Vec<String>> = body.get("memberIds").and_then(|v| {
        v.as_array().map(|items| {
            items
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
    });
    let current = doc_member_ids(env, id).await?;
    let requested = requested.unwrap_or(current);
    if !is_private && !requested.is_empty() {
        return Err(ApiError::bad_request(
            "Only a private document can be shared with chosen members",
        ));
    }
    let owner_id = doc
        .owner_user_id
        .clone()
        .or_else(|| doc.created_by_user_id.clone())
        .unwrap_or_else(|| user.id.clone());
    let mut member_ids: Vec<String> = Vec::new();
    for member_id in requested {
        if member_id == owner_id || member_ids.contains(&member_id) {
            continue;
        }
        if can_share_doc_with(env, &doc, &member_id).await {
            member_ids.push(member_id);
        }
    }
    run(
        env,
        "DELETE FROM document_member WHERE document_id = ?",
        &[id.into()],
    )
    .await?;
    for member_id in &member_ids {
        run(
            env,
            "INSERT OR IGNORE INTO document_member (document_id, user_id) VALUES (?, ?)",
            &[id.into(), member_id.clone().into()],
        )
        .await?;
    }
    let changed = (doc.is_private != 0) != is_private;
    run(
        env,
        "UPDATE document SET is_private = ?, owner_user_id = ?, revision = revision + ?, updated_by_user_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[
            (if is_private { 1 } else { 0 }).into(),
            owner_id.into(),
            (if changed { 1 } else { 0 }).into(),
            user.id.clone().into(),
            id.into(),
        ],
    )
    .await?;
    let updated = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Document"))?;
    let mut value = doc_json(&updated);
    value["memberIds"] = json!(member_ids);
    Ok(ApiResponse::ok(value))
}

pub async fn document_access_candidates(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    let (doc, _) = require_doc(env, user, id).await?;
    #[derive(Deserialize)]
    struct Row {
        id: String,
        name: String,
        email: String,
        image: Option<String>,
    }
    let rows: Vec<Row> = if let Some(pid) = doc.project_id {
        all(
            env,
            "SELECT u.id, u.name, u.email, u.image FROM project_member pm JOIN \"user\" u ON u.id = pm.user_id WHERE pm.project_id = ? ORDER BY u.name",
            &[pid.into()],
        )
        .await?
    } else if let Some(tid) = doc.team_id {
        all(
            env,
            "SELECT DISTINCT u.id, u.name, u.email, u.image FROM \"user\" u WHERE u.id IN (SELECT user_id FROM team_member WHERE team_id = ?) OR u.id IN (SELECT user_id FROM workspace_manager WHERE workspace_id = (SELECT workspace_id FROM team WHERE id = ?)) ORDER BY u.name",
            &[tid.into(), tid.into()],
        )
        .await?
    } else if let Some(wid) = doc.workspace_id {
        all(
            env,
            "SELECT DISTINCT u.id, u.name, u.email, u.image FROM \"user\" u WHERE u.id IN (SELECT user_id FROM workspace_manager WHERE workspace_id = ?) OR u.id IN (SELECT tm.user_id FROM team_member tm JOIN team t ON t.id = tm.team_id WHERE t.workspace_id = ?) ORDER BY u.name",
            &[wid.into(), wid.into()],
        )
        .await?
    } else {
        Vec::new()
    };
    let owner = doc
        .owner_user_id
        .clone()
        .or_else(|| doc.created_by_user_id.clone());
    Ok(ApiResponse::ok(
        rows.into_iter()
            .filter(|r| Some(&r.id) != owner.as_ref())
            .map(|r| json!({ "userId": r.id, "name": r.name, "email": r.email, "image": r.image }))
            .collect::<Vec<_>>(),
    ))
}

pub async fn set_document_locked(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
    locked: bool,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    if !can_manage_doc(&doc, user, &access) {
        can_write_doc(&access)?;
    }
    let body = if req.body.is_empty() {
        json!({})
    } else {
        body_json(req)?
    };
    if let Some(version) = body.get("version").and_then(|v| v.as_i64()) {
        if version != doc.revision {
            return Err(ApiError::conflict(
                "The document was changed by someone else",
            ));
        }
    }
    run(
        env,
        "UPDATE document SET is_locked = ?, revision = revision + 1, updated_by_user_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[(if locked { 1 } else { 0 }).into(), user.id.clone().into(), id.into()],
    )
    .await?;
    let updated = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Document"))?;
    Ok(ApiResponse::ok(doc_json(&updated)))
}

// ---------- Realtime collaboration ----------

#[derive(Deserialize)]
struct CollabRow {
    epoch: String,
    version: i64,
}

pub async fn open_document_session(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    if doc.is_locked != 0 {
        return Err(ApiError::conflict("This document is locked"));
    }
    let existing: Option<CollabRow> = first(
        env,
        "SELECT epoch, version FROM document_collab WHERE document_id = ?",
        &[id.into()],
    )
    .await?;
    let collab = match existing {
        Some(row) => row,
        None => {
            let epoch = new_token(16)?;
            run(
                env,
                "INSERT INTO document_collab (document_id, epoch, version) VALUES (?, ?, 0)",
                &[id.into(), epoch.clone().into()],
            )
            .await?;
            CollabRow { epoch, version: 0 }
        }
    };
    Ok(ApiResponse::ok(json!({
        "documentId": id,
        "epoch": collab.epoch,
        "version": collab.version,
        "content": doc.content,
        "title": doc.title,
        "documentVersion": doc.revision,
    })))
}

pub async fn get_document_steps(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (doc, _) = require_doc(env, user, id).await?;
    let epoch = req
        .query
        .get("epoch")
        .cloned()
        .ok_or_else(|| ApiError::bad_request("epoch is required"))?;
    let version = req
        .query
        .get("version")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let collab: Option<CollabRow> = first(
        env,
        "SELECT epoch, version FROM document_collab WHERE document_id = ?",
        &[id.into()],
    )
    .await?;
    let collab = collab.ok_or_else(|| {
        ApiError::conflict("The document was restored or replaced. Rejoin to continue.")
    })?;
    if collab.epoch != epoch {
        return Err(ApiError::conflict(
            "The document was restored or replaced. Rejoin to continue.",
        ));
    }
    if version > collab.version {
        return Err(ApiError::conflict("Invalid collaboration version"));
    }
    #[derive(Deserialize)]
    struct StepRow {
        version: i64,
        step: String,
        client_id: String,
    }
    let rows: Vec<StepRow> = all(
        env,
        "SELECT version, step, client_id FROM document_step WHERE document_id = ? AND version > ? ORDER BY version LIMIT 1000",
        &[id.into(), version.into()],
    )
    .await?;
    let next_version = version + rows.len() as i64;
    let has_more = next_version < collab.version;
    let steps: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "version": r.version,
                "step": serde_json::from_str::<Value>(&r.step).unwrap_or(Value::Null),
                "clientId": r.client_id,
            })
        })
        .collect();
    Ok(ApiResponse::ok(json!({
        "epoch": epoch,
        "version": next_version,
        "steps": steps,
        "hasMore": has_more,
        "documentVersion": doc.revision,
    })))
}

pub async fn save_document_steps(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    if doc.is_locked != 0 {
        return Err(ApiError::conflict("This document is locked"));
    }
    let body = body_json(req)?;
    let epoch =
        text_field(&body, "epoch").ok_or_else(|| ApiError::bad_request("epoch is required"))?;
    let version = body
        .get("version")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| ApiError::bad_request("version is required"))?;
    let client_id = text_field(&body, "clientId").unwrap_or_else(|| "client".into());
    let steps = body
        .get("steps")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if steps.len() > 1000 {
        return Err(ApiError::bad_request("Too many steps in one save"));
    }
    let content = match text_field(&body, "content") {
        Some(c) => require_optional_text("content", &Some(c), 500_000)?.unwrap_or_default(),
        None => doc.content.clone(),
    };
    let title = match text_field(&body, "title") {
        Some(t) => require_text("title", &t, 1, 200)?,
        None => doc.title.clone(),
    };
    let collab: Option<CollabRow> = first(
        env,
        "SELECT epoch, version FROM document_collab WHERE document_id = ?",
        &[id.into()],
    )
    .await?;
    let collab = collab.ok_or_else(|| {
        ApiError::conflict("The document was restored or replaced. Rejoin to continue.")
    })?;
    if collab.epoch != epoch || collab.version != version {
        return Err(ApiError::conflict(
            "The document changed since the last version. Rejoin to continue.",
        ));
    }
    let mut next_version = collab.version;
    for step in &steps {
        next_version += 1;
        run(
            env,
            "INSERT INTO document_step (document_id, version, client_id, step) VALUES (?, ?, ?, ?)",
            &[
                id.into(),
                next_version.into(),
                client_id.clone().into(),
                step.to_string().into(),
            ],
        )
        .await?;
    }
    run(
        env,
        "UPDATE document_collab SET version = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE document_id = ?",
        &[next_version.into(), id.into()],
    )
    .await?;
    let content_changed = content != doc.content || title != doc.title;
    if content_changed {
        run(
            env,
            "INSERT INTO document_revision (document_id, title, content, author_user_id) VALUES (?, ?, ?, ?)",
            &[
                id.into(),
                doc.title.clone().into(),
                doc.content.clone().into(),
                user.id.clone().into(),
            ],
        )
        .await?;
    }
    run(
        env,
        "UPDATE document SET title = ?, content = ?, revision = revision + ?, updated_by_user_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
        &[
            title.into(),
            content.into(),
            (if content_changed { 1 } else { 0 }).into(),
            user.id.clone().into(),
            id.into(),
        ],
    )
    .await?;
    let updated = load_doc(env, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Document"))?;
    Ok(ApiResponse::ok(json!({
        "documentId": id,
        "epoch": epoch,
        "version": next_version,
        "documentVersion": updated.revision,
        "updatedAt": updated.updated_at,
    })))
}

// ---------- Document assets ----------

#[derive(Deserialize)]
struct AssetRow {
    public_id: String,
    name: String,
    content_type: String,
    size: i64,
    r2_key: String,
    uploaded_by_user_id: Option<String>,
    created_at: String,
}

fn asset_json(document_id: i64, r: &AssetRow) -> Value {
    json!({
        "id": r.public_id,
        "publicId": r.public_id,
        "documentId": document_id,
        "name": r.name,
        "contentType": r.content_type,
        "size": r.size,
        "url": format!("/documents/{document_id}/assets/{}/raw", r.public_id),
        "uploadedByUserId": r.uploaded_by_user_id,
        "createdAt": r.created_at,
    })
}

pub async fn list_document_assets(
    env: &Env,
    user: &AuthUser,
    id: i64,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    let rows: Vec<AssetRow> = all(
        env,
        "SELECT public_id, name, content_type, size, r2_key, uploaded_by_user_id, created_at FROM document_asset WHERE document_id = ? ORDER BY id",
        &[id.into()],
    )
    .await?;
    Ok(ApiResponse::ok(
        rows.iter().map(|r| asset_json(id, r)).collect::<Vec<_>>(),
    ))
}

async fn store_document_asset(
    env: &Env,
    user: &AuthUser,
    doc_id: i64,
    name: &str,
    content_type: &str,
    bytes: Vec<u8>,
) -> Result<Value, ApiError> {
    const MAX_BYTES: usize = 10 * 1024 * 1024;
    if bytes.is_empty() {
        return Err(ApiError::bad_request("File is empty"));
    }
    if bytes.len() > MAX_BYTES {
        return Err(ApiError::bad_request("Assets are limited to 10 MB"));
    }
    let name = name.trim();
    let name = if name.is_empty() { "file" } else { name };
    if name.chars().count() > 200 {
        return Err(ApiError::bad_request("\"name\" is too long"));
    }
    let public_id = new_token(16)?;
    let r2_key = format!("documents/{doc_id}/{public_id}");
    let bucket = bucket(env)?;
    bucket
        .put(r2_key.clone(), bytes.clone())
        .execute()
        .await
        .map_err(|e| ApiError::internal(format!("R2 put: {e}")))?;
    let content_type = if content_type.trim().is_empty() {
        "application/octet-stream"
    } else {
        content_type.trim()
    };
    run(
        env,
        "INSERT INTO document_asset (public_id, document_id, name, content_type, size, r2_key, uploaded_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
        &[
            public_id.clone().into(),
            doc_id.into(),
            name.into(),
            content_type.into(),
            (bytes.len() as i64).into(),
            r2_key.into(),
            user.id.clone().into(),
        ],
    )
    .await?;
    let row: AssetRow = first(
        env,
        "SELECT public_id, name, content_type, size, r2_key, uploaded_by_user_id, created_at FROM document_asset WHERE public_id = ?",
        &[public_id.into()],
    )
    .await?
    .ok_or_else(|| ApiError::internal("document asset missing"))?;
    Ok(asset_json(doc_id, &row))
}

pub async fn upload_document_asset(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    if doc.is_locked != 0 {
        return Err(ApiError::conflict("This document is locked"));
    }
    let name = req
        .query
        .get("name")
        .cloned()
        .unwrap_or_else(|| "file".into());
    let content_type = req
        .query
        .get("contentType")
        .cloned()
        .unwrap_or_else(|| "application/octet-stream".into());
    let value = store_document_asset(env, user, id, &name, &content_type, req.body.clone()).await?;
    Ok(ApiResponse::created(value))
}

fn b64_decode(raw: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in raw.bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= if bits == 0 { 0 } else { (1 << bits) - 1 };
        }
    }
    Some(out)
}

pub async fn import_document_asset(
    env: &Env,
    user: &AuthUser,
    id: i64,
    req: &HttpReq,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    if doc.is_locked != 0 {
        return Err(ApiError::conflict("This document is locked"));
    }
    let body = body_json(req)?;
    let filename = text_field(&body, "filename")
        .or_else(|| text_field(&body, "name"))
        .ok_or_else(|| ApiError::bad_request("filename is required"))?;
    let mut content_type = text_field(&body, "contentType").unwrap_or_default();
    let bytes = if let Some(b64) = text_field(&body, "contentBase64") {
        if b64.trim().is_empty() {
            return Err(ApiError::bad_request("contentBase64 is empty"));
        }
        b64_decode(b64.trim()).ok_or_else(|| ApiError::bad_request("Invalid contentBase64"))?
    } else if let Some(url) = text_field(&body, "url") {
        let parsed = worker::Url::parse(&url).map_err(|_| ApiError::bad_request("Invalid URL"))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(ApiError::bad_request("Invalid URL scheme"));
        }
        let host = parsed.host_str().unwrap_or("");
        if host.is_empty() || crate::handlers::platform::is_private_host(host) {
            return Err(ApiError::bad_request(
                "Private or local addresses are not allowed",
            ));
        }
        let mut headers = Headers::new();
        let _ = headers.set("user-agent", "itsaplan-worker/0.1");
        let mut init = RequestInit::new();
        init.with_method(Method::Get).with_headers(headers);
        let request = Request::new_with_init(&url, &init)
            .map_err(|e| ApiError::bad_request(&e.to_string()))?;
        let mut resp = Fetch::Request(request)
            .send()
            .await
            .map_err(|e| ApiError::bad_request(&e.to_string()))?;
        if !(200..300).contains(&resp.status_code()) {
            return Err(ApiError::bad_request("Could not fetch the asset URL"));
        }
        if content_type.is_empty() {
            if let Ok(Some(value)) = resp.headers().get("content-type") {
                content_type = value;
            }
        }
        resp.bytes()
            .await
            .map_err(|e| ApiError::bad_request(&e.to_string()))?
    } else {
        return Err(ApiError::bad_request("contentBase64 or url is required"));
    };
    let value = store_document_asset(env, user, id, &filename, &content_type, bytes).await?;
    Ok(ApiResponse::created(value))
}

pub async fn get_document_asset_raw(
    env: &Env,
    user: &AuthUser,
    id: i64,
    public_id: &str,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    let row: Option<AssetRow> = first(
        env,
        "SELECT public_id, name, content_type, size, r2_key, uploaded_by_user_id, created_at FROM document_asset WHERE document_id = ? AND public_id = ?",
        &[id.into(), public_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Document asset"))?;
    let bucket = bucket(env)?;
    let object = bucket
        .get(row.r2_key.clone())
        .execute()
        .await
        .map_err(|e| ApiError::internal(format!("R2 get: {e}")))?
        .ok_or_else(|| ApiError::not_found("Document asset"))?;
    let body = object
        .body()
        .ok_or_else(|| ApiError::internal("asset body missing"))?
        .bytes()
        .await
        .map_err(|e| ApiError::internal(format!("R2 body: {e}")))?;
    let inline_types = [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/svg+xml",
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

pub async fn delete_document_asset(
    env: &Env,
    user: &AuthUser,
    id: i64,
    public_id: &str,
) -> Result<ApiResponse, ApiError> {
    let (doc, access) = require_doc(env, user, id).await?;
    can_write_doc(&access)?;
    if doc.is_locked != 0 {
        return Err(ApiError::conflict("This document is locked"));
    }
    let row: Option<AssetRow> = first(
        env,
        "SELECT public_id, name, content_type, size, r2_key, uploaded_by_user_id, created_at FROM document_asset WHERE document_id = ? AND public_id = ?",
        &[id.into(), public_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Document asset"))?;
    if row.uploaded_by_user_id.as_deref() != Some(user.id.as_str())
        && !can_manage_doc(&doc, user, &access)
    {
        return Err(ApiError::forbidden(
            "Only the uploader or a document owner can delete this asset",
        ));
    }
    run(
        env,
        "DELETE FROM document_asset WHERE document_id = ? AND public_id = ?",
        &[id.into(), public_id.into()],
    )
    .await?;
    if let Ok(bucket) = bucket(env) {
        let _ = bucket.delete(row.r2_key).await;
    }
    Ok(ApiResponse::no_content())
}

pub async fn view_document_asset(
    env: &Env,
    user: &AuthUser,
    id: i64,
    public_id: &str,
) -> Result<ApiResponse, ApiError> {
    require_doc(env, user, id).await?;
    let row: Option<AssetRow> = first(
        env,
        "SELECT public_id, name, content_type, size, r2_key, uploaded_by_user_id, created_at FROM document_asset WHERE document_id = ? AND public_id = ?",
        &[id.into(), public_id.into()],
    )
    .await?;
    let row = row.ok_or_else(|| ApiError::not_found("Document asset"))?;
    let mut value = asset_json(id, &row);
    if row.content_type.starts_with("text/") && row.size <= 200_000 {
        if let Ok(bucket) = bucket(env) {
            if let Ok(Some(object)) = bucket.get(row.r2_key.clone()).execute().await {
                if let Some(body) = object.body() {
                    if let Ok(bytes) = body.bytes().await {
                        value["text"] = json!(String::from_utf8_lossy(&bytes));
                    }
                }
            }
        }
    }
    Ok(ApiResponse::ok(value))
}

pub fn parse_doc_id(raw: &str) -> Result<i64, ApiError> {
    parse_id(raw, "document")
}

pub fn unused_query_i64(req: &HttpReq) -> Result<Option<i64>, ApiError> {
    query_i64(req, "projectId")
}
