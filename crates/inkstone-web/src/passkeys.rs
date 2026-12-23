use crate::{AuthPhase, Driver, api, connect_query, crypto, icons::svg, ui::driver};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use inkstone_core::protocol::{
    FinishPasskeyRequest, PasskeyCeremony, PasskeyLoginRequest, PasskeyLoginResponse,
    PasskeyResponse, PasswordRequest,
};
use js_sys::{Array, ArrayBuffer, Function, JSON, Object, Reflect, Uint8Array};
use leptos::prelude::*;
use serde_json::{Map, Value, json};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};

const PRF_SALT: &[u8] = b"inkstone:v1:passkey-prf";

enum Stop {
    Cancelled,
    Failed(String),
}

impl From<api::ApiError> for Stop {
    fn from(error: api::ApiError) -> Self {
        Stop::Failed(error.message)
    }
}

impl From<String> for Stop {
    fn from(message: String) -> Self {
        Stop::Failed(message)
    }
}

pub(crate) fn supported() -> bool {
    web_sys::window()
        .is_some_and(|window| Reflect::has(&window, &"PublicKeyCredential".into()).unwrap_or(false))
}

fn take_prf(credential: &mut Value) -> Option<[u8; 32]> {
    let results = credential
        .pointer_mut("/clientExtensionResults/prf")?
        .as_object_mut()?
        .remove("results")?;
    URL_SAFE_NO_PAD
        .decode(results.get("first")?.as_str()?)
        .ok()?
        .try_into()
        .ok()
}

fn get(target: &JsValue, key: &str) -> JsValue {
    Reflect::get(target, &key.into()).unwrap_or(JsValue::UNDEFINED)
}

fn set(target: &JsValue, key: &str, value: &JsValue) {
    let _ = Reflect::set(target, &key.into(), value);
}

fn object(entries: &[(&str, &JsValue)]) -> JsValue {
    let object: JsValue = Object::new().into();
    for (key, value) in entries {
        set(&object, key, value);
    }
    object
}

fn bytes(value: &[u8]) -> JsValue {
    Uint8Array::from(value).into()
}

fn decode_field(target: &JsValue, key: &str) {
    if let Some(value) = get(target, key)
        .as_string()
        .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok())
    {
        set(target, key, &bytes(&value));
    }
}

fn to_json(value: &JsValue) -> Value {
    if value.is_instance_of::<ArrayBuffer>() || value.is_instance_of::<Uint8Array>() {
        return URL_SAFE_NO_PAD
            .encode(Uint8Array::new(value).to_vec())
            .into();
    }
    if Array::is_array(value) {
        return Array::from(value)
            .iter()
            .map(|item| to_json(&item))
            .collect();
    }
    if value.is_object() {
        return Value::Object(
            Object::keys(value.unchecked_ref::<Object>())
                .iter()
                .filter_map(|key| key.as_string())
                .map(|key| {
                    let item = to_json(&get(value, &key));
                    (key, item)
                })
                .collect::<Map<_, _>>(),
        );
    }
    if let Some(value) = value.as_bool() {
        value.into()
    } else if let Some(value) = value.as_f64() {
        value.into()
    } else {
        value.as_string().map_or(Value::Null, Value::String)
    }
}

fn call(target: &JsValue, method: &str, argument: Option<&JsValue>) -> Result<JsValue, JsValue> {
    let function: Function = get(target, method).dyn_into()?;
    match argument {
        Some(argument) => function.call1(target, argument),
        None => function.call0(target),
    }
}

async fn ceremony(create: bool, public_key: &JsValue) -> Result<Value, Stop> {
    let extensions = match get(public_key, "extensions") {
        value if value.is_object() => value,
        _ => object(&[]),
    };
    let salt = object(&[("first", &bytes(PRF_SALT))]);
    set(&extensions, "prf", &object(&[("eval", &salt)]));
    set(public_key, "extensions", &extensions);
    let failed = |error: JsValue| match get(&error, "name").as_string().as_deref() {
        Some("NotAllowedError" | "AbortError") => Stop::Cancelled,
        Some("InvalidStateError") => {
            Stop::Failed("This device already has a passkey for your account.".into())
        }
        _ => Stop::Failed(
            "Your browser couldn't use a passkey. Try again, or use your password.".into(),
        ),
    };
    let window: JsValue = web_sys::window()
        .ok_or_else(|| Stop::Failed("Browser window is unavailable".into()))?
        .into();
    let credentials = get(&get(&window, "navigator"), "credentials");
    let method = if create { "create" } else { "get" };
    let request = object(&[("publicKey", public_key)]);
    let promise = call(&credentials, method, Some(&request)).map_err(failed)?;
    let credential = JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(failed)?;
    let response = get(&credential, "response");
    let mut fields = Map::new();
    for key in [
        "clientDataJSON",
        "attestationObject",
        "authenticatorData",
        "signature",
        "userHandle",
    ] {
        let value = get(&response, key);
        if value.is_object() {
            fields.insert(key.into(), to_json(&value));
        }
    }
    if let Ok(transports) = call(&response, "getTransports", None) {
        fields.insert("transports".into(), to_json(&transports));
    }
    let results = call(&credential, "getClientExtensionResults", None).map_err(failed)?;
    Ok(json!({
        "id": to_json(&get(&credential, "id")),
        "rawId": to_json(&get(&credential, "rawId")),
        "type": "public-key",
        "response": fields,
        "clientExtensionResults": to_json(&results),
    }))
}

fn public_key(options: &Value) -> Result<JsValue, Stop> {
    let value = JSON::parse(&options["publicKey"].to_string())
        .map_err(|_| Stop::Failed("Invalid server response".into()))?;
    decode_field(&value, "challenge");
    decode_field(&get(&value, "user"), "id");
    for list in ["excludeCredentials", "allowCredentials"] {
        let list = get(&value, list);
        if Array::is_array(&list) {
            for item in Array::from(&list).iter() {
                decode_field(&item, "id");
            }
        }
    }
    Ok(value)
}

async fn prf_after_creation(options: &Value, credential_id: &str) -> Option<[u8; 32]> {
    let id = URL_SAFE_NO_PAD.decode(credential_id).ok()?;
    let allowed = object(&[("type", &"public-key".into()), ("id", &bytes(&id))]);
    let request = object(&[
        ("challenge", &bytes(&crypto::random_key().ok()?)),
        ("rpId", &options["publicKey"]["rp"]["id"].as_str()?.into()),
        ("allowCredentials", &Array::of1(&allowed)),
        ("userVerification", &"required".into()),
    ]);
    take_prf(&mut ceremony(false, &request).await.ok()?)
}

fn input(selector: &str) -> Option<web_sys::HtmlInputElement> {
    document()
        .query_selector(selector)
        .ok()
        .flatten()?
        .dyn_into()
        .ok()
}

impl Driver {
    fn passkey_password(&self) -> Result<(PasswordRequest, String), String> {
        let password = input(".passkey-password")
            .map(|input| input.value())
            .unwrap_or_default();
        let email = self.0.borrow().auth_user.as_ref().map(|u| u.email.clone());
        match email {
            Some(email) if !password.is_empty() => {
                let secret = crypto::login_secret(&password, &email)?;
                Ok((PasswordRequest { password: secret }, email))
            }
            _ => Err("Enter your password first".into()),
        }
    }

    pub(crate) async fn load_passkeys(&self) {
        if api::link_token().is_none()
            && let Ok(passkeys) =
                api::json::<Vec<PasskeyResponse>, Value>("GET", "/api/auth/passkeys", None).await
        {
            self.0.borrow_mut().passkeys = passkeys;
        }
    }

    fn passkey_task(&self, task: impl Future<Output = Result<&'static str, Stop>> + 'static) {
        {
            let mut inner = self.0.borrow_mut();
            inner.passkey_busy = true;
            inner.passkey_message = None;
        }
        self.render();
        let this = self.clone();
        spawn_local(async move {
            let message = match task.await {
                Ok(done) => {
                    if let Some(input) = input(".passkey-password") {
                        input.set_value("");
                    }
                    Some(Ok(done.to_string()))
                }
                Err(Stop::Cancelled) => None,
                Err(Stop::Failed(message)) => Some(Err(message)),
            };
            this.load_passkeys().await;
            {
                let mut inner = this.0.borrow_mut();
                inner.passkey_busy = false;
                inner.passkey_message = message;
            }
            this.render();
        });
    }

    fn add_passkey(&self) {
        let this = self.clone();
        let form = self.passkey_password();
        let name = input(".passkey-name")
            .map(|input| input.value().trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "My passkey".into());
        self.passkey_task(async move {
            let (password, _) = form?;
            let started = api::json::<PasskeyCeremony, _>(
                "POST",
                "/api/auth/passkeys/register/start",
                Some(&password),
            )
            .await?;
            let mut credential = ceremony(true, &public_key(&started.options)?).await?;
            let id = credential["rawId"].as_str().unwrap_or_default().to_string();
            let enabled = credential["clientExtensionResults"]["prf"]["enabled"] == true;
            let mut prf = take_prf(&mut credential);
            if prf.is_none() && enabled {
                prf = prf_after_creation(&started.options, &id).await;
            }
            let (user, vault_key) = {
                let inner = this.0.borrow();
                (inner.auth_user.as_ref().map(|u| u.id), inner.account_vault_key)
            };
            let envelope = match (user, vault_key, prf) {
                (Some(user), Some(vault_key), Some(prf)) => Some(crypto::encrypt(
                    &crypto::derive_passkey_kek(&prf, user)?,
                    &vault_key,
                    &crypto::passkey_vault_aad(user, &id),
                )?),
                _ => None,
            };
            let unlocks = envelope.is_some();
            api::empty(
                "POST",
                "/api/auth/passkeys/register/finish",
                Some(&FinishPasskeyRequest {
                    ceremony_id: started.ceremony_id,
                    name,
                    credential,
                    envelope,
                }),
            )
            .await?;
            if let Some(input) = input(".passkey-name") {
                input.set_value("");
            }
            Ok(if unlocks {
                "Passkey added. It signs you in and unlocks your notes."
            } else {
                "Passkey added. It signs you in, but you'll still need your password to unlock your notes."
            })
        });
    }

    fn remove_passkey(&self, id: uuid::Uuid) {
        let form = self.passkey_password();
        self.passkey_task(async move {
            let (password, _) = form?;
            api::empty(
                "POST",
                &format!("/api/auth/passkeys/{id}/remove"),
                Some(&password),
            )
            .await?;
            Ok("Passkey removed. You can also delete it from your device's password manager.")
        });
    }

    fn sign_in_with_passkey(&self) {
        let Some(device_id) = self.0.borrow().device_id else {
            return;
        };
        self.begin_sign_in();
        {
            let mut inner = self.0.borrow_mut();
            inner.passkey_busy = true;
            inner.auth_error = None;
            inner.auth_notice = None;
        }
        self.render();
        let this = self.clone();
        spawn_local(async move {
            let result: Result<(PasskeyLoginResponse, Option<[u8; 32]>), Stop> = async {
                let started = api::json::<PasskeyCeremony, Value>(
                    "POST",
                    "/api/auth/passkeys/login/start",
                    None,
                )
                .await?;
                let mut credential = ceremony(false, &public_key(&started.options)?).await?;
                let prf = take_prf(&mut credential);
                let id = credential["rawId"].as_str().unwrap_or_default().to_string();
                this.0.borrow_mut().auth_phase = AuthPhase::Checking;
                this.render();
                let signed_in = api::json::<PasskeyLoginResponse, _>(
                    "POST",
                    "/api/auth/passkeys/login/finish",
                    Some(&PasskeyLoginRequest {
                        ceremony_id: started.ceremony_id,
                        credential,
                        device_id,
                        device_name: Some("Inkstone browser".into()),
                    }),
                )
                .await?;
                let user = signed_in.user.id;
                let vault_key = prf
                    .zip(signed_in.envelope.as_ref())
                    .and_then(|(prf, sealed)| {
                        crypto::decrypt(
                            &crypto::derive_passkey_kek(&prf, user).ok()?,
                            &sealed.ciphertext_b64,
                            &sealed.nonce_b64,
                            &crypto::passkey_vault_aad(user, &id),
                        )
                        .ok()?
                        .try_into()
                        .ok()
                    });
                Ok((signed_in, vault_key))
            }
            .await;
            this.0.borrow_mut().passkey_busy = false;
            match result {
                Ok((signed_in, vault_key)) => {
                    {
                        let mut inner = this.0.borrow_mut();
                        inner.account_vault_key = vault_key;
                        inner.locked_by_passkey = vault_key.is_none();
                    }
                    this.enter(signed_in.user, None, connect_query()).await;
                }
                Err(stop) => {
                    {
                        let mut inner = this.0.borrow_mut();
                        inner.auth_phase = AuthPhase::SignedOut;
                        if let Stop::Failed(message) = stop {
                            inner.auth_error = Some(message);
                        }
                    }
                    this.render();
                }
            }
        });
    }
}

pub(crate) fn sign_in_button(busy: Signal<bool>) -> impl IntoView {
    supported().then(|| {
        view! {
            <p class="auth-or">"or"</p>
            <button
                type="button"
                class="passkey-sign-in"
                disabled=move || busy.get()
                on:click=|_| driver().sign_in_with_passkey()
            >
                {svg("key", "icon")}
                {move || if busy.get() { "Waiting for your passkey…" } else { "Sign in with a passkey" }}
            </button>
        }
    })
}

pub(crate) fn settings_section(
    passkeys: Signal<Vec<PasskeyResponse>>,
    busy: Signal<bool>,
    message: Signal<Option<Result<String, String>>>,
) -> impl IntoView {
    (supported() && api::link_token().is_none()).then(|| {
        let day = |at: chrono::DateTime<chrono::Utc>| at.format("%-d %b %Y").to_string();
        view! {
            <section class="passkeys" aria-labelledby="passkeys-title">
                <h4 id="passkeys-title">"Passkeys"</h4>
                <p class="settings-description">
                    "Sign in with your fingerprint, face or screen lock instead of typing your password. Keep your password and recovery key: passkeys don't replace them."
                </p>
                {move || passkeys.get().into_iter().map(|passkey| {
                    let id = passkey.id;
                    let unlocks = if passkey.unlocks {
                        "Signs in and unlocks notes"
                    } else {
                        "Signs in, but doesn't unlock notes"
                    };
                    let used = passkey
                        .last_used_at
                        .map_or("not used yet".to_string(), |at| format!("last used {}", day(at)));
                    let label = format!("Remove {}", passkey.name);
                    view! {
                        <div class="settings-member-row passkey-row">
                            <span>
                                <strong>{passkey.name}</strong>
                                <small>{unlocks}</small>
                                <small>{format!("Added {} · {used}", day(passkey.created_at))}</small>
                            </span>
                            <button
                                class="settings-row-action"
                                aria-label=label
                                disabled=move || busy.get()
                                on:click=move |_| driver().remove_passkey(id)
                            >
                                "Remove"
                            </button>
                        </div>
                    }
                }).collect_view()}
                <label for="passkey-password">"Your password, to add or remove a passkey"</label>
                <input id="passkey-password" class="passkey-password" type="password" autocomplete="current-password" />
                <label for="passkey-name">"Name for a new passkey"</label>
                <input id="passkey-name" class="passkey-name" maxlength="100" autocomplete="off" placeholder="My passkey" />
                <button
                    class="settings-row-action passkey-add"
                    disabled=move || busy.get()
                    on:click=|_| driver().add_passkey()
                >
                    {svg("key", "icon")}
                    {move || if busy.get() { "Working…" } else { "Add a passkey" }}
                </button>
                {move || message.get().map(|message| match message {
                    Ok(text) => view! { <p class="settings-note" role="status">{text}</p> }.into_any(),
                    Err(text) => view! { <p class="settings-error" role="alert">{text}</p> }.into_any(),
                })}
            </section>
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prf_results_never_stay_in_the_request_body() {
        let secret = URL_SAFE_NO_PAD.encode([7; 32]);
        let mut credential = json!({
            "id": "abc",
            "clientExtensionResults": {
                "credProps": { "rk": true },
                "prf": { "enabled": true, "results": { "first": secret, "second": secret } },
            },
        });
        assert_eq!(take_prf(&mut credential), Some([7; 32]));
        assert!(!credential.to_string().contains(&secret));
        assert_eq!(
            credential["clientExtensionResults"]["prf"],
            json!({ "enabled": true })
        );
        assert_eq!(take_prf(&mut credential), None);

        let mut short =
            json!({ "clientExtensionResults": { "prf": { "results": { "first": "AAAA" } } } });
        assert_eq!(take_prf(&mut short), None);
        assert!(!short.to_string().contains("AAAA"));
    }
}
