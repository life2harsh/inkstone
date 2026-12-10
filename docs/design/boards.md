# Boards and free-positioned page items

A board is an unbounded canvas. A note page is the same canvas, bounded to the
page column. Both use one item primitive, one set of document ops and one web
view (`CanvasView`). Nothing about boards lives outside the normal document:
they sync, encrypt and work offline exactly like notes.

## Data model

`InkstoneDocument.items: BTreeMap<ItemId, CanvasItem>` (`inkstone-core/src/canvas.rs`).

```
CanvasItem { kind, x, y, w, h, z, text, color, link, ends }
kind  = sticky | text | rect | ellipse | diamond | connector | note | image
color = "r,g,b" (empty = kind default)
link  = workspace path for note cards and images/PDFs
ends  = (from, to) item ids, connectors only
```

A board is a document whose `metadata["kind"] == "board"`. The file stays a
`.md` path, so explorer, sync, search, recent lists and encryption need no new
plumbing. The portable Markdown export appends item text sorted top-to-bottom,
so a board still exports something readable. Ink on a board is the normal
page ink layer (`doc.ink`), drawn in board world coordinates.

Items are absent from serialized documents that have none
(`skip_serializing_if`), so existing documents and snapshots are unchanged.

## Ops

| Op | Semantics |
| --- | --- |
| `PutItems { items }` | Insert or replace whole items. Connector ends must exist (in the batch or the doc) and must not be connectors. |
| `PatchItems { patches }` | Field-level update (`x y w h z text color`). Missing items are skipped. |
| `DeleteItems { ids }` | Removes items and every connector attached to them. Idempotent. |
| `SetMetadata { key, value }` | Sets or clears one metadata key. Marks a board. |

All four travel in v2 envelopes. Local `apply_update` is strict and rejects
invalid intents. `sequenced_replay` is lenient: anything that no longer
applies (a patch to a deleted item, a connector to a deleted endpoint) is
skipped and reported as `Adjusted`, so every replica converges on the server
order.

Merge behaviour, with tests in `canvas.rs`:

- concurrent patches to different fields of one item both survive;
- the same field is last-sequenced-writer-wins, identically on every replica;
- delete beats a concurrent edit in either order;
- a connector created against a concurrently deleted item is dropped;
- invalid items (non-finite, oversized, connector without ends) are rejected
  locally and skipped on replay.

Undo/redo is per view and uses `canvas::invert(doc, op)`, which returns the
ops that restore the state before `op` (including connectors removed by a
cascading delete). Undo emits ordinary ops, so it syncs and merges like any
edit.

## Rendering

`crates/inkstone-web/src/canvas.rs` mounts into any element marked
`data-canvas-host="board" | "page"` with a `data-doc-id`. The driver scans for
hosts after each render (`sync_canvases`), mounts views for new hosts, drops
views whose host is gone, and syncs the rest. Views never look outside their
host, give their Stonepen canvas a per-instance id and hold only a weak link
back to their listeners, so several can run side by side in panes. The
`page_morph` diff keeps a host untouched across renders because its rendered
placeholder never changes.

Layers inside a host:

1. The background is a CSS dot grid driven by camera custom properties.
2. `canvas-world` is one div transformed by `translate(px, py) scale(z)`.
   Panning and zooming change one transform and never touch items.
3. An SVG in world coordinates draws connectors (with edge-clipping for
   rect/ellipse/diamond), the connect preview, the marquee and snap guides.
4. Items are absolutely positioned DOM nodes keyed by id. Each keeps a
   signature hash, so a repaint only rewrites nodes that changed.
5. On boards, a Stonepen canvas sits above the world, and the camera goes to
   `set_view`.

Only items inside the viewport plus a 25% margin get DOM nodes on boards
(selected and edited items always do), and connectors outside the viewport are
skipped. Pan and zoom cost one transform change plus a cull pass over the item
map, so 500+ items stay smooth.

### Why DOM items over a single canvas

- Text editing, markdown rendering (`markdown_render`), images and PDF pages
  (`hydrate_markdown_assets`) are reused as is. A canvas renderer would need
  its own text layout, editing, selection and IME support.
- Items stay accessible and selectable by tests (`.canvas-sticky`,
  `.canvas-link`).
- Compositor transforms make pan and zoom as cheap as a canvas redraw, and
  culling bounds the node count.
- Freehand ink already has a fast canvas renderer (Stonepen), so ink stays on
  canvas and is not duplicated.

The cost is DOM weight at very high item counts on screen at once (thousands
visible while zoomed far out). If that becomes real, the fix is drawing
far-zoomed items as SVG rects, not a rewrite.

## Pages

A page renders a `page-canvas` host covering the page surface. It is
`pointer-events: none` except on its items, and except when a creation tool is
active, so typing and page ink keep working everywhere else. Item coordinates
are page CSS pixels. The page grows to fit the lowest item. Page items share
the board ops, undo and keyboard shortcuts.

## Toolbar

The bottom ink dock is the single toolbar: select/type, pen, highlighter,
eraser, lasso, comment (pages), sticky, text, rectangle, ellipse, diamond,
connector (boards), insert note/image, the colour/size panel, undo/redo,
delete and zoom-to-fit (boards). On pages the canvas tools sit behind one
"Add" button that opens a tray, which keeps the page dock narrow. Picking a
colour recolours the current selection.

Board shortcuts: `v n t r o d l p` pick tools, Delete removes, Ctrl+Z/Y,
Ctrl+D duplicates, Ctrl+A selects all, arrows nudge (Shift ×10), Enter edits,
Shift+1 fits, Space+drag or middle-drag pans, Ctrl+wheel or pinch zooms,
Shift+drag on empty space draws a marquee.

## Limits

- Text inside an item is field last-writer-wins, not character-merged.
  Two people typing in the same sticky at once keep the later edit.
- Item undo is separate from page text and ink undo.
- Page views still assume one page per window: the page ink canvas id and
  page zoom are global. Board views are fully per-instance.
