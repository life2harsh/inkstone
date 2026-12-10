# Connected vaults

Every vault picks a protection mode when it is created. The mode cannot be changed later.

| Mode | Who can read the notes |
| --- | --- |
| `private` (default) | Only the member devices. The server stores ciphertext and never sees a key. |
| `connected` | The member devices, plus the server. |

## How it works

There is one encryption pipeline. In both modes the browser encrypts every note, snapshot,
title, path, asset and presence update with the vault's random 32-byte workspace key,
exactly as before. Each member still receives that key wrapped by their account vault key
or sealed to their device.

A connected vault adds one thing: when the vault is created, the browser sends the raw
workspace key to the server over TLS (`CreateWorkspaceRequest.workspace_key_b64`). The
server checks that the key opens the vault's encrypted metadata, wraps the key with its
master key (ChaCha20-Poly1305, AAD `inkstone:v1:server-workspace-key:{workspace_id}`) and
stores the envelope in `server_workspace_keys`. Server code can then open the vault through
`connected::workspace_key` and render a note to Markdown with `connected::doc_markdown`,
which decrypts the latest snapshot and the updates after it and replays them with the same
`inkstone-core` code the browser uses. This is the base for connectors, AI agents and
server search.

Private vaults have no row in `server_workspace_keys`, so the server has nothing to open.

## Server master key

- `INKSTONE_MASTER_KEY`: 32 bytes, base64. Takes precedence.
- Otherwise, if `INKSTONE_DATA_DIR` is set, the server reads `master.key` from it, or
  creates one (mode 0600) on first start. Meant for self-hosting.
- With neither, connected vaults are disabled: the server rejects `protection: connected`
  and `/api/auth/me` reports `connected_vaults: false`, so the UI disables the choice.

Losing the master key makes the server-held copies useless but loses no notes: members
still hold their own keys. Anyone who gets both the database and the master key can read
every connected vault.

## Threat tradeoff

Private keeps the original promise: a full server compromise exposes only metadata such as
sizes and timing. The cost is that only member devices can search or process the notes, and
a lost password plus a lost recovery key means the notes are gone.

Connected trades that promise for server-side features. Whoever runs the server (or
breaks into it while it runs) can read connected vaults. Use it only on a server you trust.

## Local device storage

- The remembered unlock (`REMEMBERED_VAULT_KEY`) is sealed with a non-extractable AES-GCM
  WebCrypto key kept in IndexedDB, so the raw account vault key is never stored on disk.
  Copying the IndexedDB files to another browser does not copy a usable key. Script running
  in the page can still use the key while it runs.
- Files in the local `files` store (Markdown mirrors, manifest, assets) of a server vault are
  encrypted with the workspace key (AAD `inkstone:v1:local-file:{workspace_id}`) and
  prefixed with `IKF1`. Older plaintext entries are still readable and get encrypted on
  their next write. Local-only mode has no key and stays plaintext.
- Document records in `inkstone_local_db/documents` (confirmed state, pending updates, text
  snapshots) are stored as `IKF1` bytes sealed with the workspace key under AAD
  `inkstone:v1:local-record:{workspace_id}/{doc_id}`. Values in the scoped `metadata` store
  (recent notes, asset and folder ids, ownership, path envelopes) use the files AAD. Old
  string values are read as plaintext and sealed on their next write. A record of a vault
  whose key is not active is neither read nor written.
- Still plaintext: IndexedDB keys, which include note and folder paths in the `files`,
  `folders`, `doc_map` and `metadata` stores. The search index lives only in memory.
