# Flow audit

Walked end to end against a real server (Postgres, Caddy, `DEV_AUTH=true`,
`EMAIL_OPTIONAL=true`) with `tests/e2e/ux-flow.spec.js`: owner setup, recovery
key, first vault, first note, invite, accept invite on a phone, owner approval,
fresh device sign-in, phone use, settings, dark theme. Screens are in
`screens/before-*.png` and `screens/after-*.png`.

Ranked by how badly each one blocks a new person from getting value.

| # | Friction | Severity | Status |
|---|----------|----------|--------|
| 1 | First load shows an empty fake workspace ("Local knowledge workspace", status "Closed"); the sign-in or owner form sits below the fold. Root cause: `.app-container { display: flex }` beats the `hidden` attribute. | Blocker | Fixed: global `[hidden] { display: none !important }` |
| 2 | No way to join without an invitation. A hosted instance cannot take sign-ups. | Blocker | Fixed: `INKSTONE_SIGNUP=open` + `/api/auth/signup` + "Create an account" screen |
| 3 | Clicking register without an invite left the screen stuck on "Checking". | Blocker | Fixed: routes to `/api/auth/signup` or explains the instance is invite-only |
| 4 | Recovery key step arrives as a red error ("Save your recovery key…") under the still-visible account fields; no download. | High | Fixed: step 2 of 2 screen with copy, download, a tick box, and step 1 hidden |
| 5 | First vault is silently called "My vault" and opens to "Nothing here yet". | High | Fixed: vault is named during setup; a "Start here" note teaches typing, ink, links and split panes |
| 6 | Auth card overflows sideways at 390px (theme control too wide). | High | Fixed: card `min-width: 0`, theme control wraps/scrolls |
| 7 | Invite screen offers "Sign in" as the primary action and "Register and accept" second, so new invitees pick the wrong one. | Medium | Fixed: invite opens in create mode; "Already have an account? Sign in" switches |
| 8 | One document at a time; no tabs, no side by side. | Medium | Fixed: tabs + split panes, remembered per vault |
| 9 | New note shows "Untitled note" while the file is `Ideas.md`. | Medium | Fixed: an empty title shows the file name; "New note" picks a free `Untitled N.md` and opens it |
| 10 | Guest waits for manual approval and is told to reload. | Medium | Open: needs a push or poll for approval (server work) |
| 11 | Inviting is buried in Settings > Sharing, below the public-link explainer. | Medium | Open: wants a Share button in the page header |
| 12 | Empty search says only "No matching notes". | Low | Fixed: echoes the query and suggests fewer words |
| 13 | Sidebar footer shows "Closed / No document connected" on Home. | Low | Open: jargon, should be hidden when nothing is open |
| 14 | Settings dialog mixes account and vault concerns under "Vault Settings". | Low | Open |
| 15 | Ink dock floats mid-page on wide screens. | Low | Partly: it now centres on its pane |

Things that worked: signing in on a fresh device keeps the vault unlocked once the
recovery key or approval is in place; the phone layout of a note is usable.
