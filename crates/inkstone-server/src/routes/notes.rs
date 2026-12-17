use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use inkstone_core::crypto;
use inkstone_core::{
    BlockContent, BlockId, DocId, DocumentBlock, DocumentOp, DocumentUpdate, UpdateId,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::{Auth, hash_secret, new_secret};
use crate::connected::workspace_key;
use crate::db;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

const MAX_NOTE_BYTES: usize = 2 * 1024 * 1024;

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

async fn create_note(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<NoteRequest>,
) -> AppResult<Json<NoteResponse>> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| token.starts_with("ink_"))
        .ok_or_else(|| AppError::Unauthorized("Vault token required".into()))?;
    let (workspace_id, user_id, device): (Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT workspace_id, user_id, device_id FROM vault_tokens WHERE token_hash = $1",
    )
    .bind(hash_secret(token.trim().as_bytes()))
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::Unauthorized("Unknown vault token".into()))?;
    db::verify_workspace_write(&state.db, workspace_id, user_id).await?;
    if req.markdown.len() > MAX_NOTE_BYTES {
        return Err(AppError::BadRequest("Note is too large".into()));
    }
    let key = workspace_key(&state, workspace_id).await?;
    let fail = |error: String| AppError::Internal(error);
    let (heading, body) = split_title(&req.markdown);
    let title = req
        .title
        .or(heading)
        .map_or_else(|| "Untitled".into(), |t| clean(&t));
    let folder = req
        .folder
        .as_deref()
        .map(|folder| folder.split('/').map(clean).collect::<Vec<_>>().join("/"))
        .filter(|folder| !folder.is_empty());

    let taken: Vec<(Uuid, Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT id, encrypted_path, path_nonce FROM docs WHERE workspace_id = $1")
            .bind(workspace_id)
            .fetch_all(&state.db)
            .await?;
    let taken: std::collections::HashSet<String> = taken
        .into_iter()
        .filter_map(|(id, path, nonce)| {
            crypto::open(&key, &nonce, &path, &crypto::path_aad(workspace_id, id))
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
        })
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
        let plain = serde_json::to_vec(&update).map_err(|e| fail(e.to_string()))?;
        let (nonce, sealed) = crypto::seal(
            &key,
            &plain,
            &crypto::update_aad(workspace_id, doc_id, update.update_id.0),
        )
        .map_err(fail)?;
        db::insert_doc_update_idempotent(
            &state.db,
            doc_id,
            device,
            update.update_id.0,
            sealed,
            nonce.to_vec(),
            1,
        )
        .await?;
    }
    Ok(Json(NoteResponse { doc_id, path }))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/workspaces/{workspace_id}/token", post(issue_token))
        .route("/api/notes", post(create_note))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_NOTE_BYTES + 4096))
}
