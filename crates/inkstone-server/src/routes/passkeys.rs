use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use inkstone_core::crypto::Ciphertext;
use inkstone_core::protocol::{
    FinishPasskeyRequest, PasskeyCeremony, PasskeyLoginRequest, PasskeyLoginResponse,
    PasskeyResponse, PasswordRequest,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use webauthn_rs::WebauthnBuilder;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, Url, Webauthn,
};

use crate::auth::{self, Auth, AuthUser};
use crate::error::{AppError, AppResult};
use crate::state::AppState;

const MAX_PASSKEYS: usize = 20;
const UNKNOWN: &str =
    "That passkey isn't set up for Inkstone. Sign in with your email and password.";

fn webauthn(state: &AppState) -> AppResult<Webauthn> {
    let unavailable =
        || AppError::BadRequest("Passkeys need this server to have a domain name".into());
    let origin = Url::parse(&state.config.public_base_url).map_err(|_| unavailable())?;
    let host = origin.host_str().ok_or_else(unavailable)?;
    WebauthnBuilder::new(host, &origin)
        .and_then(|builder| builder.rp_name("Inkstone").build())
        .map_err(|_| unavailable())
}

fn account(user: &AuthUser) -> AppResult<(Uuid, &str)> {
    match &user.email {
        Some(email) if user.guest.is_none() && user.public_link.is_none() => {
            Ok((user.user_id.into(), email))
        }
        _ => Err(AppError::Forbidden("Passkeys need an account".into())),
    }
}

async fn limit(state: &AppState, headers: &HeaderMap, scope: &str, who: &str) -> AppResult<()> {
    auth::record_rate_limit(state, scope, &auth::client_key(headers, who), 20, 60).await
}

async fn check_password(
    state: &AppState,
    headers: &HeaderMap,
    user: &AuthUser,
    password: String,
) -> AppResult<()> {
    let (user_id, email) = account(user)?;
    auth::validate_password(&password)?;
    let wrong = || AppError::Forbidden("That password isn't right".into());
    let device_id = user.device_id.ok_or_else(wrong)?.into();
    match auth::check_login(state, headers, email, password, device_id).await {
        Ok(id) if id == user_id => Ok(()),
        Ok(_) | Err(AppError::Unauthorized(_)) => Err(wrong()),
        Err(error) => Err(error),
    }
}

fn internal<E>(_: E) -> AppError {
    AppError::Internal("Passkey data is invalid".into())
}

fn refused<E: std::fmt::Debug>(error: E) -> AppError {
    tracing::warn!(?error, "passkey rejected");
    AppError::BadRequest("That passkey couldn't be verified. Try again.".into())
}

async fn save_challenge(
    state: &AppState,
    user_id: Option<Uuid>,
    challenge: &impl Serialize,
    options: Value,
) -> AppResult<Json<PasskeyCeremony>> {
    sqlx::query("DELETE FROM passkey_challenges WHERE expires_at <= NOW()")
        .execute(&state.db)
        .await?;
    let ceremony_id = Uuid::new_v4();
    sqlx::query("INSERT INTO passkey_challenges (id, user_id, state) VALUES ($1, $2, $3)")
        .bind(ceremony_id)
        .bind(user_id)
        .bind(serde_json::to_value(challenge).map_err(internal)?)
        .execute(&state.db)
        .await?;
    Ok(Json(PasskeyCeremony {
        ceremony_id,
        options,
    }))
}

async fn take_challenge<T: DeserializeOwned>(
    state: &AppState,
    ceremony_id: Uuid,
    user_id: Option<Uuid>,
) -> AppResult<T> {
    let stored: Value = sqlx::query_scalar(
        "DELETE FROM passkey_challenges
         WHERE id = $1 AND user_id IS NOT DISTINCT FROM $2 AND expires_at > NOW()
         RETURNING state",
    )
    .bind(ceremony_id)
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::BadRequest("That took too long. Try again.".into()))?;
    serde_json::from_value(stored).map_err(internal)
}

async fn list(
    State(state): State<AppState>,
    Auth(user): Auth,
) -> AppResult<Json<Vec<PasskeyResponse>>> {
    let (user_id, _) = account(&user)?;
    let rows = sqlx::query_as::<_, (Uuid, String, bool, Time, Option<Time>)>(
        "SELECT id, name, envelope_ciphertext IS NOT NULL, created_at, last_used_at
         FROM passkeys WHERE user_id = $1 ORDER BY created_at",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(
                |(id, name, unlocks, created_at, last_used_at)| PasskeyResponse {
                    id,
                    name,
                    unlocks,
                    created_at,
                    last_used_at,
                },
            )
            .collect(),
    ))
}

type Time = chrono::DateTime<chrono::Utc>;

async fn start_registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Auth(user): Auth,
    Json(req): Json<PasswordRequest>,
) -> AppResult<Json<PasskeyCeremony>> {
    let (user_id, email) = account(&user)?;
    let webauthn = webauthn(&state)?;
    limit(&state, &headers, "passkey_register", &user_id.to_string()).await?;
    check_password(&state, &headers, &user, req.password).await?;
    let existing: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT credential_id FROM passkeys WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(&state.db)
            .await?;
    if existing.len() >= MAX_PASSKEYS {
        return Err(AppError::Conflict(
            "Remove a passkey before adding another".into(),
        ));
    }
    let exclude = existing.into_iter().map(Into::into).collect();
    let (options, registration) = webauthn
        .start_passkey_registration(user_id, email, email, Some(exclude))
        .map_err(refused)?;
    let mut options = serde_json::to_value(options).map_err(internal)?;
    let selection = &mut options["publicKey"]["authenticatorSelection"];
    selection["residentKey"] = json!("required");
    selection["requireResidentKey"] = json!(true);
    save_challenge(&state, Some(user_id), &registration, options).await
}

fn decode(value: &str, length: usize) -> AppResult<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()
        .filter(|bytes| bytes.len() == length)
        .ok_or_else(|| AppError::BadRequest("Invalid passkey envelope".into()))
}

async fn finish_registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Auth(user): Auth,
    Json(req): Json<FinishPasskeyRequest>,
) -> AppResult<Json<Value>> {
    let (user_id, _) = account(&user)?;
    limit(&state, &headers, "passkey_register", &user_id.to_string()).await?;
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::BadRequest(
            "Give the passkey a name of up to 100 characters".into(),
        ));
    }
    let envelope = req
        .envelope
        .map(|e| AppResult::Ok((decode(&e.ciphertext_b64, 48)?, decode(&e.nonce_b64, 12)?)))
        .transpose()?;
    let (ciphertext, nonce) = envelope.unzip();
    let registration: PasskeyRegistration =
        take_challenge(&state, req.ceremony_id, Some(user_id)).await?;
    let credential: RegisterPublicKeyCredential =
        serde_json::from_value(req.credential).map_err(refused)?;
    let passkey = webauthn(&state)?
        .finish_passkey_registration(&credential, &registration)
        .map_err(refused)?;
    let inserted = sqlx::query(
        "INSERT INTO passkeys
           (id, user_id, credential_id, name, credential, envelope_ciphertext, envelope_nonce)
         VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (credential_id) DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(passkey.cred_id().as_slice())
    .bind(name)
    .bind(serde_json::to_value(&passkey).map_err(internal)?)
    .bind(ciphertext)
    .bind(nonce)
    .execute(&state.db)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(AppError::Conflict("That passkey is already added".into()));
    }
    Ok(Json(json!({})))
}

async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Auth(user): Auth,
    Path(id): Path<Uuid>,
    Json(req): Json<PasswordRequest>,
) -> AppResult<Json<Value>> {
    let (user_id, _) = account(&user)?;
    limit(&state, &headers, "passkey_remove", &user_id.to_string()).await?;
    check_password(&state, &headers, &user, req.password).await?;
    let removed = sqlx::query("DELETE FROM passkeys WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(&state.db)
        .await?;
    if removed.rows_affected() == 0 {
        return Err(AppError::NotFound("Passkey".into()));
    }
    Ok(Json(json!({})))
}

async fn start_login(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<PasskeyCeremony>> {
    let webauthn = webauthn(&state)?;
    limit(&state, &headers, "passkey_login_start", "").await?;
    let (mut options, authentication) = webauthn
        .start_discoverable_authentication()
        .map_err(refused)?;
    options.mediation = None;
    let options = serde_json::to_value(options).map_err(internal)?;
    save_challenge(&state, None, &authentication, options).await
}

async fn finish_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PasskeyLoginRequest>,
) -> AppResult<(HeaderMap, Json<PasskeyLoginResponse>)> {
    let webauthn = webauthn(&state)?;
    limit(&state, &headers, "passkey_login_finish", "").await?;
    let authentication: DiscoverableAuthentication =
        take_challenge(&state, req.ceremony_id, None).await?;
    let credential: PublicKeyCredential =
        serde_json::from_value(req.credential).map_err(refused)?;
    let (user_id, credential_id) = webauthn
        .identify_discoverable_authentication(&credential)
        .map_err(refused)?;
    let mut tx = state.db.begin().await?;
    let (id, stored, ciphertext, nonce, email) =
        sqlx::query_as::<_, (Uuid, Value, Option<Vec<u8>>, Option<Vec<u8>>, String)>(
            "SELECT p.id, p.credential, p.envelope_ciphertext, p.envelope_nonce, u.email
             FROM passkeys p JOIN users u ON u.id = p.user_id
             WHERE p.credential_id = $1 AND p.user_id = $2 AND u.email IS NOT NULL
             FOR UPDATE OF p",
        )
        .bind(credential_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::Unauthorized(UNKNOWN.into()))?;
    let mut passkey: Passkey = serde_json::from_value(stored).map_err(internal)?;
    let result = webauthn
        .finish_discoverable_authentication_v2(&credential, authentication, &passkey)
        .map_err(refused)?;
    passkey.update_credential(&result);
    sqlx::query("UPDATE passkeys SET credential = $1, last_used_at = NOW() WHERE id = $2")
        .bind(serde_json::to_value(&passkey).map_err(internal)?)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (cookie, Json(user)) =
        super::auth::start_session(&state, user_id, email, req.device_id, req.device_name).await?;
    let encode = |bytes: Vec<u8>| base64::engine::general_purpose::STANDARD.encode(bytes);
    let envelope = ciphertext.zip(nonce).map(|(ciphertext, nonce)| Ciphertext {
        ciphertext_b64: encode(ciphertext),
        nonce_b64: encode(nonce),
    });
    Ok((cookie, Json(PasskeyLoginResponse { user, envelope })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auth/passkeys", get(list))
        .route(
            "/api/auth/passkeys/register/start",
            post(start_registration),
        )
        .route(
            "/api/auth/passkeys/register/finish",
            post(finish_registration),
        )
        .route("/api/auth/passkeys/{id}/remove", post(remove))
        .route("/api/auth/passkeys/login/start", post(start_login))
        .route("/api/auth/passkeys/login/finish", post(finish_login))
        .layer(DefaultBodyLimit::max(16 * 1024))
}
