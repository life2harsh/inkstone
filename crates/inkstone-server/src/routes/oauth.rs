use std::collections::HashMap;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, COOKIE, LOCATION, ORIGIN, SET_COOKIE, VARY,
};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Form, Json, Router};
use base64::Engine;
use chrono::{DateTime, Utc};
use inkstone_core::crypto;
use reqwest::Url;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use crate::auth::{self, Auth, hash_secret, new_secret};
use crate::connected::workspace_key;
use crate::error::{AppError, AppResult};
use crate::oauth_client::{ClientDocument, redirect_allowed};
use crate::state::AppState;

const CSRF_COOKIE: &str = "inkstone_oauth_csrf";
const CONSENT_SECONDS: i32 = 600;
const CODE_SECONDS: i32 = 120;
const ACCESS_SECONDS: i32 = 3600;
const REFRESH_SECONDS: i32 = 60 * 24 * 3600;
const CARRIED: &[&str] = &[
    "response_type",
    "client_id",
    "redirect_uri",
    "code_challenge",
    "code_challenge_method",
    "state",
    "scope",
    "resource",
];

type Params = HashMap<String, String>;

pub fn issuer(state: &AppState) -> String {
    state
        .config
        .public_base_url
        .trim_end_matches('/')
        .to_string()
}

pub fn resource(state: &AppState) -> String {
    format!("{}/mcp", issuer(state))
}

async fn protected_resource(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "resource": resource(&state),
        "resource_name": "Inkstone",
        "authorization_servers": [issuer(&state)],
        "scopes_supported": ["notes:read", "notes:write"],
        "bearer_methods_supported": ["header"],
    }))
}

async fn server_metadata(State(state): State<AppState>) -> Json<serde_json::Value> {
    let base = issuer(&state);
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true,
        "scopes_supported": ["notes:read", "notes:write", "offline_access"],
    }))
}

struct Request {
    client: ClientDocument,
    redirect: Url,
    write: bool,
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title} · Inkstone</title><style>{}</style></head>\
         <body><main><p class=\"brand\">Inkstone</p><h1>{title}</h1>{body}</main></body></html>",
        include_str!("oauth.css")
    );
    (
        status,
        [
            (
                CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'",
            ),
            (CACHE_CONTROL, "no-store"),
            (VARY, "*"),
        ],
        Html(html),
    )
        .into_response()
}

fn failure(message: &str) -> Response {
    page(
        StatusCode::BAD_REQUEST,
        "Cannot connect",
        &format!("<p>{}</p>", escape(message)),
    )
}

fn redirect_back(state: &AppState, target: &Url, params: &Params, extra: (&str, &str)) -> Response {
    let mut url = target.clone();
    {
        let mut query = url.query_pairs_mut();
        query.append_pair(extra.0, extra.1);
        if let Some(value) = params.get("state") {
            query.append_pair("state", value);
        }
        query.append_pair("iss", &issuer(state));
    }
    (
        StatusCode::SEE_OTHER,
        [
            (LOCATION, url.to_string()),
            (CACHE_CONTROL, "no-store".into()),
        ],
    )
        .into_response()
}

async fn parse_request(
    state: &AppState,
    headers: &HeaderMap,
    params: &Params,
) -> Result<Request, Response> {
    let get = |name: &str| params.get(name).map(String::as_str).unwrap_or_default();
    auth::record_rate_limit(
        state,
        "oauth_authorize",
        &auth::client_key(headers, ""),
        60,
        60,
    )
    .await
    .map_err(IntoResponse::into_response)?;
    let client = state
        .oauth_clients
        .fetch(get("client_id"))
        .await
        .map_err(|error| failure(&error))?;
    let redirect = Url::parse(get("redirect_uri"))
        .ok()
        .filter(|_| redirect_allowed(&client, get("redirect_uri")))
        .ok_or_else(|| failure("This redirect address is not registered for the app."))?;
    let scopes: Vec<&str> = get("scope").split_whitespace().collect();
    let requested = get("resource");
    let error = if get("response_type") != "code" {
        Some("unsupported_response_type")
    } else if get("code_challenge").len() != 43 || get("code_challenge_method") != "S256" {
        Some("invalid_request")
    } else if !requested.is_empty() && requested.trim_end_matches('/') != resource(state) {
        Some("invalid_target")
    } else {
        None
    };
    if let Some(error) = error {
        return Err(redirect_back(state, &redirect, params, ("error", error)));
    }
    let write = scopes.contains(&"notes:write") || !scopes.contains(&"notes:read");
    Ok(Request {
        client,
        redirect,
        write,
    })
}

fn hidden(params: &Params, csrf: &str, step: &str) -> String {
    CARRIED
        .iter()
        .filter_map(|name| Some((*name, params.get(*name)?.as_str())))
        .chain([("csrf", csrf), ("step", step)])
        .map(|(name, value)| {
            format!(
                "<input type=\"hidden\" name=\"{name}\" value=\"{}\">",
                escape(value)
            )
        })
        .collect()
}

fn destination(request: &Request) -> String {
    let client = Url::parse(&request.client.client_id).ok();
    let client_host = client.as_ref().and_then(Url::host_str).unwrap_or("?");
    let redirect_host = request.redirect.host_str().unwrap_or("?");
    let local = if request.redirect.scheme() == "http" {
        "<p class=\"warn\">This app runs on your own computer. Continue only if you just started it.</p>"
    } else {
        ""
    };
    format!(
        "<dl><dt>App</dt><dd>{}</dd><dt>Identified by</dt><dd>{}</dd>\
         <dt>Sends you back to</dt><dd>{}</dd></dl>{local}",
        escape(request.client.client_name.as_deref().unwrap_or(client_host)),
        escape(client_host),
        escape(redirect_host),
    )
}

fn continue_page(request: &Request, params: &Params, csrf: &str) -> Response {
    let body = format!(
        "{}<form method=\"post\" action=\"/oauth/authorize\">{}<button>Continue</button></form>",
        destination(request),
        hidden(params, csrf, "signin"),
    );
    page(StatusCode::OK, "Connect to Inkstone", &body)
}

async fn signed_in(state: &AppState, headers: &HeaderMap) -> AppResult<Option<Uuid>> {
    match auth::authenticate_session(headers, state).await {
        Ok(user) => Ok(Some(user.user_id)),
        Err(AppError::Unauthorized(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn connected_vaults(state: &AppState, user_id: Uuid) -> AppResult<Vec<(Uuid, String)>> {
    let rows: Vec<(Uuid, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT w.id, w.encrypted_metadata, w.metadata_nonce FROM workspaces w
         JOIN workspace_members m ON m.workspace_id = w.id AND m.user_id = $1
         JOIN server_workspace_keys k ON k.workspace_id = w.id
         WHERE w.protection = 'connected' ORDER BY w.created_at",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await?;
    let mut vaults = Vec::new();
    for (id, metadata, nonce) in rows {
        let key = workspace_key(state, id).await?;
        vaults.push((id, vault_name(&key, id, &nonce, &metadata)));
    }
    Ok(vaults)
}

pub fn vault_name(key: &[u8; 32], id: Uuid, nonce: &[u8], metadata: &[u8]) -> String {
    crypto::open(key, nonce, metadata, &crypto::workspace_metadata_aad(id))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value["name"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "Untitled vault".into())
}

async fn consent_page(
    state: &AppState,
    request: &Request,
    params: &Params,
    csrf: &str,
    user_id: Uuid,
    message: &str,
) -> AppResult<Response> {
    let vaults = connected_vaults(state, user_id).await?;
    let ticket = new_secret();
    sqlx::query("DELETE FROM oauth_consents WHERE expires_at <= NOW()")
        .execute(&state.db)
        .await?;
    sqlx::query(
        "INSERT INTO oauth_consents (ticket_hash, user_id, expires_at)
         VALUES ($1, $2, NOW() + make_interval(secs => $3))",
    )
    .bind(hash_secret(ticket.as_bytes()))
    .bind(user_id)
    .bind(f64::from(CONSENT_SECONDS))
    .execute(&state.db)
    .await?;
    let start = format!(
        "{}<form method=\"post\" action=\"/oauth/authorize\">{}\
         <input type=\"hidden\" name=\"ticket\" value=\"{ticket}\">",
        destination(request),
        hidden(params, csrf, "consent"),
    );
    let deny = "<button class=\"quiet\" name=\"decision\" value=\"deny\">Cancel</button></form>";
    if vaults.is_empty() {
        let body = format!(
            "<p>You have no connected vault, so there is nothing to share. Private vaults are \
             end-to-end encrypted and no app can read them.</p><p>To continue, create a new vault \
             in Inkstone, choose <b>Connected</b>, move the notes you want to share into it, then \
             connect again.</p>{start}{deny}"
        );
        return Ok(page(StatusCode::OK, "No connected vault", &body));
    }
    let choices: String = vaults
        .iter()
        .map(|(id, name)| {
            format!(
                "<label class=\"check\"><input type=\"checkbox\" name=\"vault_{id}\"> {}</label>",
                escape(name)
            )
        })
        .collect();
    let access = if request.write {
        "<label class=\"check\"><input type=\"checkbox\" name=\"read_only\"> Read only (no creating or editing)</label>"
    } else {
        "<p>This app asked for read-only access.</p>"
    };
    let body = format!(
        "<p class=\"warn\">{}</p>{start}<fieldset><legend>Vaults this app may use</legend>{choices}</fieldset>\
         {access}<button name=\"decision\" value=\"allow\">Allow</button>{deny}",
        escape(message),
    );
    Ok(page(StatusCode::OK, "Allow access?", &body))
}

fn csrf_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == CSRF_COOKIE).then(|| value.to_string()))
        .filter(|value| value.len() == 43)
}

async fn authorize_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    let request = match parse_request(&state, &headers, &params).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let csrf = csrf_cookie(&headers).unwrap_or_else(new_secret);
    let secure = if state.config.cookie_secure {
        "; Secure"
    } else {
        ""
    };
    let cookie =
        format!("{CSRF_COOKIE}={csrf}; Path=/oauth; HttpOnly; SameSite=Lax; Max-Age=3600{secure}");
    let page = match signed_in(&state, &headers).await {
        Ok(Some(user_id)) => consent_page(&state, &request, &params, &csrf, user_id, "").await,
        Ok(None) => Ok(continue_page(&request, &params, &csrf)),
        Err(error) => Err(error),
    };
    ([(SET_COOKIE, cookie)], page).into_response()
}

async fn authorize_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(params): Form<Params>,
) -> Response {
    let get = |name: &str| params.get(name).map(String::as_str).unwrap_or_default();
    let foreign = headers.get(ORIGIN).is_some_and(|origin| {
        let origin = origin.to_str().unwrap_or_default();
        origin != issuer(&state) && !state.config.allowed_origins.iter().any(|o| o == origin)
    });
    let csrf = csrf_cookie(&headers)
        .filter(|cookie| auth::secrets_equal(cookie.as_bytes(), get("csrf").as_bytes()));
    let Some(csrf) = csrf.filter(|_| !foreign) else {
        return page(
            StatusCode::FORBIDDEN,
            "Page expired",
            "<p>Go back to the app and start connecting again. Cookies must be enabled.</p>",
        );
    };
    let request = match parse_request(&state, &headers, &params).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let result = match get("step") {
        "signin" => sign_in(&state, &headers, &request, &params, &csrf).await,
        "consent" => decide(&state, &request, &params, &csrf).await,
        _ => Ok(failure("Unknown step.")),
    };
    result.unwrap_or_else(IntoResponse::into_response)
}

async fn sign_in(
    state: &AppState,
    headers: &HeaderMap,
    request: &Request,
    params: &Params,
    csrf: &str,
) -> AppResult<Response> {
    if let Some(user_id) = signed_in(state, headers).await? {
        return consent_page(state, request, params, csrf, user_id, "").await;
    }
    let mut back =
        Url::parse(&issuer(state)).map_err(|error| AppError::Internal(error.to_string()))?;
    back.query_pairs_mut().extend_pairs(
        CARRIED
            .iter()
            .filter_map(|name| Some((*name, params.get(*name)?))),
    );
    let location = format!(
        "{}/#connect={}",
        issuer(state),
        back.query().unwrap_or_default()
    );
    Ok((StatusCode::SEE_OTHER, [(LOCATION, location)]).into_response())
}

async fn decide(
    state: &AppState,
    request: &Request,
    params: &Params,
    csrf: &str,
) -> AppResult<Response> {
    let get = |name: &str| params.get(name).map(String::as_str).unwrap_or_default();
    let user_id: Option<Uuid> = sqlx::query_scalar(
        "DELETE FROM oauth_consents WHERE ticket_hash = $1 AND expires_at > NOW() RETURNING user_id",
    )
    .bind(hash_secret(get("ticket").as_bytes()))
    .fetch_optional(&state.db)
    .await?;
    let Some(user_id) = user_id else {
        return Ok(failure(
            "This page expired. Start connecting again from the app.",
        ));
    };
    if get("decision") != "allow" {
        return Ok(redirect_back(
            state,
            &request.redirect,
            params,
            ("error", "access_denied"),
        ));
    }
    let chosen: Vec<Uuid> = connected_vaults(state, user_id)
        .await?
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| params.contains_key(&format!("vault_{id}")))
        .collect();
    if chosen.is_empty() {
        return consent_page(
            state,
            request,
            params,
            csrf,
            user_id,
            "Choose at least one vault.",
        )
        .await;
    }
    let scope = if request.write && !params.contains_key("read_only") {
        "notes:read notes:write"
    } else {
        "notes:read"
    };
    let client_id = &request.client.client_id;
    let name: String = request
        .client
        .client_name
        .as_deref()
        .or_else(|| request.redirect.host_str())
        .unwrap_or("App")
        .chars()
        .take(80)
        .collect();
    let device_name = format!("Connected app: {name}");
    let mut tx = state.db.begin().await?;
    let device: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM devices WHERE user_id = $1 AND device_name = $2 AND revoked_at IS NULL LIMIT 1",
    )
    .bind(user_id)
    .bind(&device_name)
    .fetch_optional(&mut *tx)
    .await?;
    let device = match device {
        Some(device) => device,
        None => {
            sqlx::query_scalar(
                "INSERT INTO devices (user_id, device_name) VALUES ($1, $2) RETURNING id",
            )
            .bind(user_id)
            .bind(&device_name)
            .fetch_one(&mut *tx)
            .await?
        }
    };
    let grant = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO oauth_grants (id, user_id, device_id, client_id, client_name, resource, scope)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(grant)
    .bind(user_id)
    .bind(device)
    .bind(client_id)
    .bind(&name)
    .bind(resource(state))
    .bind(scope)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO oauth_grant_vaults (grant_id, workspace_id) SELECT $1, UNNEST($2::uuid[])",
    )
    .bind(grant)
    .bind(&chosen)
    .execute(&mut *tx)
    .await?;
    let code = format!("inkc_{}", new_secret());
    sqlx::query(
        "INSERT INTO oauth_codes (code_hash, grant_id, redirect_uri, code_challenge, expires_at)
         VALUES ($1, $2, $3, $4, NOW() + make_interval(secs => $5))",
    )
    .bind(hash_secret(code.as_bytes()))
    .bind(grant)
    .bind(get("redirect_uri"))
    .bind(get("code_challenge"))
    .bind(f64::from(CODE_SECONDS))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(redirect_back(
        state,
        &request.redirect,
        params,
        ("code", &code),
    ))
}

fn oauth_error(error: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        [(CACHE_CONTROL, "no-store")],
        Json(json!({ "error": error })),
    )
        .into_response()
}

async fn drop_grant(state: &AppState, grant: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM oauth_grants WHERE id = $1")
        .bind(grant)
        .execute(&state.db)
        .await?;
    Ok(())
}

async fn redeem_code(state: &AppState, params: &Params) -> AppResult<Result<Uuid, &'static str>> {
    let get = |name: &str| params.get(name).map(String::as_str).unwrap_or_default();
    let hash = hash_secret(get("code").as_bytes());
    let row: Option<(Uuid, String, String, String, String)> = sqlx::query_as(
        "UPDATE oauth_codes c SET consumed_at = NOW() FROM oauth_grants g
         WHERE c.code_hash = $1 AND g.id = c.grant_id AND c.consumed_at IS NULL AND c.expires_at > NOW()
         RETURNING g.id, g.client_id, c.redirect_uri, c.code_challenge, g.resource",
    )
    .bind(&hash)
    .fetch_optional(&state.db)
    .await?;
    let Some((grant, client_id, redirect, challenge, audience)) = row else {
        sqlx::query(
            "DELETE FROM oauth_grants WHERE id IN
             (SELECT grant_id FROM oauth_codes WHERE code_hash = $1 AND consumed_at IS NOT NULL)",
        )
        .bind(&hash)
        .execute(&state.db)
        .await?;
        return Ok(Err("invalid_grant"));
    };
    let verifier = get("code_verifier");
    let proof =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash_secret(verifier.as_bytes()));
    let requested = get("resource").trim_end_matches('/');
    let error = if get("client_id") != client_id
        || get("redirect_uri") != redirect
        || !(43..=128).contains(&verifier.len())
        || proof != challenge
    {
        Some("invalid_grant")
    } else if !requested.is_empty() && requested != audience {
        Some("invalid_target")
    } else {
        None
    };
    if let Some(error) = error {
        drop_grant(state, grant).await?;
        return Ok(Err(error));
    }
    Ok(Ok(grant))
}

async fn rotate_refresh(
    state: &AppState,
    params: &Params,
) -> AppResult<Result<Uuid, &'static str>> {
    let get = |name: &str| params.get(name).map(String::as_str).unwrap_or_default();
    let hash = hash_secret(get("refresh_token").as_bytes());
    let requested = get("resource").trim_end_matches('/');
    if !requested.is_empty() && requested != resource(state) {
        return Ok(Err("invalid_target"));
    }
    let grant: Option<Uuid> = sqlx::query_scalar(
        "UPDATE oauth_tokens t SET consumed_at = NOW() FROM oauth_grants g
         WHERE t.token_hash = $1 AND t.kind = 'refresh' AND g.id = t.grant_id AND g.client_id = $2
           AND t.consumed_at IS NULL AND t.expires_at > NOW()
         RETURNING g.id",
    )
    .bind(&hash)
    .bind(get("client_id"))
    .fetch_optional(&state.db)
    .await?;
    if grant.is_none() {
        sqlx::query(
            "DELETE FROM oauth_grants WHERE id IN
             (SELECT grant_id FROM oauth_tokens WHERE token_hash = $1 AND consumed_at IS NOT NULL)",
        )
        .bind(&hash)
        .execute(&state.db)
        .await?;
    }
    Ok(grant.ok_or("invalid_grant"))
}

async fn token(State(state): State<AppState>, Form(params): Form<Params>) -> AppResult<Response> {
    sqlx::query(
        "DELETE FROM oauth_grants g WHERE
         NOT EXISTS(SELECT 1 FROM oauth_codes c WHERE c.grant_id = g.id AND c.expires_at > NOW())
         AND NOT EXISTS(SELECT 1 FROM oauth_tokens t WHERE t.grant_id = g.id AND t.expires_at > NOW())",
    )
    .execute(&state.db)
    .await?;
    sqlx::query("DELETE FROM oauth_tokens WHERE expires_at <= NOW()")
        .execute(&state.db)
        .await?;
    let redeemed = match params.get("grant_type").map(String::as_str) {
        Some("authorization_code") => redeem_code(&state, &params).await?,
        Some("refresh_token") => rotate_refresh(&state, &params).await?,
        _ => Err("unsupported_grant_type"),
    };
    let grant = match redeemed {
        Ok(grant) => grant,
        Err(error) => return Ok(oauth_error(error)),
    };
    let access = format!("inko_{}", new_secret());
    let refresh = format!("inkr_{}", new_secret());
    for (token, kind, seconds) in [
        (&access, "access", ACCESS_SECONDS),
        (&refresh, "refresh", REFRESH_SECONDS),
    ] {
        sqlx::query(
            "INSERT INTO oauth_tokens (token_hash, grant_id, kind, expires_at)
             VALUES ($1, $2, $3, NOW() + make_interval(secs => $4))",
        )
        .bind(hash_secret(token.as_bytes()))
        .bind(grant)
        .bind(kind)
        .bind(f64::from(seconds))
        .execute(&state.db)
        .await?;
    }
    let scope: String = sqlx::query_scalar("SELECT scope FROM oauth_grants WHERE id = $1")
        .bind(grant)
        .fetch_one(&state.db)
        .await?;
    Ok((
        [(CACHE_CONTROL, "no-store")],
        Json(json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": ACCESS_SECONDS,
            "refresh_token": refresh,
            "scope": scope,
        })),
    )
        .into_response())
}

async fn revoke(
    State(state): State<AppState>,
    Form(params): Form<Params>,
) -> AppResult<StatusCode> {
    let token = params.get("token").map(String::as_str).unwrap_or_default();
    sqlx::query(
        "DELETE FROM oauth_grants g USING oauth_tokens t
         WHERE t.token_hash = $1 AND g.id = t.grant_id AND ($2::text IS NULL OR g.client_id = $2)",
    )
    .bind(hash_secret(token.as_bytes()))
    .bind(params.get("client_id"))
    .execute(&state.db)
    .await?;
    Ok(StatusCode::OK)
}

#[derive(Serialize, sqlx::FromRow)]
struct ConnectedApp {
    id: Uuid,
    client_id: String,
    client_name: String,
    scope: String,
    vault_ids: Vec<Uuid>,
    created_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
}

async fn list_apps(
    State(state): State<AppState>,
    Auth(user): Auth,
) -> AppResult<Json<Vec<ConnectedApp>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT g.id, g.client_id, g.client_name, g.scope, g.created_at, g.last_used_at,
                    ARRAY(SELECT v.workspace_id FROM oauth_grant_vaults v WHERE v.grant_id = g.id) AS vault_ids
             FROM oauth_grants g WHERE g.user_id = $1
               AND EXISTS(SELECT 1 FROM oauth_tokens t WHERE t.grant_id = g.id AND t.expires_at > NOW())
             ORDER BY g.created_at DESC",
        )
        .bind(user.user_id)
        .fetch_all(&state.db)
        .await?,
    ))
}

async fn revoke_app(
    State(state): State<AppState>,
    Auth(user): Auth,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let deleted = sqlx::query("DELETE FROM oauth_grants WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user.user_id)
        .execute(&state.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("Connected app not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(server_metadata),
        )
        .route(
            "/oauth/authorize",
            get(authorize_start).post(authorize_submit),
        )
        .route("/oauth/token", post(token))
        .route("/oauth/revoke", post(revoke))
        .route("/api/connected-apps", get(list_apps))
        .route("/api/connected-apps/{id}", delete(revoke_app))
        .layer(DefaultBodyLimit::max(16 * 1024))
}
