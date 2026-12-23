use crate::{
    AccountTokenFlow, AuthPhase, DriverInner, icons::svg, theme, ui::Ui,
    vaults::MAX_GUEST_NAME_CHARS,
};
use leptos::prelude::*;

#[derive(Clone, PartialEq)]
enum Screen {
    Unavailable(String),
    Guest {
        name: String,
        busy: bool,
    },
    Token {
        reset: bool,
    },
    Owner {
        busy: bool,
    },
    Checking,
    SignedOut {
        invite: bool,
        creating: bool,
        open: bool,
    },
    AwaitingKey,
    FirstVault,
    Unlock {
        envelope: bool,
        recovering: bool,
        passkey: bool,
    },
}

#[derive(Clone, PartialEq)]
pub(crate) struct Auth {
    screen: Screen,
    email: Option<String>,
    recovery: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    passkey_busy: bool,
}

pub(crate) fn snapshot(inner: &DriverInner) -> Option<Auth> {
    if inner.local_mode || inner.auth_phase == AuthPhase::Ready {
        return None;
    }
    let mut error = inner.auth_error.clone();
    let screen = if let Some(message) = &inner.public_view_error {
        Screen::Unavailable(message.clone())
    } else if let Some(join) = &inner.guest_join {
        error = join.error.clone();
        Screen::Guest {
            name: join.name.clone(),
            busy: join.busy,
        }
    } else if let Some(flow) = &inner.account_token_flow {
        Screen::Token {
            reset: matches!(flow, AccountTokenFlow::PasswordReset(_)),
        }
    } else if inner.owner_setup_token.is_some() {
        Screen::Owner {
            busy: inner.owner_setup_in_flight,
        }
    } else {
        match inner.auth_phase {
            AuthPhase::Checking => Screen::Checking,
            AuthPhase::SignedOut => Screen::SignedOut {
                invite: inner.pending_invite.is_some(),
                creating: inner.signup_mode != inner.pending_invite.is_some(),
                open: inner.open_signup,
            },
            AuthPhase::AwaitingKey => Screen::AwaitingKey,
            AuthPhase::ChooseFirstVault => Screen::FirstVault,
            _ => Screen::Unlock {
                envelope: inner.needs_key_envelope,
                recovering: inner.pending_password.is_some(),
                passkey: inner.locked_by_passkey,
            },
        }
    };
    Some(Auth {
        screen,
        email: inner.link_email.clone(),
        recovery: inner.recovery_key_display.clone(),
        error,
        notice: inner.auth_notice.clone(),
        passkey_busy: inner.passkey_busy,
    })
}

fn pick<T: PartialEq + Clone + Send + Sync + 'static>(
    ui: Ui,
    field: fn(&Auth) -> T,
) -> Memo<Option<T>> {
    Memo::new(move |_| ui.auth.with(|auth| auth.as_ref().map(field)))
}

fn input(
    class: &'static str,
    kind: &'static str,
    autocomplete: &'static str,
    label: &'static str,
) -> impl IntoView {
    view! { <input class=class type=kind autocomplete=autocomplete placeholder=label aria-label=label /> }
}

fn field(
    class: &'static str,
    label: &'static str,
    kind: &'static str,
    autocomplete: &'static str,
    help: &'static str,
    value: String,
) -> impl IntoView {
    let help_id = format!("{class}-help");
    view! {
        <div class="auth-field">
            <label for=class>{label}</label>
            <input
                id=class
                class=class
                type=kind
                autocomplete=autocomplete
                data-focus-key=class
                aria-describedby=(!help.is_empty()).then(|| help_id.clone())
                prop:value=value
            />
            {(!help.is_empty()).then(|| view! { <p id=help_id class="auth-help">{help}</p> })}
        </div>
    }
}

fn logout() -> impl IntoView {
    view! { <button class="logout-btn text-btn">"Sign out"</button> }
}

fn account_step(ui: Ui, step: impl IntoView) -> impl IntoView {
    let key = pick(ui, |auth| auth.recovery.is_some());
    view! {
        <div class="auth-step" hidden=move || key.get().unwrap_or(false)>
            <p class="onboarding-step">"Step 1 of 2 · Your account"</p>
            {step}
        </div>
    }
}

fn recovery_ceremony(ui: Ui, finish: &'static str, name_vault: bool) -> impl IntoView {
    let key = pick(ui, |auth| auth.recovery.clone());
    move || {
        key.get().flatten().map(|key| view! {
            <section class="recovery-ceremony" aria-labelledby="recovery-title">
                <p class="onboarding-step">"Step 2 of 2 · Recovery"</p>
                <h2 id="recovery-title">"Save your recovery key"</h2>
                <p class="auth-help">
                    "If you forget your password, this key is the only way back into your notes. Nobody can reset it for you, not even the server."
                </p>
                <textarea class="recovery-key-output" readonly rows="2" aria-label="Account recovery key" data-focus-key="recovery-key" prop:value=key></textarea>
                <div class="recovery-actions">
                    <button type="button" class="copy-recovery-key-btn secondary-btn">{svg("copy", "icon")}"Copy"</button>
                    <button type="button" class="download-recovery-key-btn secondary-btn">{svg("download", "icon")}"Download"</button>
                </div>
                <label class="recovery-check">
                    <input class="recovery-confirmation" type="checkbox" />
                    <span>"I saved my recovery key somewhere safe"</span>
                </label>
                {name_vault.then(|| view! {
                    <div class="auth-field">
                        <label for="first-vault-name">"Name your first vault"</label>
                        <input id="first-vault-name" class="first-vault-name" maxlength="200" autocomplete="off" placeholder="My vault" />
                        <p class="auth-help">"A vault holds notes, folders and people. You can add more later."</p>
                    </div>
                })}
                <button type="button" class=finish>"Finish setup"</button>
            </section>
        })
    }
}

fn email_value(ui: Ui) -> String {
    ui.auth
        .with_untracked(|auth| auth.as_ref().and_then(|auth| auth.email.clone()))
        .unwrap_or_default()
}

fn screen(ui: Ui, screen: Screen) -> AnyView {
    match screen {
        Screen::Unavailable(message) => {
            let home = web_sys::window()
                .and_then(|window| window.location().pathname().ok())
                .unwrap_or_else(|| "/".into());
            view! {
                <h2>"This link isn't available"</h2>
                <p class="auth-help">{message}</p>
                <a class="primary-btn link-home-btn" href=home>"Open Inkstone"</a>
            }
            .into_any()
        }
        Screen::Guest { name, .. } => {
            let busy = pick(ui, |auth| matches!(auth.screen, Screen::Guest { busy: true, .. }));
            let busy = move || busy.get().unwrap_or(false);
            view! {
                <h2>"Join as a guest"</h2>
                <p class="auth-help">
                    "You can edit this vault without an account. Pick a name so others know who wrote what."
                </p>
                <label for="guest-name">"Your name"</label>
                <input
                    id="guest-name"
                    class="guest-name"
                    type="text"
                    autocomplete="nickname"
                    maxlength=MAX_GUEST_NAME_CHARS
                    data-focus-key="guest-name"
                    prop:value=name
                />
                <div class="guest-join-actions">
                    <button type="button" class="primary-btn guest-join-btn" data-vault-action="guest-join" disabled=busy>
                        {move || if busy() { "Joining…" } else { "Join" }}
                    </button>
                    <button type="button" class="text-btn guest-view-btn" data-vault-action="guest-view" disabled=busy>
                        "Just read"
                    </button>
                </div>
                <p class="settings-note">"Your name is encrypted with the vault, so the server can't read it either."</p>
            }
            .into_any()
        }
        Screen::Token { reset } => view! {
            <h2>{if reset { "Reset your password" } else { "Verify email address" }}</h2>
            {reset.then(|| view! {
                <p class="settings-warning">
                    "Your notes are locked with your old password. After signing in with the new one, you'll need your recovery key to unlock them."
                </p>
                <input class="reset-email" type="email" autocomplete="email" placeholder="Email" aria-label="Email" prop:value=email_value(ui) />
                {input("reset-password", "password", "new-password", "New password")}
            })}
            <button class="account-token-btn">{if reset { "Reset password" } else { "Verify email" }}</button>
        }
        .into_any(),
        Screen::Owner { busy: true } => view! {
            <h2>"Create your account"</h2>
            <p class="auth-status loading-status" role="status">"Setting things up…"</p>
        }
        .into_any(),
        Screen::Owner { busy: false } => view! {
            <h2>"Set up your Inkstone"</h2>
            <p class="auth-subtitle">
                "You're the owner of this server. Your password also locks your notes; it never leaves this device."
            </p>
            {account_step(ui, view! {
                {field("owner-email", "Email", "email", "email", "", email_value(ui))}
                {field("owner-password", "Password", "password", "new-password", "At least 12 characters. A short sentence is easy to remember.", String::new())}
                {field("owner-password-confirmation", "Confirm password", "password", "new-password", "", String::new())}
                <button class="owner-setup-btn">"Continue"</button>
            })}
            {recovery_ceremony(ui, "owner-setup-btn onboarding-finish-btn", true)}
        }
        .into_any(),
        Screen::Checking => view! { <p class="auth-status" role="status">"Opening your notes…"</p> }.into_any(),
        Screen::SignedOut { invite, creating, open } => {
            let toggle = (invite || open).then(|| view! {
                <p class="auth-switch">
                    {if creating { "Already have an account?" } else { "New here?" }}
                    " "
                    <button type="button" class="auth-mode-btn text-btn">
                        {if creating { "Sign in" } else { "Create an account" }}
                    </button>
                </p>
            });
            let busy = pick(ui, |auth| auth.passkey_busy);
            let heading = match (invite, creating) {
                (true, _) => "Accept workspace invitation",
                (false, true) => "Create your account",
                (false, false) => "Welcome back",
            };
            let intro = match (invite, creating) {
                (true, true) => "Create an account with the email the invitation was sent to.",
                (true, false) => "Sign in with the email the invitation was sent to.",
                (false, true) => "Your password also locks your notes. It never leaves this device, so the server can't read them.",
                (false, false) => "Sign in to open your notes.",
            };
            let fields = view! {
                {field("auth-email", "Email", "email", "email", "", email_value(ui))}
                {field(
                    "auth-password",
                    "Password",
                    "password",
                    if creating { "new-password" } else { "current-password" },
                    if creating { "At least 12 characters. A short sentence is easy to remember." } else { "" },
                    String::new(),
                )}
                {creating.then(|| field("auth-password-confirmation", "Confirm password", "password", "new-password", "", String::new()))}
            };
            let body = if creating {
                account_step(ui, view! {
                    {fields}
                    <button class="auth-register-btn">{if invite { "Register and accept" } else { "Continue" }}</button>
                })
                .into_any()
            } else {
                view! {
                    {fields}
                    <button class="auth-login-btn">"Sign in"</button>
                    <button class="request-password-reset-btn text-btn">"Forgot your password?"</button>
                    {crate::passkeys::sign_in_button(Signal::derive(move || busy.get().unwrap_or(false)))}
                }
                .into_any()
            };
            view! {
                <h2>{heading}</h2>
                <p class=if invite { "invite-notice" } else { "auth-subtitle" }>{intro}</p>
                {body}
                {creating.then(|| recovery_ceremony(ui, "auth-register-btn onboarding-finish-btn", !invite))}
                {toggle}
            }
            .into_any()
        }
        Screen::FirstVault => view! {
            <h2>"Set up your first vault"</h2>
            <p class="auth-help">"You can make more vaults later, each with its own choice."</p>
            {crate::vaults::protection_choices(|| None, true, "first-vault")}
        }
        .into_any(),
        Screen::AwaitingKey => view! {
            <h2>"You're almost in"</h2>
            <p class="invite-notice" role="status">"The vault owner needs to approve this device. Keep this page open and your notes appear as soon as they do."</p>
            {logout()}
        }
        .into_any(),
        Screen::Unlock { envelope, recovering, passkey } => view! {
            <h2>{if passkey {
                "Signed in. Your notes are still locked."
            } else if envelope {
                "Finish securing this workspace"
            } else {
                "Unlock your notes"
            }}</h2>
            <p class="auth-subtitle">
                {if passkey && !recovering {
                    "This passkey signs you in but can't unlock your notes here. Nothing is lost. Enter your password. If you reset your password, use your recovery key below."
                } else if recovering {
                    "Your password changed since your notes were locked. Enter your recovery key to unlock them."
                } else {
                    "Enter your password to unlock your notes on this device."
                }}
            </p>
            {(!recovering).then(|| view! {
                {input("unlock-password", "password", "current-password", "Password")}
                <button class="unlock-btn">"Unlock"</button>
            })}
            {logout()}
            <section class="recovery-unlock">
                <h3>{if recovering { "Recovery key" } else { "Reset your password? Use your recovery key" }}</h3>
                {input("recovery-key-input", "password", "off", "Recovery key")}
                {(!recovering).then(|| input("recovery-password", "password", "current-password", "Your current password"))}
                <button class=if recovering { "recover-account-btn" } else { "recover-account-btn secondary-btn" }>
                    "Unlock with recovery key"
                </button>
            </section>
        }
        .into_any(),
    }
}

pub(crate) fn view(ui: Ui) -> impl IntoView {
    let shape = Memo::new(move |_| {
        ui.auth.with(|auth| {
            auth.as_ref().map(|auth| match &auth.screen {
                Screen::Guest { .. } => Screen::Guest {
                    name: String::new(),
                    busy: false,
                },
                other => other.clone(),
            })
        })
    });
    let error = pick(ui, |auth| auth.error.clone());
    let notice = pick(ui, |auth| auth.notice.clone());
    move || {
        shape.get()?;
        let current = ui
            .auth
            .with_untracked(|auth| auth.as_ref().map(|auth| auth.screen.clone()))?;
        Some(view! {
            <main class="auth-shell">
                <section class="auth-card">
                    <header class="auth-brand">
                        <span class="brand-mark">{svg("mark", "icon")}</span>
                        <h1>"Inkstone"</h1>
                    </header>
                    <p class="auth-tagline">"Notes, ink and ideas on one page."</p>
                    {screen(ui, current)}
                    {move || error.get().flatten().map(|text| view! { <p class="auth-error" role="alert">{text}</p> })}
                    {move || notice.get().flatten().map(|text| view! { <p class="auth-status" role="status">{text}</p> })}
                    <footer class="auth-footer">
                        <span class="theme-control-label">"Appearance"</span>
                        {theme::control("theme-control auth-theme-control")}
                    </footer>
                </section>
            </main>
        })
    }
}
