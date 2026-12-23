use std::io::Write;
use std::path::Path;

use base64::Engine;
use inkstone_core::crypto;
use inkstone_core::document::InkstoneDocument;
use inkstone_core::{
    CollaborativeTextState, DocId, DocumentUpdate, SyncedDocumentSnapshot, TextReplicaId, UpdateId,
};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const MASTER_KEY_VERSION: i32 = 1;
const MASTER_KEY_FILE: &str = "master.key";

#[derive(Clone, Copy)]
pub struct MasterKey([u8; 32]);

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey([REDACTED])")
    }
}

fn decode_key(value: &str) -> Result<[u8; 32], String> {
    base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| "INKSTONE_MASTER_KEY must be 32 bytes of base64".to_string())
}

impl MasterKey {
    pub fn new(key: [u8; 32]) -> Self {
        Self(key)
    }

    pub fn from_env() -> Result<Option<Self>, String> {
        let env = std::env::var("INKSTONE_MASTER_KEY").ok();
        let dir = std::env::var("INKSTONE_DATA_DIR").ok();
        Self::load(
            env.as_deref().filter(|value| !value.trim().is_empty()),
            dir.as_deref()
                .filter(|value| !value.trim().is_empty())
                .map(Path::new),
        )
    }

    pub fn load(env: Option<&str>, data_dir: Option<&Path>) -> Result<Option<Self>, String> {
        if let Some(value) = env {
            return decode_key(value).map(|key| Some(Self(key)));
        }
        let Some(dir) = data_dir else {
            return Ok(None);
        };
        let path = dir.join(MASTER_KEY_FILE);
        match std::fs::read_to_string(&path) {
            Ok(value) => decode_key(&value).map(|key| Some(Self(key))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let key = crypto::random_key()?;
                std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                options
                    .open(&path)
                    .and_then(|mut file| {
                        file.write_all(
                            base64::engine::general_purpose::STANDARD
                                .encode(key)
                                .as_bytes(),
                        )
                    })
                    .map_err(|error| format!("failed to persist {}: {error}", path.display()))?;
                Ok(Some(Self(key)))
            }
            Err(error) => Err(format!("failed to read {}: {error}", path.display())),
        }
    }

    pub fn wrap_key(
        &self,
        workspace_id: Uuid,
        workspace_key: &[u8; 32],
    ) -> Result<([u8; crypto::NONCE_LEN], Vec<u8>), String> {
        crypto::seal(
            &self.0,
            workspace_key,
            &crypto::server_workspace_key_aad(workspace_id),
        )
    }

    fn unwrap_key(
        &self,
        workspace_id: Uuid,
        nonce: &[u8],
        ciphertext: &[u8],
    ) -> AppResult<[u8; 32]> {
        crypto::open(
            &self.0,
            nonce,
            ciphertext,
            &crypto::server_workspace_key_aad(workspace_id),
        )
        .ok()
        .and_then(|key| key.try_into().ok())
        .ok_or_else(|| AppError::Internal("Server-held vault key failed to open".into()))
    }
}

fn disabled() -> AppError {
    AppError::Forbidden("Connected vaults are not enabled on this server".into())
}

pub async fn workspace_key(state: &AppState, workspace_id: Uuid) -> AppResult<[u8; 32]> {
    let master = state.master_key.ok_or_else(disabled)?;
    let (ciphertext, nonce): (Vec<u8>, Vec<u8>) = sqlx::query_as(
        "SELECT k.ciphertext, k.nonce FROM server_workspace_keys k
         JOIN workspaces w ON w.id = k.workspace_id
         WHERE k.workspace_id = $1 AND w.protection = 'connected'",
    )
    .bind(workspace_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::Forbidden("This vault is private".into()))?;
    master.unwrap_key(workspace_id, &nonce, &ciphertext)
}

pub async fn doc_markdown(state: &AppState, doc_id: Uuid) -> AppResult<String> {
    let workspace_id: Uuid = sqlx::query_scalar("SELECT workspace_id FROM docs WHERE id = $1")
        .bind(doc_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Document not found".into()))?;
    let key = workspace_key(state, workspace_id).await?;
    read_doc(state, &key, workspace_id, doc_id)
        .await
        .map(|document| inkstone_core::markdown::materialize_document_markdown(&document))
}

pub async fn read_doc(
    state: &AppState,
    key: &[u8; 32],
    workspace_id: Uuid,
    doc_id: Uuid,
) -> AppResult<InkstoneDocument> {
    read_doc_text(state, key, workspace_id, doc_id, TextReplicaId(1))
        .await
        .map(|(document, _)| document)
}

pub async fn read_doc_text(
    state: &AppState,
    key: &[u8; 32],
    workspace_id: Uuid,
    doc_id: Uuid,
    replica: TextReplicaId,
) -> AppResult<(InkstoneDocument, CollaborativeTextState)> {
    let corrupt =
        |error: String| AppError::Internal(format!("Vault content is unreadable: {error}"));
    let snapshot: Option<(i64, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT base_seq, encrypted_snapshot, nonce FROM doc_snapshots
         WHERE doc_id = $1 ORDER BY base_seq DESC LIMIT 1",
    )
    .bind(doc_id)
    .fetch_optional(&state.db)
    .await?;
    let snapshot = snapshot
        .map(|(seq, ciphertext, nonce)| {
            crypto::open(
                key,
                &nonce,
                &ciphertext,
                &crypto::snapshot_aad(workspace_id, doc_id, seq),
            )
            .and_then(|bytes| {
                serde_json::from_slice::<SyncedDocumentSnapshot>(&bytes)
                    .map_err(|error| error.to_string())
            })
            .map(|snapshot| (seq, snapshot))
        })
        .transpose()
        .map_err(corrupt)?
        .filter(|(_, snapshot)| snapshot.complete);
    let (base_seq, snapshot) = snapshot.map_or((0, None), |(seq, snapshot)| (seq, Some(snapshot)));
    let rows: Vec<(Uuid, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT update_id, encrypted_update, nonce FROM doc_updates
         WHERE doc_id = $1 AND seq > $2 ORDER BY seq",
    )
    .bind(doc_id)
    .bind(base_seq)
    .fetch_all(&state.db)
    .await?;
    let updates = rows
        .into_iter()
        .map(|(update_id, ciphertext, nonce)| {
            let bytes = crypto::open(
                key,
                &nonce,
                &ciphertext,
                &crypto::update_aad(workspace_id, doc_id, update_id),
            )?;
            let update: DocumentUpdate =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            (update.update_id == UpdateId(update_id))
                .then_some(update)
                .ok_or_else(|| "update identity mismatch".to_string())
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(corrupt)?;
    let (document, mut text) =
        inkstone_core::replay_document_with_text(DocId(doc_id), snapshot, updates, replica)
            .map_err(corrupt)?;
    text.seed_targets(&document)
        .map_err(|error| corrupt(error.to_string()))?;
    Ok((document, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_key_comes_from_env_or_a_persisted_data_dir_file() {
        assert!(MasterKey::load(None, None).unwrap().is_none());
        assert!(MasterKey::load(Some("short"), None).is_err());
        let env = base64::engine::general_purpose::STANDARD.encode([5_u8; 32]);
        assert_eq!(
            MasterKey::load(Some(&env), None).unwrap().unwrap().0,
            [5; 32]
        );
        let dir = std::env::temp_dir().join(format!("inkstone-master-{}", Uuid::new_v4()));
        let first = MasterKey::load(None, Some(&dir)).unwrap().unwrap();
        let second = MasterKey::load(None, Some(&dir)).unwrap().unwrap();
        let workspace = Uuid::new_v4();
        let (nonce, sealed) = first.wrap_key(workspace, &[3; 32]).unwrap();
        assert_eq!(
            second.unwrap_key(workspace, &nonce, &sealed).unwrap(),
            [3; 32]
        );
        assert!(second.unwrap_key(Uuid::new_v4(), &nonce, &sealed).is_err());
        assert!(format!("{first:?}").contains("REDACTED"));
    }
}
