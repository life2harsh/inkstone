use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use chrono::{DateTime, Utc};
use inkstone_core::crypto;
use inkstone_core::markdown::materialize_document_markdown;
use inkstone_core::protocol::ServerWsMessage;
use inkstone_core::{
    BlockContent, BlockId, DocId, DocumentBlock, DocumentOp, DocumentUpdate, UpdateId,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::{Auth, hash_secret, new_secret};
use crate::connected::{read_doc, workspace_key};
use crate::db;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub(crate) const MAX_NOTE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize)]
struct TokenResponse {
    token: String,
}

#[derive(Deserialize)]
pub struct NoteRequest {
    pub markdown: String,
    pub title: Option<String>,
    pub folder: Option<String>,
}

#[derive(Serialize)]
struct NoteResponse {
    doc_id: Uuid,
    path: String,
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
pub struct ReadQuery {
    path: String,
}

#[derive(Serialize)]
struct SearchHit {
    path: String,
    title: String,
    snippet: String,
    updated_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct NoteBody {
    path: String,
    title: String,
    markdown: String,
    updated_at: DateTime<Utc>,
}

pub(crate) type VaultDoc = (Uuid, String, DateTime<Utc>);

async fn issue_token(
    State(state): State<AppState>,
    Auth(auth): Auth,
    Path(workspace_id): Path<Uuid>,
) -> AppResult<Json<TokenResponse>> {
    db::verify_workspace_write(&state.db, workspace_id, auth.user_id).await?;
    workspace_key(&state, workspace_id).await?;
    let token = format!("ink_{}", new_secret());
    let device: Option<Uuid> = sqlx::query_scalar(
        "SELECT device_id FROM vault_tokens WHERE workspace_id = $1 AND user_id = $2",
    )
    .bind(workspace_id)
    .bind(auth.user_id)
    .fetch_optional(&state.db)
    .await?;
    let device: Uuid =
        match device {
            Some(device) => device,
            None => sqlx::query_scalar(
                "INSERT INTO devices (user_id, device_name) VALUES ($1, 'App token') RETURNING id",
            )
            .bind(auth.user_id)
            .fetch_one(&state.db)
            .await?,
        };
    sqlx::query(
        "INSERT INTO vault_tokens (workspace_id, user_id, device_id, token_hash) VALUES ($1, $2, $3, $4)
         ON CONFLICT (workspace_id, user_id) DO UPDATE SET token_hash = $4, created_at = NOW()",
    )
    .bind(workspace_id)
    .bind(auth.user_id)
    .bind(device)
    .bind(hash_secret(token.as_bytes()))
    .execute(&state.db)
    .await?;
    Ok(Json(TokenResponse { token }))
}

fn clean(segment: &str) -> String {
    let text: String = segment
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.trim_matches('.').chars().take(120).collect::<String>();
    if text.is_empty() {
        "Untitled".into()
    } else {
        text
    }
}

fn split_title(markdown: &str) -> (Option<String>, String) {
    let body = markdown.trim_start();
    match body.strip_prefix("# ") {
        Some(rest) => {
            let (title, body) = rest.split_once('\n').unwrap_or((rest, ""));
            (
                Some(title.trim().to_string()),
                body.trim_start_matches('\n').to_string(),
            )
        }
        None => (None, body.to_string()),
    }
}

pub(crate) async fn token_owner(state: &AppState, token: &str) -> AppResult<(Uuid, Uuid, Uuid)> {
    if !token.starts_with("ink_") {
        return Err(AppError::Unauthorized("Vault token required".into()));
    }
    sqlx::query_as(
        "SELECT workspace_id, user_id, device_id FROM vault_tokens WHERE token_hash = $1",
    )
    .bind(hash_secret(token.trim().as_bytes()))
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::Unauthorized("Unknown vault token".into()))
}

fn bearer(headers: &HeaderMap) -> &str {
    crate::auth::bearer_token(headers).unwrap_or_default()
}

pub(crate) async fn vault_docs(
    state: &AppState,
    key: &[u8; 32],
    workspace_id: Uuid,
) -> AppResult<Vec<VaultDoc>> {
    let rows: Vec<(Uuid, Vec<u8>, Vec<u8>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, encrypted_path, path_nonce, updated_at FROM docs
         WHERE workspace_id = $1 ORDER BY updated_at DESC",
    )
    .bind(workspace_id)
    .fetch_all(&state.db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, path, nonce, updated_at)| {
            crypto::open(key, &nonce, &path, &crypto::path_aad(workspace_id, id))
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .map(|path| (id, path, updated_at))
        })
        .collect())
}

async fn readable_vault(
    state: &AppState,
    headers: &HeaderMap,
) -> AppResult<([u8; 32], Uuid, Vec<VaultDoc>)> {
    let (workspace_id, user_id, _) = token_owner(state, bearer(headers)).await?;
    db::verify_workspace_access(&state.db, workspace_id, user_id).await?;
    let key = workspace_key(state, workspace_id).await?;
    let docs = vault_docs(state, &key, workspace_id).await?;
    Ok((key, workspace_id, docs))
}

pub(crate) fn note_title(title: &str, path: &str) -> String {
    if title.is_empty() {
        let name = path.rsplit('/').next().unwrap_or(path);
        name.strip_suffix(".md").unwrap_or(name).to_string()
    } else {
        title.to_string()
    }
}

pub(crate) fn snippet(markdown: &str, at: usize) -> String {
    markdown
        .chars()
        .skip(at.saturating_sub(80))
        .take(200)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

async fn search_notes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> AppResult<Json<Vec<SearchHit>>> {
    let (key, workspace_id, docs) = readable_vault(&state, &headers).await?;
    let needle = query.q.trim().to_lowercase();
    if needle.is_empty() {
        return Err(AppError::BadRequest("Search text is required".into()));
    }
    let limit = query.limit.unwrap_or(10).clamp(1, 50);
    let mut hits = Vec::new();
    for (doc_id, path, updated_at) in docs {
        if hits.len() == limit {
            break;
        }
        let Ok(document) = read_doc(&state, &key, workspace_id, doc_id).await else {
            continue;
        };
        let title = note_title(&document.title, &path);
        let markdown = materialize_document_markdown(&document);
        let lower = markdown.to_lowercase();
        let found = lower.find(&needle);
        if found.is_none() && !title.to_lowercase().contains(&needle) {
            continue;
        }
        let at = found.map_or(0, |at| lower[..at].chars().count());
        hits.push(SearchHit {
            snippet: snippet(&markdown, at),
            path,
            title,
            updated_at,
        });
    }
    Ok(Json(hits))
}

async fn read_note(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ReadQuery>,
) -> AppResult<Json<NoteBody>> {
    let (key, workspace_id, docs) = readable_vault(&state, &headers).await?;
    let (doc_id, path, updated_at) = docs
        .into_iter()
        .find(|(_, path, _)| *path == query.path)
        .ok_or_else(|| AppError::NotFound("Note not found".into()))?;
    let document = read_doc(&state, &key, workspace_id, doc_id).await?;
    Ok(Json(NoteBody {
        title: note_title(&document.title, &path),
        markdown: materialize_document_markdown(&document),
        path,
        updated_at,
    }))
}

async fn create_note(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<NoteRequest>,
) -> AppResult<Json<NoteResponse>> {
    let (workspace_id, user_id, device) = token_owner(&state, bearer(&headers)).await?;
    db::verify_workspace_write(&state.db, workspace_id, user_id).await?;
    let key = workspace_key(&state, workspace_id).await?;
    let (doc_id, path) = new_note(&state, &key, workspace_id, user_id, device, req).await?;
    Ok(Json(NoteResponse { doc_id, path }))
}

pub(crate) fn clean_folder(folder: &str) -> String {
    folder
        .split('/')
        .filter(|part| !part.trim().is_empty())
        .map(clean)
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn check_size(text: &str) -> AppResult<()> {
    if text.len() > MAX_NOTE_BYTES {
        return Err(AppError::BadRequest("Note is too large".into()));
    }
    Ok(())
}

pub(crate) async fn new_note(
    state: &AppState,
    key: &[u8; 32],
    workspace_id: Uuid,
    user_id: Uuid,
    device: Uuid,
    req: NoteRequest,
) -> AppResult<(Uuid, String)> {
    check_size(&req.markdown)?;
    let fail = |error: String| AppError::Internal(error);
    let (heading, body) = split_title(&req.markdown);
    let title = req
        .title
        .or(heading)
        .map_or_else(|| "Untitled".into(), |t| clean(&t));
    let folder = req
        .folder
        .as_deref()
        .map(clean_folder)
        .filter(|folder| !folder.is_empty());

    let taken: std::collections::HashSet<String> = vault_docs(&state, &key, workspace_id)
        .await?
        .into_iter()
        .map(|(_, path, _)| path)
        .collect();
    let stem = folder.map_or(title.clone(), |folder| format!("{folder}/{title}"));
    let path = (1..)
        .map(|n| {
            if n == 1 {
                format!("{stem}.md")
            } else {
                format!("{stem} {n}.md")
            }
        })
        .find(|path| !taken.contains(path))
        .unwrap_or_default();

    let doc_id = Uuid::new_v4();
    let (title_nonce, sealed_title) = crypto::seal(
        &key,
        title.as_bytes(),
        &crypto::title_aad(workspace_id, doc_id),
    )
    .map_err(fail)?;
    let (path_nonce, sealed_path) = crypto::seal(
        &key,
        path.as_bytes(),
        &crypto::path_aad(workspace_id, doc_id),
    )
    .map_err(fail)?;
    sqlx::query(
        "INSERT INTO docs (id, workspace_id, encrypted_title, title_nonce, encrypted_path, path_nonce, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(doc_id)
    .bind(workspace_id)
    .bind(sealed_title)
    .bind(title_nonce.to_vec())
    .bind(sealed_path)
    .bind(path_nonce.to_vec())
    .bind(user_id)
    .execute(&state.db)
    .await?;
    let block = DocumentBlock::new(BlockId::new_v4(), BlockContent::Markdown { text: body });
    for op in [
        DocumentOp::SetTitle {
            title: title.clone(),
        },
        DocumentOp::InsertBlock { idx: 0, block },
    ] {
        let update = DocumentUpdate {
            version: op.update_version(),
            update_id: UpdateId::new_v4(),
            doc_id: DocId(doc_id),
            applied_at_ms: chrono::Utc::now().timestamp_millis(),
            op,
        };
        push_update(state, key, workspace_id, device, &update).await?;
    }
    Ok((doc_id, path))
}

pub(crate) async fn push_update(
    state: &AppState,
    key: &[u8; 32],
    workspace_id: Uuid,
    device: Uuid,
    update: &DocumentUpdate,
) -> AppResult<()> {
    let doc_id = update.doc_id.0;
    let (nonce, sealed) = crypto::seal(
        key,
        &serde_json::to_vec(update)?,
        &crypto::update_aad(workspace_id, doc_id, update.update_id.0),
    )
    .map_err(AppError::Internal)?;
    let stored = db::insert_doc_update_idempotent(
        &state.db,
        doc_id,
        device,
        update.update_id.0,
        sealed,
        nonce.to_vec(),
        1,
    )
    .await?;
    if let Some(room) = state.doc_rooms.read().await.get(&doc_id).cloned() {
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let _ = room.send(
            ServerWsMessage::EncryptedUpdate {
                doc_id,
                sender_device_id: stored.sender_device_id,
                update_id: update.update_id,
                seq: stored.seq,
                encrypted_update_b64: encode(&stored.encrypted_update),
                nonce_b64: encode(&stored.nonce),
                aad_version: stored.aad_version,
            }
            .into(),
        );
    }
    Ok(())
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/workspaces/{workspace_id}/token", post(issue_token))
        .route("/api/notes", post(create_note))
        .route("/api/notes/search", get(search_notes))
        .route("/api/notes/read", get(read_note))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_NOTE_BYTES + 4096))
}
