# Connectors

Inkstone is an MCP server at `<PUBLIC_BASE_URL>/mcp`, for example
`https://notes.life2harsh.xyz/mcp`. AI apps can read, write and annotate notes in
[connected vaults](connected-vaults.md). Private vaults are never visible: the server has no
key for them.

The server needs `INKSTONE_MASTER_KEY` or `INKSTONE_DATA_DIR`, and you need at least one
connected vault. `PUBLIC_BASE_URL` must be the public HTTPS origin, because it is the OAuth
issuer and the token audience.

## Connecting

Menu names in these apps change often. They were checked against vendor documentation in
December 2026.

### claude.ai

1. Customize > Connectors (<https://claude.ai/customize/connectors>).
2. Add > Add custom connector, then enter the `/mcp` URL.
3. Keep the detected OAuth settings (Claude's published identity, CIMD).
4. Connect, sign in to Inkstone, choose vaults and Allow.

If you are signed out, Continue opens Inkstone's own sign-in and then returns to the Allow
page. Someone who creates a new account there has to press Connect again afterwards.

On Team and Enterprise plans an Owner adds the connector first.

### ChatGPT

1. Enable developer mode if your plan or workspace requires it.
2. Open <https://chatgpt.com/plugins>, press `+`, choose Add custom MCP server.
3. Enter the `/mcp` URL, choose OAuth, leave the client credentials empty, pick CIMD if asked.
4. Create it as a plugin, install it, then sign in to Inkstone and Allow.

### Claude Code

```sh
claude mcp add --transport http inkstone https://notes.life2harsh.xyz/mcp
```

Run `/mcp` inside Claude Code and authenticate. To skip OAuth for one vault, use an app token:

```sh
claude mcp add --transport http inkstone https://notes.life2harsh.xyz/mcp \
  --header "Authorization: Bearer $INKSTONE_TOKEN"
```

### OpenAI Responses API

The API does not run a sign-in for you, so pass a token in `authorization` on every request:
an app token, or an OAuth access token (which expires after one hour).

```json
{
  "model": "<model>",
  "input": "What are my open tasks?",
  "tools": [{
    "type": "mcp",
    "server_label": "inkstone",
    "server_url": "https://notes.life2harsh.xyz/mcp",
    "authorization": "<token>",
    "require_approval": "always"
  }]
}
```

### App tokens

`POST /api/workspaces/{id}/token` from a signed-in session returns an `ink_` token for one
connected vault. It does not expire, gives read and write access as the member who made it,
and works on `/mcp` and `/api/notes*`.

## Tools

| Tool | Scope | Notes |
| --- | --- | --- |
| `search`, `fetch` | `notes:read` | The shapes ChatGPT expects. Long notes page with `metadata.next_offset`. |
| `list_vaults`, `list_notes`, `get_backlinks`, `list_open_tasks`, `list_annotations` | `notes:read` | Paged with `next_cursor`. |
| `create_note`, `append_to_note`, `daily_note` | `notes:write` | `daily_note` uses `Daily/YYYY-MM-DD.md`, UTC unless a date is given. |
| `edit_note` | `notes:write` | Replaces one unique exact string. |
| `annotate`, `comment`, `reply_to_comment` | `notes:write` | Anchored to quoted text. |
| `remove_annotation` | `notes:write` | Only what the same app made. |

There is no tool that deletes notes. Note URLs are `<base>/#note=<doc>&vault=<vault>`; the
web app does not open these links yet.

Both the 2026-07-28 protocol (`server/discover`) and the `initialize` protocols work. The
endpoint is stateless, answers with JSON, returns 405 to `GET` and `DELETE` and 403 to a
foreign `Origin`.

## Security model

- Access is limited to vaults that are connected, that you are a member of, and that you
  ticked for this app. Membership and protection are checked on every call. Writing also
  needs an owner, admin or editor role and the `notes:write` scope.
- OAuth 2.1 with PKCE `S256` and public clients only. There is no dynamic registration: a
  client is an HTTPS URL to its Client ID Metadata Document. The server fetches it only from
  public addresses (checked after DNS resolution and pinned), without redirects or proxies,
  with a 5 second and 32 KiB limit, and requires `client_id` to equal the URL.
- Redirect URIs match exactly. Only the port of a loopback `http` address may differ.
- Codes last 2 minutes and work once. Access tokens last 1 hour, refresh tokens 60 days and
  rotate. Reusing a code or a refresh token revokes the whole grant. Only SHA-256 hashes are
  stored. Tokens are bound to the `/mcp` resource and are refused by every `/api` route.
- The consent page has no script, cannot be framed and checks a CSRF cookie and `Origin`. It
  shows the host that identifies the app and the host you are sent back to. The app's name is
  chosen by the app, so trust the hosts, not the name.
- The connect pages never ask for a password. Sign-in happens in the web app, which sends only
  the derived login secret, so the password that unlocks private vaults stays in the browser.
- Settings > Connected apps shows each app, its vaults and last use, and disconnects it.
- A password reset revokes all connected apps. `GET /api/connected-apps` lists them and
  `DELETE /api/connected-apps/{id}` revokes one; `POST /oauth/revoke` is RFC 7009.
- Note text is untrusted input to the model. A note can contain instructions aimed at the AI,
  so connect only apps you trust with write access, or tick Read only.

### Sign-in limits

Sign-in is limited to 10 tries a minute per address and email. After 5 failures for one
account, tries from unknown devices are delayed 1, 2, 4 ... seconds, at most 15 minutes.
Refused tries do not extend the delay. A device that has signed in before is not delayed, so
an attacker cannot lock you out of your own devices. Device ids are visible to members of
shared vaults, who could skip the account delay but not the per-address limit.

### Client addresses

The server believes only `X-Real-IP`, which Caddy sets from `{client_ip}`. Caddy trusts
`X-Forwarded-For` only from private addresses, reading it from the right. This assumes the
host proxy in front of the web container appends to `X-Forwarded-For`. If it does not, all
visitors share one address. If Cloudflare is ever put in front, add its ranges to
`trusted_proxies`.

## Attribution

Comments and marks made through MCP carry `author` such as `Claude, for harsh` and an
`author_id` that stands for that app and user, never the user's own id. Created notes get the
document metadata keys `author` and `author_id`. Text added or changed by `append_to_note`
and `edit_note` is not attributed inside the document; only the sending device
(`Connected app: <name>`) records it.

## Document format for annotations

`InkstoneDocument.marks` maps a UUID to a mark. It is omitted when empty.

```json
{
  "start": { "version": 1, "target": { "kind": "markdown", "block_id": "<uuid>" }, "sticky_index_v1": [1, 2, 3] },
  "end":   { "version": 1, "target": { "kind": "markdown", "block_id": "<uuid>" }, "sticky_index_v1": [1, 2, 3] },
  "style": "highlight",
  "color": "yellow",
  "author_id": "<uuid, optional>",
  "author": "Claude, for harsh",
  "created_at_ms": 1797963631000
}
```

`style` is `highlight`, `underline`, `circle`, `strike` or `comment`. The tools write the
colours `yellow`, `green`, `blue`, `pink`, `red` and `purple`.

Ops inside a `DocumentUpdate` with `version: 2`:

```json
{ "type": "add_mark", "mark_id": "<uuid>", "mark": { } }
{ "type": "remove_mark", "mark_id": "<uuid>" }
```

A `comment` mark has the same id as its comment and records the range the comment is about;
the comment itself is an ordinary `add_comment` with a text anchor at the start of that
range. `delete_comment` also removes the mark.

To draw a mark, resolve both positions with
`CollaborativeTextState::range(document, &mark.start, &mark.end)`. It returns UTF-16 offsets
in the block's Markdown source, or `None` when the text is gone, in which case draw nothing.
The offsets follow edits and reflow; map them to rendered text at layout time. The range may
include Markdown syntax. Call `seed_targets` after loading or changing block structure.

## Rollout: older clients

A client built before marks cannot decode `add_mark` or `remove_mark`:

- an open tab rejects the live update with a sync error and stops applying updates;
- opening a note whose unapplied tail holds such an op fails;
- it ignores `marks` inside a snapshot, so a snapshot it uploads later drops all marks.

Ship the new web and app builds, and make old ones reload, before annotations are used.
