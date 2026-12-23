CREATE TABLE passkeys (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    credential_id BYTEA NOT NULL UNIQUE,
    name TEXT NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    credential JSONB NOT NULL,
    envelope_ciphertext BYTEA CHECK (octet_length(envelope_ciphertext) = 48),
    envelope_nonce BYTEA CHECK (octet_length(envelope_nonce) = 12),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_used_at TIMESTAMPTZ,
    CHECK ((envelope_ciphertext IS NULL) = (envelope_nonce IS NULL))
);
CREATE INDEX passkeys_user_idx ON passkeys(user_id);

CREATE TABLE passkey_challenges (
    id UUID PRIMARY KEY,
    user_id UUID REFERENCES users(id) ON DELETE CASCADE,
    state JSONB NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL DEFAULT NOW() + INTERVAL '5 minutes'
);
