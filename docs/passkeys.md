# Passkeys

Settings → Password and recovery → Passkeys adds, lists and removes them. "Sign in with a passkey" on the sign-in screen needs no email or password.

## How it works

- WebAuthn with `webauthn-rs`: discoverable credential, user verification required. The RP ID and origin come from `PUBLIC_BASE_URL`.
- Challenges live in `passkey_challenges`, are used once and expire after 5 minutes. Start and finish requests are rate limited.
- Adding and removing need the password again. The browser sends the same login secret as sign-in, never the password.
- If the authenticator supports the PRF extension, the browser wraps the account vault key with `HKDF-SHA256(PRF output)`, with the user id and credential id as authenticated data. The wrapped key is stored on the passkey's row. The PRF output is removed from the request before it is sent.
- Without PRF the passkey only signs in. The notes are unlocked with the password, or, after a password reset, with the recovery key and the new password.
- Removing a passkey deletes its wrapped key. Password and recovery key always remain.

## Password changes and resets

Neither replaces the vault key, so passkeys keep unlocking notes. A password reset signs out every session but keeps passkeys, because a passkey may be the only thing left that unlocks the notes. After a reset made because someone else had access, remove any passkey you don't recognise.

## Limits

- `PUBLIC_BASE_URL` must be a domain name or `localhost`, not an IP address. Changing the domain makes existing passkeys unusable.
- 20 passkeys per account.
- The buttons are hidden where the browser has no `PublicKeyCredential`, as in an Android WebView that has not enabled WebAuthn.
- Guests and public links can't use passkeys.
- A removed passkey stays in the device's password manager until deleted there; signing in with it fails.
- Behind a proxy that doesn't set `X-Real-IP`, all visitors share one sign-in rate limit.

## Testing

- `cargo test -p inkstone-web -- passkey prf` covers key binding and PRF stripping.
- `cargo test -p inkstone-server --test passkeys` covers the password check, challenge reuse and expiry, and the rate limit. It empties the database in `TEST_DATABASE_URL`.
- End to end, open the app on `http://localhost` (not `127.0.0.1`) and use Chrome DevTools → WebAuthn → virtual authenticator: CTAP2, resident keys and user verification on. Try it with PRF on and off.
