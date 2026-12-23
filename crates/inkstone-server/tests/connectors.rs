mod common;

use base64::Engine;
use common::*;
use futures_util::StreamExt;
use inkstone_core::protocol::{
    CreateDocRequest, CreateWorkspaceRequest, LoginRequest, OwnerSetupRequest, RegisterRequest,
    ServerWsMessage, VaultProtection, WorkspaceResponse,
};
use inkstone_core::{DocumentOp, DocumentUpdate, crypto};
use inkstone_server::config::Config;
use inkstone_server::connected::{self, MasterKey};
use inkstone_server::oauth_client::ClientDocument;
use inkstone_server::state::AppState;
use inkstone_server::{auth, db};
use reqwest::header::{COOKIE, LOCATION, ORIGIN, SET_COOKIE, WWW_AUTHENTICATE};
use reqwest::{Response, Url};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery staple";
const EMAIL: &str = "owner@example.com";
const CLIENT: &str = "https://claude.ai/oauth/test-client";
const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";
const RESOURCE: &str = "https://inkstone.test/mcp";

struct App {
    base: String,
    state: AppState,
    cookie: String,
    device: Uuid,
    http: reqwest::Client,
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(auth::hash_secret(verifier.as_bytes()))
}

fn verifier() -> String {
    "v".repeat(43)
}

fn first_cookie(response: &Response) -> String {
    response.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

fn field(html: &str, name: &str) -> String {
    html.split(&format!("name=\"{name}\" value=\""))
        .nth(1)
        .unwrap_or_else(|| panic!("no {name} in {html}"))
        .split('"')
        .next()
        .unwrap()
        .to_string()
}

fn query(response: &Response) -> std::collections::HashMap<String, String> {
    let location = response.headers()[LOCATION].to_str().unwrap();
    Url::parse(location)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

async fn start(config: Config) -> App {
    let pool = db::create_test_pool().await;
    let state = AppState::new(pool.clone(), config).with_master_key(Some(MasterKey::new([9; 32])));
    state.oauth_clients.insert(ClientDocument {
        client_id: CLIENT.into(),
        client_name: Some("Test <Client>".into()),
        redirect_uris: vec![CALLBACK.into(), "http://localhost/callback".into()],
        token_endpoint_auth_method: Some("none".into()),
        token_endpoint_auth_methods_supported: Vec::new(),
    });
    let base = spawn_server_with_state(state.clone()).await;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let device = Uuid::new_v4();
    let response = http
        .post(format!("{base}/api/auth/owner-setup"))
        .json(&OwnerSetupRequest {
            token: issue_owner_setup(&pool, EMAIL).await,
            email: None,
            password: PASSWORD.into(),
            device_id: device,
            device_name: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    App {
        cookie: first_cookie(&response),
        base,
        state,
        device,
        http,
    }
}

async fn app() -> App {
    start(Config {
        email_optional: true,
        ..production_config()
    })
    .await
}

impl App {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn vault(&self, name: &str, protection: VaultProtection) -> Uuid {
        let key = crypto::random_key().unwrap();
        let id = Uuid::new_v4();
        let metadata = crypto::encrypt(
            &key,
            json!({ "name": name, "description": "" })
                .to_string()
                .as_bytes(),
            &crypto::workspace_metadata_aad(id),
        )
        .unwrap();
        let response = self
            .http
            .post(self.url("/api/workspaces"))
            .header(COOKIE, &self.cookie)
            .json(&CreateWorkspaceRequest {
                workspace_id: id,
                encrypted_metadata_b64: metadata.ciphertext_b64,
                metadata_nonce_b64: metadata.nonce_b64,
                protection,
                workspace_key_b64: (protection == VaultProtection::Connected)
                    .then(|| b64_encode(&key)),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        response.json::<WorkspaceResponse>().await.unwrap().id
    }

    async fn opaque_doc(&self, vault: Uuid) -> Uuid {
        let doc_id = Uuid::new_v4();
        let response = self
            .http
            .post(self.url(&format!("/api/workspaces/{vault}/docs")))
            .header(COOKIE, &self.cookie)
            .json(&CreateDocRequest {
                doc_id,
                encrypted_title_b64: None,
                title_nonce_b64: None,
                encrypted_path_b64: b64_encode(&[3; 16]),
                path_nonce_b64: b64_encode(&[4; 12]),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        doc_id
    }

    fn params(&self, scope: &str) -> Vec<(&'static str, String)> {
        vec![
            ("response_type", "code".into()),
            ("client_id", CLIENT.into()),
            ("redirect_uri", CALLBACK.into()),
            ("code_challenge", challenge(&verifier())),
            ("code_challenge_method", "S256".into()),
            ("state", "xyz".into()),
            ("scope", scope.into()),
            ("resource", RESOURCE.into()),
        ]
    }

    async fn authorize(&self, params: &[(&str, String)]) -> Response {
        self.http
            .get(self.url("/oauth/authorize"))
            .query(params)
            .send()
            .await
            .unwrap()
    }

    async fn submit(&self, cookie: &str, form: &[(&str, String)]) -> Response {
        let cookie = format!("{cookie}; {}", self.cookie);
        self.submit_as(&cookie, form).await
    }

    async fn submit_as(&self, cookie: &str, form: &[(&str, String)]) -> Response {
        self.http
            .post(self.url("/oauth/authorize"))
            .header(COOKIE, cookie)
            .form(form)
            .send()
            .await
            .unwrap()
    }

    async fn consent(&self, scope: &str, vaults: &[Uuid], extra: &[(&str, String)]) -> Response {
        let params = self.params(scope);
        let page = self.authorize(&params).await;
        assert_eq!(page.status(), 200);
        let cookie = first_cookie(&page);
        let html = page.text().await.unwrap();
        assert!(html.contains("Test &lt;Client&gt;") && html.contains("claude.ai"));
        let mut form = params.clone();
        form.extend([("csrf", field(&html, "csrf")), ("step", "signin".into())]);
        let html = self.submit(&cookie, &form).await.text().await.unwrap();
        let mut form = params;
        form.extend([
            ("csrf", field(&html, "csrf")),
            ("ticket", field(&html, "ticket")),
            ("step", "consent".into()),
            ("decision", "allow".into()),
        ]);
        form.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
        let names: Vec<String> = vaults.iter().map(|id| format!("vault_{id}")).collect();
        form.extend(names.iter().map(|name| (name.as_str(), "on".to_string())));
        self.submit(&cookie, &form).await
    }

    async fn code(&self, scope: &str, vaults: &[Uuid]) -> String {
        let response = self.consent(scope, vaults, &[]).await;
        assert_eq!(response.status(), 303);
        let query = query(&response);
        assert_eq!(query["state"], "xyz");
        assert_eq!(query["iss"], "https://inkstone.test");
        query["code"].clone()
    }

    async fn token(&self, form: &[(&str, &str)]) -> (u16, Value) {
        let response = self
            .http
            .post(self.url("/oauth/token"))
            .form(form)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.json().await.unwrap())
    }

    async fn redeem(&self, code: &str, verifier: &str, redirect: &str) -> (u16, Value) {
        self.token(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("client_id", CLIENT),
            ("redirect_uri", redirect),
            ("resource", RESOURCE),
        ])
        .await
    }

    async fn refresh(&self, token: &str) -> (u16, Value) {
        self.token(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", token),
            ("client_id", CLIENT),
        ])
        .await
    }

    async fn connect(&self, scope: &str, vaults: &[Uuid]) -> Value {
        let code = self.code(scope, vaults).await;
        let (status, tokens) = self.redeem(&code, &verifier(), CALLBACK).await;
        assert_eq!(status, 200, "{tokens}");
        tokens
    }

    async fn rpc(&self, token: &str, method: &str, params: Value) -> Response {
        self.http
            .post(self.url("/mcp"))
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
            .send()
            .await
            .unwrap()
    }

    async fn call(&self, token: &str, tool: &str, arguments: Value) -> Value {
        let response = self
            .rpc(
                token,
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            )
            .await;
        assert_eq!(response.status(), 200);
        response.json::<Value>().await.unwrap()["result"].clone()
    }

    async fn ok(&self, token: &str, tool: &str, arguments: Value) -> Value {
        let result = self.call(token, tool, arguments).await;
        assert_ne!(result["isError"], true, "{tool}: {result}");
        let content: Value = serde_json::from_str(text(&result["content"][0]["text"])).unwrap();
        assert_eq!(content, result["structuredContent"]);
        content
    }

    async fn fails(&self, token: &str, tool: &str, arguments: Value) -> String {
        let result = self.call(token, tool, arguments).await;
        assert_eq!(result["isError"], true, "{tool}: {result}");
        text(&result["content"][0]["text"]).to_string()
    }

    async fn status(&self, token: &str) -> u16 {
        self.rpc(token, "tools/list", json!({}))
            .await
            .status()
            .as_u16()
    }
}

#[tokio::test]
async fn discovery_describes_the_resource_and_the_authorization_server() {
    let app = app().await;
    let get = |path: &str| {
        let request = app.http.get(app.url(path)).send();
        async move { request.await.unwrap().json::<Value>().await.unwrap() }
    };
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let document = get(path).await;
        assert_eq!(document["resource"], RESOURCE);
        assert_eq!(
            document["authorization_servers"][0],
            "https://inkstone.test"
        );
    }
    let server = get("/.well-known/oauth-authorization-server").await;
    assert_eq!(server["issuer"], "https://inkstone.test");
    assert_eq!(server["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(server["client_id_metadata_document_supported"], true);
    assert_eq!(
        server["authorization_response_iss_parameter_supported"],
        true
    );
    assert!(server.get("registration_endpoint").is_none());

    let anonymous = app
        .http
        .post(app.url("/mcp"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);
    assert_eq!(
        anonymous.headers()[WWW_AUTHENTICATE],
        "Bearer resource_metadata=\"https://inkstone.test/.well-known/oauth-protected-resource/mcp\", scope=\"notes:read notes:write\""
    );
    for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
        let response = app
            .http
            .request(method, app.url("/mcp"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 405);
    }
    let foreign = app
        .http
        .post(app.url("/mcp"))
        .header(ORIGIN, "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 403);
}

#[tokio::test]
async fn both_protocol_generations_work_end_to_end() {
    let app = app().await;
    let vault = app.vault("Shared", VaultProtection::Connected).await;
    let tokens = app
        .connect("notes:read notes:write offline_access", &[vault])
        .await;
    assert_eq!(tokens["scope"], "notes:read notes:write");
    let token = text(&tokens["access_token"]);

    let initialized: Value = app
        .rpc(
            token,
            "initialize",
            json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");

    let modern = |method: &str, params: Value| {
        let mut params = params;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let mut request = app
            .http
            .post(app.url("/mcp"))
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", method)
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }));
        if let Some(name) = params["name"].as_str() {
            request = request.header("mcp-name", name);
        }
        async move {
            let response = request.send().await.unwrap();
            assert_eq!(response.headers()["content-type"], "application/json");
            response.json::<Value>().await.unwrap()["result"].clone()
        }
    };
    let discovered = modern("server/discover", json!({})).await;
    assert!(
        discovered["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-07-28")),
        "{discovered}"
    );
    let listed = modern("tools/list", json!({})).await;
    let tools = listed["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 15);
    for tool in tools {
        assert!(tool["title"].is_string(), "{tool}");
        assert!(tool["annotations"]["readOnlyHint"].is_boolean());
        assert!(tool["annotations"]["destructiveHint"].is_boolean());
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        assert!(!text(&tool["name"]).contains("delete"));
    }
    let called = modern(
        "tools/call",
        json!({ "name": "list_vaults", "arguments": {} }),
    )
    .await;
    assert_eq!(called["structuredContent"]["vaults"][0]["name"], "Shared");
}

#[tokio::test]
async fn tools_write_notes_that_clients_sync() {
    let app = app().await;
    let vault = app.vault("Shared", VaultProtection::Connected).await;
    let tokens = app.connect("notes:read notes:write", &[vault]).await;
    let token = text(&tokens["access_token"]);
    let target = app
        .ok(
            token,
            "create_note",
            json!({ "markdown": "# Pricing\nThe 😀 Rupee plan.\n- [ ] send quote\n- [x] done\n```\n- [ ] not a task\n```" }),
        )
        .await;
    let id = text(&target["id"]).to_string();
    assert!(text(&target["url"]).starts_with("https://inkstone.test/"));
    app.ok(
        token,
        "create_note",
        json!({ "markdown": "See [[Pricing]] rupee", "title": "Call", "folder": "/Calls/" }),
    )
    .await;

    let (sender, mut updates) = tokio::sync::broadcast::channel(8);
    app.state
        .doc_rooms
        .write()
        .await
        .insert(Uuid::parse_str(&id).unwrap(), sender);
    app.ok(
        token,
        "append_to_note",
        json!({ "id": id, "markdown": "Follow up Friday." }),
    )
    .await;
    assert!(updates.try_recv().is_ok());
    app.ok(
        token,
        "edit_note",
        json!({ "id": id, "old_text": "Rupee plan", "new_text": "annual plan" }),
    )
    .await;
    let markdown = connected::doc_markdown(&app.state, Uuid::parse_str(&id).unwrap())
        .await
        .unwrap();
    assert!(
        markdown.contains("The 😀 annual plan.") && markdown.contains("```\nFollow up Friday."),
        "{markdown}"
    );
    let gone = app
        .fails(
            token,
            "edit_note",
            json!({ "id": id, "old_text": "Rupee plan", "new_text": "x" }),
        )
        .await;
    assert!(gone.contains("not found"), "{gone}");
    let twice = app
        .fails(
            token,
            "edit_note",
            json!({ "id": id, "old_text": "- [ ]", "new_text": "x" }),
        )
        .await;
    assert!(twice.contains("2 times"), "{twice}");

    let fetched = app.ok(token, "fetch", json!({ "id": id })).await;
    assert_eq!(fetched["title"], "Pricing");
    assert!(text(&fetched["text"]).contains("annual plan"));
    assert_eq!(fetched["metadata"]["vault"], "Shared");
    let hits = app.ok(token, "search", json!({ "query": "PLAN" })).await;
    assert_eq!(hits["results"][0]["id"], id.as_str());
    assert!(!text(&hits["results"][0]["url"]).is_empty());
    let links = app.ok(token, "get_backlinks", json!({ "id": id })).await;
    assert_eq!(links["backlinks"][0]["title"], "Call");
    let tasks = app.ok(token, "list_open_tasks", json!({})).await;
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(tasks["tasks"][0]["task"], "- [ ] send quote");
    let first = app.ok(token, "list_notes", json!({ "limit": 1 })).await;
    let second = app
        .ok(
            token,
            "list_notes",
            json!({ "limit": 1, "cursor": first["next_cursor"] }),
        )
        .await;
    assert_ne!(first["notes"][0]["id"], second["notes"][0]["id"]);
    assert!(second.get("next_cursor").is_none());
    let calls = app
        .ok(token, "list_notes", json!({ "folder": "Calls" }))
        .await;
    assert_eq!(calls["notes"].as_array().unwrap().len(), 1);
    let today = app
        .ok(token, "daily_note", json!({ "date": "2026-12-22" }))
        .await;
    assert_eq!(today["path"], "Daily/2026-12-22.md");
    assert_eq!(today["created"], true);
    let again = app
        .ok(token, "daily_note", json!({ "date": "2026-12-22" }))
        .await;
    assert_eq!(again["id"], today["id"]);
    assert_eq!(again["created"], false);
}

#[tokio::test]
async fn annotations_are_attributed_live_and_only_removable_by_their_app() {
    let app = app().await;
    let vault = app.vault("Shared", VaultProtection::Connected).await;
    let tokens = app.connect("notes:read notes:write", &[vault]).await;
    let token = text(&tokens["access_token"]);
    let note = app
        .ok(
            token,
            "create_note",
            json!({ "markdown": "# Physics\nThe momentum **p = mv** is conserved." }),
        )
        .await;
    let id = text(&note["id"]).to_string();
    let doc_id = Uuid::parse_str(&id).unwrap();

    let mut request = format!(
        "{}/api/sync/docs/{id}/ws?device_id={}",
        app.base.replace("http", "ws"),
        app.device
    )
    .into_client_request()
    .unwrap();
    request
        .headers_mut()
        .insert("cookie", app.cookie.parse().unwrap());
    request
        .headers_mut()
        .insert("origin", "https://inkstone.test".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    for _ in 0..100 {
        if app.state.doc_rooms.read().await.contains_key(&doc_id) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let key = connected::workspace_key(&app.state, vault).await.unwrap();
    let mut received = async || loop {
        let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .expect("no live update")
            .unwrap()
            .unwrap();
        let Ok(ServerWsMessage::EncryptedUpdate {
            update_id,
            encrypted_update_b64,
            nonce_b64,
            ..
        }) = serde_json::from_str(message.to_text().unwrap())
        else {
            continue;
        };
        let decode = |value: &str| {
            base64::engine::general_purpose::STANDARD
                .decode(value)
                .unwrap()
        };
        let plain = crypto::open(
            &key,
            &decode(&nonce_b64),
            &decode(&encrypted_update_b64),
            &crypto::update_aad(vault, doc_id, update_id.0),
        )
        .unwrap();
        break serde_json::from_slice::<DocumentUpdate>(&plain).unwrap().op;
    };

    app.ok(
        token,
        "edit_note",
        json!({ "id": id, "old_text": "conserved", "new_text": "always conserved" }),
    )
    .await;
    assert!(matches!(
        received().await,
        DocumentOp::ApplyTextUpdateV2 { .. }
    ));
    let mark = app
        .ok(
            token,
            "annotate",
            json!({ "note_id": id, "quote": "p = mv", "style": "circle", "colour": "red" }),
        )
        .await;
    assert!(matches!(received().await, DocumentOp::AddMark { .. }));
    assert_eq!(mark["author"], "Test <Client>, for owner");
    let comment = app
        .ok(
            token,
            "comment",
            json!({ "note_id": id, "quote": "momentum", "body": "Vector quantity" }),
        )
        .await;
    assert!(matches!(received().await, DocumentOp::AddComment { .. }));
    assert!(matches!(received().await, DocumentOp::AddMark { .. }));
    app.ok(
        token,
        "reply_to_comment",
        json!({ "note_id": id, "comment_id": comment["id"], "body": "And conserved" }),
    )
    .await;
    app.ok(
        token,
        "edit_note",
        json!({ "id": id, "old_text": "The momentum", "new_text": "Note: the total momentum" }),
    )
    .await;

    let listed = app
        .ok(token, "list_annotations", json!({ "note_id": id }))
        .await;
    let items = listed["annotations"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let by_id = |id: &Value| items.iter().find(|item| item["id"] == *id).unwrap();
    assert_eq!(by_id(&mark["id"])["quote"], "p = mv");
    assert_eq!(by_id(&comment["id"])["quote"], "momentum");
    assert!(
        items
            .iter()
            .all(|item| item["author"] == "Test <Client>, for owner")
    );
    let fetched = app.ok(token, "fetch", json!({ "id": id })).await;
    assert!(text(&fetched["text"]).contains("the total momentum **p = mv** is always conserved"));

    let other: Value = app
        .http
        .post(app.url(&format!("/api/workspaces/{vault}/token")))
        .header(COOKIE, &app.cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let refused = app
        .fails(
            text(&other["token"]),
            "remove_annotation",
            json!({ "id": mark["id"] }),
        )
        .await;
    assert!(refused.contains("this app made"), "{refused}");
    for annotation in [&mark, &comment] {
        app.ok(
            token,
            "remove_annotation",
            json!({ "id": annotation["id"] }),
        )
        .await;
    }
    let empty = app
        .ok(token, "list_annotations", json!({ "note_id": id }))
        .await;
    assert_eq!(empty["annotations"], json!([]));

    let kept = app
        .ok(
            token,
            "annotate",
            json!({ "note_id": id, "quote": "momentum", "style": "highlight" }),
        )
        .await;
    let reader = app.connect("notes:read", &[vault]).await;
    let reader = text(&reader["access_token"]);
    for (tool, arguments) in [
        (
            "annotate",
            json!({ "note_id": id, "quote": "momentum", "style": "underline" }),
        ),
        (
            "comment",
            json!({ "note_id": id, "quote": "momentum", "body": "x" }),
        ),
        (
            "reply_to_comment",
            json!({ "note_id": id, "comment_id": id, "body": "x" }),
        ),
        ("remove_annotation", json!({ "id": kept["id"] })),
    ] {
        let refused = app.fails(reader, tool, arguments).await;
        assert!(refused.contains("No write access"), "{tool}: {refused}");
    }
    app.ok(reader, "list_annotations", json!({ "note_id": id }))
        .await;
}

#[tokio::test]
async fn private_and_unshared_vaults_are_never_visible() {
    let app = app().await;
    let shared = app.vault("Shared", VaultProtection::Connected).await;
    let unshared = app.vault("Unshared", VaultProtection::Connected).await;
    let private = app.vault("Secret", VaultProtection::Private).await;
    let private_doc = app.opaque_doc(private).await;
    let unshared_doc = app.opaque_doc(unshared).await;
    let tokens = app
        .connect("notes:read notes:write", &[shared, private])
        .await;
    let token = text(&tokens["access_token"]);
    let vaults = app.ok(token, "list_vaults", json!({})).await;
    assert_eq!(vaults["vaults"].as_array().unwrap().len(), 1);
    assert_eq!(vaults["vaults"][0]["id"], shared.to_string());
    for doc in [private_doc, unshared_doc] {
        app.fails(token, "fetch", json!({ "id": doc })).await;
        app.fails(
            token,
            "append_to_note",
            json!({ "id": doc, "markdown": "x" }),
        )
        .await;
    }
    for vault in [private, unshared] {
        let listed = app
            .ok(token, "list_notes", json!({ "vault_id": vault }))
            .await;
        assert_eq!(listed["notes"], json!([]));
        app.fails(
            token,
            "create_note",
            json!({ "markdown": "x", "vault_id": vault }),
        )
        .await;
    }
    let apps: Value = app
        .http
        .get(app.url("/api/connected-apps"))
        .header(COOKIE, &app.cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(apps[0]["vault_ids"], json!([shared]));
}

#[tokio::test]
async fn read_only_connections_cannot_write() {
    let app = app().await;
    let vault = app.vault("Shared", VaultProtection::Connected).await;
    let chosen = app
        .consent(
            "notes:read notes:write",
            &[vault],
            &[("read_only", "on".into())],
        )
        .await;
    let (_, unticked) = app
        .redeem(&query(&chosen)["code"], &verifier(), CALLBACK)
        .await;
    let asked = app.connect("notes:read", &[vault]).await;
    let doc = app.opaque_doc(vault).await;
    for tokens in [unticked, asked] {
        assert_eq!(tokens["scope"], "notes:read");
        let token = text(&tokens["access_token"]);
        app.ok(token, "list_vaults", json!({})).await;
        for (tool, arguments) in [
            ("create_note", json!({ "markdown": "x" })),
            ("append_to_note", json!({ "id": doc, "markdown": "x" })),
            (
                "edit_note",
                json!({ "id": doc, "old_text": "a", "new_text": "b" }),
            ),
            ("daily_note", json!({})),
        ] {
            app.fails(token, tool, arguments).await;
        }
    }
    let written: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM doc_updates")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(written, 0);
}

#[tokio::test]
async fn oauth_tokens_only_work_on_mcp_and_app_tokens_still_do() {
    let app = app().await;
    let vault = app.vault("Shared", VaultProtection::Connected).await;
    let tokens = app.connect("notes:read notes:write", &[vault]).await;
    for name in ["access_token", "refresh_token"] {
        let token = text(&tokens[name]);
        for path in [
            "/api/workspaces",
            "/api/auth/me",
            "/api/notes/search?q=a",
            "/api/connected-apps",
        ] {
            let response = app
                .http
                .get(app.url(path))
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 401, "{path}");
        }
    }
    assert_eq!(app.status(text(&tokens["refresh_token"])).await, 401);

    let issued: Value = app
        .http
        .post(app.url(&format!("/api/workspaces/{vault}/token")))
        .header(COOKIE, &app.cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    app.ok(text(&issued["token"]), "list_vaults", json!({}))
        .await;
}

#[tokio::test]
async fn codes_and_refresh_tokens_are_single_use_and_revocable() {
    let app = app().await;
    let vault = app.vault("Shared", VaultProtection::Connected).await;
    let scope = "notes:read notes:write";

    let code = app.code(scope, &[vault]).await;
    let (status, error) = app.redeem(&code, &"w".repeat(43), CALLBACK).await;
    assert_eq!((status, text(&error["error"])), (400, "invalid_grant"));
    assert_eq!(app.redeem(&code, &verifier(), CALLBACK).await.0, 400);

    let code = app.code(scope, &[vault]).await;
    let wrong = app
        .redeem(&code, &verifier(), "http://localhost/callback")
        .await;
    assert_eq!(wrong.0, 400);

    let code = app.code(scope, &[vault]).await;
    let (status, tokens) = app.redeem(&code, &verifier(), CALLBACK).await;
    assert_eq!(status, 200);
    assert_eq!(app.status(text(&tokens["access_token"])).await, 200);
    assert_eq!(app.redeem(&code, &verifier(), CALLBACK).await.0, 400);
    assert_eq!(app.status(text(&tokens["access_token"])).await, 401);

    let first = app.connect(scope, &[vault]).await;
    let (status, second) = app.refresh(text(&first["refresh_token"])).await;
    assert_eq!(status, 200, "{second}");
    assert_ne!(second["refresh_token"], first["refresh_token"]);
    assert_eq!(app.status(text(&second["access_token"])).await, 200);
    assert_eq!(app.refresh(text(&first["refresh_token"])).await.0, 400);
    assert_eq!(app.status(text(&second["access_token"])).await, 401);
    assert_eq!(app.refresh(text(&second["refresh_token"])).await.0, 400);

    let tokens = app.connect(scope, &[vault]).await;
    let revoked = app
        .http
        .post(app.url("/oauth/revoke"))
        .form(&[
            ("token", text(&tokens["refresh_token"])),
            ("client_id", CLIENT),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 200);
    assert_eq!(app.status(text(&tokens["access_token"])).await, 401);

    let tokens = app.connect(scope, &[vault]).await;
    let apps: Value = app
        .http
        .get(app.url("/api/connected-apps"))
        .header(COOKIE, &app.cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(apps.as_array().unwrap().len(), 1);
    let remove = || {
        app.http
            .delete(app.url(&format!("/api/connected-apps/{}", text(&apps[0]["id"]))))
            .header(COOKIE, &app.cookie)
            .send()
    };
    assert_eq!(remove().await.unwrap().status(), 204);
    assert_eq!(remove().await.unwrap().status(), 404);
    assert_eq!(app.status(text(&tokens["access_token"])).await, 401);

    let stored: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT token_hash FROM oauth_tokens UNION ALL SELECT code_hash FROM oauth_codes",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert!(stored.iter().all(|hash| hash.len() == 32));
}

#[tokio::test]
async fn authorize_rejects_bad_clients_redirects_and_forged_forms() {
    let app = app().await;
    let with = |name: &str, value: &str| {
        let mut params = app.params("notes:read");
        params.iter_mut().find(|p| p.0 == name).unwrap().1 = value.into();
        params
    };
    for params in [
        with("redirect_uri", "https://evil.example/callback"),
        with("client_id", "https://127.0.0.1/id.json"),
        with("client_id", "https://localhost/id.json"),
        with("client_id", "http://claude.ai/id.json"),
    ] {
        let response = app.authorize(&params).await;
        assert_eq!(response.status(), 400);
        assert!(response.headers().get(LOCATION).is_none());
    }
    for (params, error) in [
        (with("code_challenge_method", "plain"), "invalid_request"),
        (with("resource", "https://other.test/mcp"), "invalid_target"),
        (with("response_type", "token"), "unsupported_response_type"),
    ] {
        let response = app.authorize(&params).await;
        assert_eq!(response.status(), 303);
        let query = query(&response);
        assert_eq!(query["error"], error);
        assert_eq!(query["iss"], "https://inkstone.test");
    }
    let local = app
        .authorize(&with("redirect_uri", "http://localhost:5555/callback"))
        .await;
    assert_eq!(local.status(), 200);
    assert_eq!(local.headers()["vary"], "*");
    assert!(
        local.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );

    let params = app.params("notes:read");
    let page = app.authorize(&params).await;
    let cookie = first_cookie(&page);
    let csrf = field(&page.text().await.unwrap(), "csrf");
    let mut form = params;
    form.extend([("csrf", csrf), ("step", "signin".into())]);
    assert_eq!(app.submit("", &form).await.status(), 403);
    let signed_out = app.submit_as(&cookie, &form).await;
    assert_eq!(signed_out.status(), 303);
    let location = signed_out.headers()[LOCATION].to_str().unwrap().to_string();
    let back = location
        .strip_prefix("https://inkstone.test/#connect=")
        .unwrap();
    assert!(!back.contains("csrf"));
    let resumed = app
        .http
        .get(app.url(&format!("/oauth/authorize?{back}")))
        .header(COOKIE, &app.cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(resumed.status(), 200);
    let html = resumed.text().await.unwrap();
    assert!(html.contains("ticket") && !html.contains("password"));
}

#[tokio::test]
async fn a_user_without_a_connected_vault_is_told_what_to_do() {
    let app = app().await;
    app.vault("Secret", VaultProtection::Private).await;
    let params = app.params("notes:read");
    let page = app.authorize(&params).await;
    let cookie = first_cookie(&page);
    let mut form = params;
    form.extend([
        ("csrf", field(&page.text().await.unwrap(), "csrf")),
        ("step", "signin".into()),
    ]);
    let html = app.submit(&cookie, &form).await.text().await.unwrap();
    assert!(html.contains("no connected vault") && !html.contains("value=\"allow\""));
}

#[tokio::test]
async fn repeated_failures_slow_unknown_devices_but_not_known_ones() {
    let app = app().await;
    let login = |device: Uuid, password: &str, ip: u8| {
        app.http
            .post(app.url("/api/auth/login"))
            .header("x-real-ip", format!("203.0.113.{ip}"))
            .json(&LoginRequest {
                email: EMAIL.into(),
                password: password.into(),
                device_id: device,
                device_name: None,
            })
            .send()
    };
    for ip in 0..5 {
        let response = login(Uuid::new_v4(), "not the password", ip).await.unwrap();
        assert_eq!(response.status(), 401);
    }
    let attacker = login(Uuid::new_v4(), PASSWORD, 9).await.unwrap();
    assert_eq!(attacker.status(), 429);
    assert_eq!(login(app.device, PASSWORD, 9).await.unwrap().status(), 200);

    for ip in 0..5 {
        login(Uuid::new_v4(), "not the password", ip).await.unwrap();
    }
    sqlx::query("UPDATE rate_limits SET window_started_at = NOW() - INTERVAL '901 seconds' WHERE scope = 'login_account'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        login(Uuid::new_v4(), PASSWORD, 9).await.unwrap().status(),
        200
    );
}

#[test]
fn only_the_proxy_header_names_the_client() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("cf-connecting-ip", "198.51.100.1".parse().unwrap());
    headers.insert("x-forwarded-for", "198.51.100.2".parse().unwrap());
    assert_eq!(auth::client_key(&headers, "a"), "direct:a");
    headers.insert("x-real-ip", "198.51.100.3".parse().unwrap());
    assert_eq!(auth::client_key(&headers, "a"), "198.51.100.3:a");
}

#[tokio::test]
async fn self_signup_stays_unverified_but_usable() {
    let app = start(Config {
        email_optional: true,
        open_signup: true,
        ..production_config()
    })
    .await;
    let device = Uuid::new_v4();
    let created = app
        .http
        .post(app.url("/api/auth/signup"))
        .json(&RegisterRequest {
            email: "new@example.com".into(),
            password: PASSWORD.into(),
            device_id: device,
            device_name: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 200);
    let me = app
        .http
        .get(app.url("/api/auth/me"))
        .header(COOKIE, first_cookie(&created))
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 200);
    let verified: Vec<bool> = sqlx::query_scalar(
        "SELECT email_verified_at IS NOT NULL FROM users WHERE email IS NOT NULL ORDER BY email",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert_eq!(verified, [false, true]);
}
