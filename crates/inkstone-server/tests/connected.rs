mod common;

use common::*;
use inkstone_core::crypto;
use inkstone_core::protocol::{
    CreateDocRequest, CreateWorkspaceRequest, PostSnapshotRequest, PostUpdateRequest,
    VaultProtection, WorkspaceResponse,
};
use inkstone_core::{
    BlockContent, BlockId, CollaborativeTextState, DocId, DocumentBlock, DocumentOp,
    DocumentUpdate, SYNCED_DOCUMENT_SNAPSHOT_VERSION, SyncedDocumentSnapshot, TextEdit,
    TextReplicaId, TextTarget, UpdateId, new_document,
};
use inkstone_server::connected::{self, MasterKey};
use uuid::Uuid;

async fn create_vault(
    base: &str,
    key: &[u8; 32],
    protection: VaultProtection,
    sent_key: Option<[u8; 32]>,
) -> reqwest::Response {
    let workspace_id = Uuid::new_v4();
    let metadata =
        crypto::encrypt(key, b"{}", &crypto::workspace_metadata_aad(workspace_id)).unwrap();
    client()
        .post(format!("{base}/api/workspaces"))
        .headers(dev_headers())
        .json(&CreateWorkspaceRequest {
            workspace_id,
            encrypted_metadata_b64: metadata.ciphertext_b64,
            metadata_nonce_b64: metadata.nonce_b64,
            protection,
            workspace_key_b64: sent_key.map(|key| b64_encode(&key)),
        })
        .send()
        .await
        .unwrap()
}

async fn post(base: &str, path: String, body: &impl serde::Serialize) {
    let response = client()
        .post(format!("{base}{path}"))
        .headers(dev_headers())
        .json(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
}

async fn write_note(base: &str, workspace_id: Uuid, key: &[u8; 32]) -> Uuid {
    let doc_id = DocId::new_v4();
    post(
        base,
        format!("/api/workspaces/{workspace_id}/docs"),
        &CreateDocRequest {
            doc_id: doc_id.0,
            encrypted_title_b64: None,
            title_nonce_b64: None,
            encrypted_path_b64: b64_encode(&[3; 16]),
            path_nonce_b64: b64_encode(&[4; 12]),
        },
    )
    .await;
    let block_id = BlockId::new_v4();
    let insert = DocumentOp::InsertBlock {
        idx: 0,
        block: DocumentBlock::new(
            block_id,
            BlockContent::Markdown {
                text: "Hello connected".into(),
            },
        ),
    };
    let insert = DocumentUpdate {
        version: insert.update_version(),
        update_id: UpdateId::new_v4(),
        doc_id,
        applied_at_ms: 1,
        op: insert,
    };
    let mut document = new_document(doc_id);
    inkstone_core::sequenced_replay(&mut document, insert.clone());
    let mut text = CollaborativeTextState::from_legacy(TextReplicaId(7), &document).unwrap();
    let snapshot = SyncedDocumentSnapshot {
        version: SYNCED_DOCUMENT_SNAPSHOT_VERSION,
        complete: true,
        document: document.clone(),
        text_snapshot: text.snapshot(),
    };
    let edit = text
        .local_document_edit(
            &mut document,
            UpdateId::new_v4(),
            2,
            TextTarget::Markdown(block_id),
            TextEdit {
                start_utf16: 15,
                end_utf16: 15,
                replacement: " world".into(),
            },
        )
        .unwrap();
    for update in [&insert, &edit] {
        let sealed = crypto::encrypt(
            key,
            &serde_json::to_vec(update).unwrap(),
            &crypto::update_aad(workspace_id, doc_id.0, update.update_id.0),
        )
        .unwrap();
        post(
            base,
            format!("/api/docs/{}/updates", doc_id.0),
            &PostUpdateRequest {
                encrypted_update_b64: sealed.ciphertext_b64,
                nonce_b64: sealed.nonce_b64,
                aad_version: 1,
                update_id: update.update_id,
                sender_device_id: dev_device_id(),
            },
        )
        .await;
        if update.update_id == insert.update_id {
            let sealed = crypto::encrypt(
                key,
                &serde_json::to_vec(&snapshot).unwrap(),
                &crypto::snapshot_aad(workspace_id, doc_id.0, 1),
            )
            .unwrap();
            post(
                base,
                format!("/api/docs/{}/snapshot", doc_id.0),
                &PostSnapshotRequest {
                    encrypted_snapshot_b64: sealed.ciphertext_b64,
                    nonce_b64: sealed.nonce_b64,
                    base_seq: 1,
                    aad_version: 1,
                },
            )
            .await;
        }
    }
    doc_id.0
}

#[tokio::test]
async fn connected_vault_doc_is_readable_server_side() {
    let (base, pool, state) = setup_with_master_key(Some(MasterKey::new([9; 32]))).await;
    let key = crypto::random_key().unwrap();
    let response = create_vault(&base, &key, VaultProtection::Connected, Some(key)).await;
    assert_eq!(response.status(), 200);
    let workspace: WorkspaceResponse = response.json().await.unwrap();
    assert_eq!(workspace.protection, VaultProtection::Connected);
    let stored: Vec<u8> =
        sqlx::query_scalar("SELECT ciphertext FROM server_workspace_keys WHERE workspace_id = $1")
            .bind(workspace.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!stored.windows(32).any(|window| window == key));
    let doc_id = write_note(&base, workspace.id, &key).await;
    let markdown = connected::doc_markdown(&state, doc_id).await.unwrap();
    assert!(markdown.contains("Hello connected world"), "{markdown}");
}

#[tokio::test]
async fn private_vault_doc_is_not_readable_server_side() {
    let (base, pool, state) = setup_with_master_key(Some(MasterKey::new([9; 32]))).await;
    let key = crypto::random_key().unwrap();
    let response = create_vault(&base, &key, VaultProtection::Private, None).await;
    let workspace: WorkspaceResponse = response.json().await.unwrap();
    assert_eq!(workspace.protection, VaultProtection::Private);
    let held: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM server_workspace_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(held, 0);
    let doc_id = write_note(&base, workspace.id, &key).await;
    assert!(connected::doc_markdown(&state, doc_id).await.is_err());
}

#[tokio::test]
async fn connected_vault_rejects_wrong_key_and_missing_master_key() {
    let (base, _pool, _state) = setup_with_master_key(Some(MasterKey::new([9; 32]))).await;
    let key = crypto::random_key().unwrap();
    let wrong = create_vault(&base, &key, VaultProtection::Connected, Some([1; 32])).await;
    assert_eq!(wrong.status(), 400);
    let missing = create_vault(&base, &key, VaultProtection::Connected, None).await;
    assert_eq!(missing.status(), 400);

    let (base, _pool, state) = setup_with_master_key(None).await;
    let disabled = create_vault(&base, &key, VaultProtection::Connected, Some(key)).await;
    assert_eq!(disabled.status(), 400);
    let private = create_vault(&base, &key, VaultProtection::Private, None).await;
    let workspace: WorkspaceResponse = private.json().await.unwrap();
    let doc_id = write_note(&base, workspace.id, &key).await;
    assert!(connected::doc_markdown(&state, doc_id).await.is_err());
}

#[tokio::test]
async fn a_vault_token_files_markdown_as_a_readable_note() {
    let (base, _pool, state) = setup_with_master_key(Some(MasterKey::new([9; 32]))).await;
    let key = crypto::random_key().unwrap();
    let workspace: WorkspaceResponse =
        create_vault(&base, &key, VaultProtection::Connected, Some(key))
            .await
            .json()
            .await
            .unwrap();
    let issue = |id: Uuid| {
        client()
            .post(format!("{base}/api/workspaces/{id}/token"))
            .headers(dev_headers())
            .send()
    };
    let token = issue(workspace.id)
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let send = |token: String| {
        client()
            .post(format!("{base}/api/notes"))
            .bearer_auth(token)
            .json(&serde_json::json!({
                "markdown": "# Standup: launch/plan\n## TL;DR\n- ship it",
                "folder": "Calls"
            }))
            .send()
    };
    let first: serde_json::Value = send(token.clone()).await.unwrap().json().await.unwrap();
    assert_eq!(first["path"], "Calls/Standup launch plan.md");
    let second: serde_json::Value = send(token.clone()).await.unwrap().json().await.unwrap();
    assert_eq!(second["path"], "Calls/Standup launch plan 2.md");
    let doc_id = Uuid::parse_str(first["doc_id"].as_str().unwrap()).unwrap();
    let markdown = connected::doc_markdown(&state, doc_id).await.unwrap();
    assert!(
        markdown.contains("## TL;DR") && markdown.contains("ship it"),
        "{markdown}"
    );
    assert_eq!(send("ink_nope".into()).await.unwrap().status(), 401);

    let private: WorkspaceResponse = create_vault(&base, &key, VaultProtection::Private, None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(issue(private.id).await.unwrap().status(), 403);
    let renewed = issue(workspace.id)
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_ne!(renewed["token"], token.as_str());
    assert_eq!(send(token).await.unwrap().status(), 401);
}

async fn connected_vault_token(base: &str) -> String {
    let key = crypto::random_key().unwrap();
    let workspace: WorkspaceResponse =
        create_vault(base, &key, VaultProtection::Connected, Some(key))
            .await
            .json()
            .await
            .unwrap();
    client()
        .post(format!("{base}/api/workspaces/{}/token", workspace.id))
        .headers(dev_headers())
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn file_note(base: &str, token: &str, markdown: &str) -> String {
    client()
        .post(format!("{base}/api/notes"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "markdown": markdown }))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["path"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn a_vault_token_searches_and_reads_only_its_own_vault() {
    let (base, _pool, _state) = setup_with_master_key(Some(MasterKey::new([9; 32]))).await;
    let mine = connected_vault_token(&base).await;
    let theirs = connected_vault_token(&base).await;
    let older = file_note(&base, &mine, "# Pricing call\nWe agreed on the Rupee plan.").await;
    let newer = file_note(&base, &mine, "# Groceries\nmilk, eggs, rupee coins").await;
    file_note(&base, &mine, "# Unrelated\nnothing here").await;
    let hidden = file_note(&base, &theirs, "# Rupee secrets\nrupee").await;
    let get = |path: &str, token: &str, query: &[(&str, &str)]| {
        client()
            .get(format!("{base}{path}"))
            .bearer_auth(token)
            .query(query)
            .send()
    };

    let hits: Vec<serde_json::Value> = get("/api/notes/search", &mine, &[("q", "RUPEE")])
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let paths: Vec<_> = hits
        .iter()
        .map(|hit| hit["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, [newer.as_str(), older.as_str()]);
    assert_eq!(hits[1]["title"], "Pricing call");
    assert!(hits[1]["snippet"].as_str().unwrap().contains("Rupee plan"));
    assert!(hits[1]["updated_at"].is_string());
    let limited: Vec<serde_json::Value> = get(
        "/api/notes/search",
        &mine,
        &[("q", "rupee"), ("limit", "1")],
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(limited.len(), 1);

    let note: serde_json::Value = get("/api/notes/read", &mine, &[("path", &older)])
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(note["title"], "Pricing call");
    assert!(note["markdown"].as_str().unwrap().contains("Rupee plan"));
    let status = |response: reqwest::Result<reqwest::Response>| response.unwrap().status();
    assert_eq!(
        status(get("/api/notes/read", &mine, &[("path", &hidden)]).await),
        404
    );
    assert_eq!(
        status(get("/api/notes/read", &mine, &[("path", "Nope.md")]).await),
        404
    );
    for path in ["/api/notes/search", "/api/notes/read"] {
        let query = [("q", "rupee"), ("path", older.as_str())];
        assert_eq!(status(get(path, "ink_nope", &query).await), 401);
    }
}
