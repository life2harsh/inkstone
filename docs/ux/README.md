# UX notes

- `flow-audit.md`: the first-run walk-through and its friction points, ranked.
- `screens/`: `before-*` is the flow at `b08a346`, `after-*` is this branch.
  Numbers match the steps in `tests/e2e/ux-flow.spec.js`.

## Regenerating the screens

The walk needs a fresh server (empty database) and an owner setup link:

```bash
INKSTONE_SIGNUP=open inkstone-server owner-setup issue --email owner@example.test
UX_PHASE=after INKSTONE_UX_SETUP_URL='<link>' PLAYWRIGHT_BASE_URL=http://127.0.0.1:8302 \
  npx playwright test tests/e2e/ux-flow.spec.js --project=chromium-desktop
```

Without `INKSTONE_UX_SETUP_URL` the spec is skipped, so it never runs in the main
suite. The sign-up steps (19 to 21) only run when the server allows open signup.

## Joining

`INKSTONE_SIGNUP=invite` (default): people join through an invitation link and
land on "Accept workspace invitation" in create mode. `INKSTONE_SIGNUP=open`:
the sign-in screen also offers "New here? Create an account". Both paths are
two steps: account, then recovery key (copy or download, tick to confirm) with
the first vault's name. The first vault opens on a "Start here" note.

## Panes

Tabs sit on top of every pane. The split button (or dragging a tab onto the
left or right half of a pane) opens a second pane; dropping in the middle moves
the tab. Dividers resize, a double click evens them out. Layout, sizes, zoom and
scroll are kept per vault in `localStorage` (`inkstone-panes:<vault>`). At 760px
and below every tab from every pane shares one strip and one pane is shown.

Only the focused pane is live: the single document view moves into it, and the
others show a snapshot of their last frame until clicked. This keeps the
document driver and every global selector unchanged, and works for any document
kind. The trade-off: an unfocused pane does not show remote edits until it is
focused again, and two panes cannot be typed into at the same time.
