ALTER TABLE workspaces ADD COLUMN protection TEXT NOT NULL DEFAULT 'private'
    CHECK (protection IN ('private', 'connected'));

CREATE TABLE server_workspace_keys (
    workspace_id UUID PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
    ciphertext BYTEA NOT NULL CHECK (octet_length(ciphertext) = 48),
    nonce BYTEA NOT NULL CHECK (octet_length(nonce) = 12),
    key_version INTEGER NOT NULL CHECK (key_version > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
