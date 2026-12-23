use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use inkstone_core::canvas::invert;
use inkstone_core::doc_ops::{DocumentOp, DocumentUpdate, sequenced_replay};
use inkstone_core::document::InkstoneDocument;
use inkstone_core::{BlockId, CanvasItem, ItemId, ItemKind, ItemPatch, UpdateId};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::page_export::escape_html;
use crate::page_surface::InkLayer;

pub(crate) const TOOLS: [(&str, &str, &str); 7] = [
    ("sticky", "sticky", "Sticky note"),
    ("textbox", "type", "Text"),
    ("rect", "square", "Rectangle"),
    ("ellipse", "circle", "Ellipse"),
    ("diamond", "diamond", "Diamond"),
    ("connector", "connector", "Arrow"),
    ("insert", "image", "Insert note or image"),
];
const STICKY: &str = "250,204,21";
const SNAP_PX: f64 = 6.0;
const MIN_SIZE: f32 = 24.0;

thread_local! {
    static NEXT_ID: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn is_canvas_tool(tool: &str) -> bool {
    tool == "select" || TOOLS.iter().any(|(name, _, _)| *name == tool)
}

pub(crate) enum Effect {
    Op(DocumentOp),
    Ink(inkstone_core::PageInkUpdate),
    Tool(String),
    Open(String),
    Painted,
}

pub(crate) trait CanvasHost {
    fn canvas_effects(&self, effects: Vec<Effect>);
    fn note_card(&self, path: &str) -> (String, String);
    fn insertable_paths(&self) -> Vec<String>;
}

enum Step {
    Ops(Vec<DocumentOp>),
    Ink,
}

enum Gesture {
    Pan(f64, f64),
    Move {
        origin: (f64, f64),
        start: BTreeMap<ItemId, (f32, f32)>,
        moved: bool,
    },
    Resize {
        id: ItemId,
        corner: (f32, f32),
        origin: (f64, f64),
        start: CanvasItem,
    },
    Rotate {
        id: ItemId,
        center: (f64, f64),
        from: f64,
        rot: f32,
    },
    End {
        id: ItemId,
        tail: bool,
    },
    Marquee((f64, f64), (f64, f64)),
    Connect(Option<ItemId>, (f64, f64), (f64, f64)),
    Place((f64, f64), (f64, f64), (f64, f64)),
    Pinch(f64, (f64, f64)),
    Ink(i32),
}

pub struct CanvasView {
    host: web_sys::HtmlElement,
    world: web_sys::HtmlElement,
    links: web_sys::Element,
    board: bool,
    uid: u32,
    owner: Rc<dyn CanvasHost>,
    shadow: InkstoneDocument,
    preview: BTreeMap<ItemId, ItemPatch>,
    nodes: HashMap<ItemId, (web_sys::HtmlElement, u64)>,
    links_sig: u64,
    cam: (f64, f64, f64),
    placed: bool,
    selected: BTreeSet<ItemId>,
    tool: String,
    color: (u8, u8, u8),
    editable: bool,
    gesture: Option<Gesture>,
    editing: Option<ItemId>,
    picking: Option<(f64, f64)>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    touches: HashMap<i32, (f64, f64)>,
    space: bool,
    guides: Vec<(bool, f64)>,
    ink: Option<((i32, i32), InkLayer)>,
}

fn element(document: &web_sys::Document, tag: &str, class: &str) -> web_sys::HtmlElement {
    let element: web_sys::HtmlElement = document.create_element(tag).unwrap().unchecked_into();
    element.set_class_name(class);
    element
}

fn item_id(element: &web_sys::Element) -> Option<ItemId> {
    element
        .closest("[data-item-id]")
        .ok()
        .flatten()?
        .get_attribute("data-item-id")
        .and_then(|value| uuid::Uuid::parse_str(&value).ok())
        .map(ItemId)
}

fn target(event: &web_sys::Event) -> Option<web_sys::Element> {
    event.target()?.dyn_into().ok()
}

fn inside(element: &web_sys::Element, selector: &str) -> bool {
    element.closest(selector).ok().flatten().is_some()
}

fn kind_name(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Sticky => "sticky",
        ItemKind::Text => "textbox",
        ItemKind::Rect => "rect",
        ItemKind::Ellipse => "ellipse",
        ItemKind::Diamond => "diamond",
        ItemKind::Connector => "connector",
        ItemKind::Note => "note",
        ItemKind::Image => "image",
        ItemKind::Arrow => "arrow",
    }
}

fn tool_kind(tool: &str) -> Option<(ItemKind, f32, f32)> {
    Some(match tool {
        "sticky" => (ItemKind::Sticky, 200.0, 200.0),
        "textbox" => (ItemKind::Text, 280.0, 40.0),
        "rect" => (ItemKind::Rect, 180.0, 120.0),
        "ellipse" => (ItemKind::Ellipse, 180.0, 120.0),
        "diamond" => (ItemKind::Diamond, 160.0, 160.0),
        _ => return None,
    })
}

fn texty(kind: ItemKind) -> bool {
    !matches!(kind, ItemKind::Connector | ItemKind::Note | ItemKind::Image)
}

fn center(item: &CanvasItem) -> (f64, f64) {
    (
        f64::from(item.x + item.w / 2.0),
        f64::from(item.y + item.h / 2.0),
    )
}

fn turn((x, y): (f64, f64), deg: f32) -> (f64, f64) {
    let (sin, cos) = f64::from(deg).to_radians().sin_cos();
    (x * cos - y * sin, x * sin + y * cos)
}

fn edge(item: &CanvasItem, toward: (f64, f64)) -> (f64, f64) {
    let (cx, cy) = center(item);
    let (dx, dy) = turn((toward.0 - cx, toward.1 - cy), -item.rot);
    let (hw, hh) = (
        f64::from(item.w / 2.0).max(1.0),
        f64::from(item.h / 2.0).max(1.0),
    );
    if dx.abs() + dy.abs() < 1e-6 {
        return (cx, cy);
    }
    let t = match item.kind {
        ItemKind::Ellipse => 1.0 / ((dx / hw).powi(2) + (dy / hh).powi(2)).sqrt(),
        ItemKind::Diamond => 1.0 / (dx.abs() / hw + dy.abs() / hh),
        _ => (hw / dx.abs()).min(hh / dy.abs()),
    };
    let (ox, oy) = turn((dx * t, dy * t), item.rot);
    (cx + ox, cy + oy)
}

fn ends(item: &CanvasItem) -> ((f64, f64), (f64, f64)) {
    let (x, y) = (f64::from(item.x), f64::from(item.y));
    ((x, y), (x + f64::from(item.w), y + f64::from(item.h)))
}

fn bbox(item: &CanvasItem) -> (f64, f64, f64, f64) {
    let ((x0, y0), (x1, y1)) = ends(item);
    (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

fn arrow(from: (f64, f64), to: (f64, f64)) -> String {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let len = dx.hypot(dy).max(1e-6);
    let (ux, uy) = (dx / len, dy / len);
    let (bx, by) = (to.0 - ux * 14.0, to.1 - uy * 14.0);
    format!(
        "M{:.1} {:.1}L{:.1} {:.1}M{:.1} {:.1}L{:.1} {:.1}L{:.1} {:.1}",
        from.0,
        from.1,
        to.0,
        to.1,
        bx - uy * 7.0,
        by + ux * 7.0,
        to.0,
        to.1,
        bx + uy * 7.0,
        by - ux * 7.0
    )
}

fn overlaps(item: &CanvasItem, rect: (f64, f64, f64, f64)) -> bool {
    let (x0, y0, x1, y1) = bbox(item);
    x0 < rect.2 && x1 > rect.0 && y0 < rect.3 && y1 > rect.1
}

fn rgb(color: (u8, u8, u8)) -> String {
    format!("{},{},{}", color.0, color.1, color.2)
}

impl CanvasView {
    pub(crate) fn mount(
        host: &web_sys::HtmlElement,
        doc: &InkstoneDocument,
        owner: Rc<dyn CanvasHost>,
        actor: [u8; 16],
        editable: bool,
    ) -> Rc<RefCell<Self>> {
        let document = host.owner_document().unwrap();
        let board = host.get_attribute("data-canvas-host").as_deref() == Some("board");
        let uid = NEXT_ID.with(|next| next.replace(next.get() + 1));
        let world = element(&document, "div", "canvas-world");
        let links = document
            .create_element_ns(Some("http://www.w3.org/2000/svg"), "svg")
            .unwrap();
        links.set_attribute("class", "canvas-links").unwrap();
        world.append_child(&links).unwrap();
        host.set_text_content(None);
        let ink = board
            .then(|| {
                let canvas: web_sys::HtmlCanvasElement =
                    element(&document, "canvas", "board-ink").unchecked_into();
                canvas.set_id(&format!("board-ink-{uid}"));
                host.append_child(&canvas).ok()?;
                let layer =
                    InkLayer::mount(&canvas.id(), doc.id, doc.ink.as_ref(), actor, !editable)
                        .ok()?;
                Some(((0, 0), layer))
            })
            .flatten();
        host.append_child(&world).unwrap();
        if host.tab_index() < 0 {
            host.set_tab_index(0);
        }
        let view = Rc::new(RefCell::new(Self {
            host: host.clone(),
            world,
            links,
            board,
            uid,
            owner: owner.clone(),
            shadow: InkstoneDocument::new(doc.id),
            preview: BTreeMap::new(),
            nodes: HashMap::new(),
            links_sig: 0,
            cam: (0.0, 0.0, 1.0),
            placed: false,
            selected: BTreeSet::new(),
            tool: "select".into(),
            color: (31, 41, 55),
            editable,
            gesture: None,
            editing: None,
            picking: None,
            undo: Vec::new(),
            redo: Vec::new(),
            touches: HashMap::new(),
            space: false,
            guides: Vec::new(),
            ink,
        }));
        listen(&view, &owner, "pointerdown", Self::pointer_down);
        listen(&view, &owner, "pointermove", Self::pointer_move);
        listen(&view, &owner, "pointerup", |v, e| v.pointer_up(e, false));
        listen(&view, &owner, "pointercancel", |v, e| v.pointer_up(e, true));
        listen(&view, &owner, "dblclick", Self::double_click);
        listen(&view, &owner, "keydown", Self::key_down);
        listen(&view, &owner, "keyup", |v, e: &web_sys::KeyboardEvent| {
            if e.key() == " " {
                v.space = false;
            }
            Vec::new()
        });
        listen(&view, &owner, "focusout", Self::focus_out);
        if board {
            listen(&view, &owner, "wheel", Self::wheel);
        }
        view
    }

    pub(crate) fn host(&self) -> &web_sys::HtmlElement {
        &self.host
    }

    pub(crate) fn doc_id(&self) -> inkstone_core::DocId {
        self.shadow.id
    }

    pub(crate) fn has_selection(&self) -> bool {
        !self.selected.is_empty()
    }

    pub(crate) fn sync(
        &mut self,
        doc: &InkstoneDocument,
        editable: bool,
        tool: &str,
        color: (u8, u8, u8),
        brush: f32,
    ) -> bool {
        self.editable = editable;
        self.tool = tool.into();
        self.color = color;
        self.shadow.items.clone_from(&doc.items);
        self.shadow.metadata.clone_from(&doc.metadata);
        self.selected.retain(|id| doc.items.contains_key(id));
        let creating = editable && tool != "select" && is_canvas_tool(tool);
        let _ = self
            .host
            .class_list()
            .toggle_with_force("creating", creating);
        let inking = editable
            && (crate::page_driver::tool_draws(tool) || matches!(tool, "eraser" | "lasso"));
        let _ = self.host.class_list().toggle_with_force("inking", inking);
        if let Some((_, ink)) = self.ink.as_mut() {
            if ink.read_only == editable {
                ink.read_only = !editable;
                ink.handle.set_read_only(!editable);
            }
            let _ = ink.sync(doc.ink.as_ref());
            ink.configure(tool, brush, color);
        }
        if self.board && !self.placed && self.host.client_width() > 0 {
            self.placed = true;
            self.fit();
        }
        self.paint()
    }

    fn local(&self, event: &web_sys::MouseEvent) -> (f64, f64) {
        let rect = self.host.get_bounding_client_rect();
        let scale = if self.board { 1.0 } else { crate::zoom::get() };
        (
            (f64::from(event.client_x()) - rect.left()) / scale,
            (f64::from(event.client_y()) - rect.top()) / scale,
        )
    }

    fn world_at(&self, (sx, sy): (f64, f64)) -> (f64, f64) {
        (
            (sx - self.cam.0) / self.cam.2,
            (sy - self.cam.1) / self.cam.2,
        )
    }

    fn item(&self, id: &ItemId) -> Option<CanvasItem> {
        let mut item = self.shadow.items.get(id)?.clone();
        if let Some(patch) = self.preview.get(id) {
            patch.apply(&mut item);
        }
        Some(item)
    }

    fn items(&self) -> Vec<(ItemId, CanvasItem)> {
        self.shadow
            .items
            .keys()
            .filter_map(|id| Some((*id, self.item(id)?)))
            .collect()
    }

    fn view_rect(&self) -> Option<(f64, f64, f64, f64)> {
        if !self.board {
            return None;
        }
        let (w, h) = (
            f64::from(self.host.client_width()),
            f64::from(self.host.client_height()),
        );
        let (x0, y0) = self.world_at((-w * 0.25, -h * 0.25));
        let (x1, y1) = self.world_at((w * 1.25, h * 1.25));
        Some((x0, y0, x1, y1))
    }

    fn apply_camera(&self) {
        let (px, py, z) = self.cam;
        let _ = self
            .world
            .style()
            .set_property("transform", &format!("translate({px}px,{py}px) scale({z})"));
        let style = self.host.style();
        let _ = style.set_property("--z", &z.to_string());
        let _ = style.set_property("--gx", &format!("{px}px"));
        let _ = style.set_property("--gy", &format!("{py}px"));
        let _ = style.set_property("--gs", &format!("{}px", 24.0 * z));
    }

    pub(crate) fn fit(&mut self) {
        let items = self.items();
        let (w, h) = (
            f64::from(self.host.client_width()),
            f64::from(self.host.client_height()),
        );
        let bounds = items
            .iter()
            .filter(|(_, item)| item.kind != ItemKind::Connector)
            .fold(None, |acc: Option<(f64, f64, f64, f64)>, (_, i)| {
                let (x0, y0, x1, y1) = bbox(i);
                Some(acc.map_or((x0, y0, x1, y1), |a| {
                    (a.0.min(x0), a.1.min(y0), a.2.max(x1), a.3.max(y1))
                }))
            });
        self.cam = match bounds {
            Some((x0, y0, x1, y1)) => {
                let z = ((w - 96.0) / (x1 - x0).max(1.0))
                    .min((h - 160.0) / (y1 - y0).max(1.0))
                    .clamp(0.1, 1.5);
                (
                    w / 2.0 - (x0 + x1) / 2.0 * z,
                    h / 2.0 - (y0 + y1) / 2.0 * z,
                    z,
                )
            }
            None => (w / 2.0, h / 2.0, 1.0),
        };
        self.paint();
    }

    fn zoom_at(&mut self, z: f64, (sx, sy): (f64, f64)) {
        let z = z.clamp(0.1, 4.0);
        let (wx, wy) = self.world_at((sx, sy));
        self.cam = (sx - wx * z, sy - wy * z, z);
    }

    fn sig(&self, id: &ItemId, item: &CanvasItem) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        serde_json::to_string(item)
            .unwrap_or_default()
            .hash(&mut hasher);
        (
            self.selected.contains(id),
            self.selected.len() == 1 && self.editable,
        )
            .hash(&mut hasher);
        hasher.finish()
    }

    fn content(&self, id: &ItemId, item: &CanvasItem) -> String {
        let text = || {
            format!(
                "<div class=\"canvas-text preview-content\">{}</div>",
                crate::markdown_render::render_to_html(&item.text, "")
            )
        };
        let mut html = match item.kind {
            ItemKind::Rect | ItemKind::Ellipse | ItemKind::Diamond => format!(
                "<svg class=\"canvas-shape\" viewBox=\"0 0 100 100\" preserveAspectRatio=\"none\">{}</svg>{}",
                match item.kind {
                    ItemKind::Rect => "<rect x=\"1\" y=\"1\" width=\"98\" height=\"98\" rx=\"4\"/>",
                    ItemKind::Ellipse => "<ellipse cx=\"50\" cy=\"50\" rx=\"49\" ry=\"49\"/>",
                    _ => "<polygon points=\"50,1 99,50 50,99 1,50\"/>",
                },
                text()
            ),
            ItemKind::Note => {
                let (title, snippet) = self.owner.note_card(&item.link);
                format!(
                    "<div class=\"canvas-note-title\">{}</div><div class=\"canvas-note-snippet\">{}</div>",
                    escape_html(&title),
                    escape_html(&snippet)
                )
            }
            ItemKind::Image => format!(
                "<img data-asset-path=\"{}\" alt=\"{}\" draggable=\"false\">",
                escape_html(&item.link),
                escape_html(&item.link)
            ),
            _ => text(),
        };
        if self.editable && self.selected.len() == 1 && self.selected.contains(id) {
            for corner in ["nw", "ne", "sw", "se"] {
                html.push_str(&format!(
                    "<div class=\"canvas-handle {corner}\" data-handle=\"{corner}\"></div>"
                ));
            }
            html.push_str("<div class=\"canvas-rotate\" data-rotate></div>");
        }
        html
    }

    fn place_node(&self, node: &web_sys::HtmlElement, id: &ItemId, item: &CanvasItem) {
        let selected = if self.selected.contains(id) {
            " selected"
        } else {
            ""
        };
        node.set_class_name(&format!(
            "canvas-item canvas-{}{selected}",
            kind_name(item.kind)
        ));
        let color = if item.color.is_empty() && item.kind == ItemKind::Sticky {
            STICKY
        } else {
            &item.color
        };
        let _ = node.set_attribute(
            "style",
            &format!(
                "left:{}px;top:{}px;width:{}px;{}:{}px;z-index:{};{}{}",
                item.x,
                item.y,
                item.w,
                if item.kind == ItemKind::Text {
                    "min-height"
                } else {
                    "height"
                },
                item.h,
                item.z.clamp(0.0, 1e6) as i64,
                if color.is_empty() {
                    String::new()
                } else {
                    format!("--c:{color};")
                },
                if item.rot == 0.0 {
                    String::new()
                } else {
                    format!("transform:rotate({}deg)", item.rot)
                }
            ),
        );
    }

    pub(crate) fn paint(&mut self) -> bool {
        self.apply_camera();
        let document = self.host.owner_document().unwrap();
        let rect = self.view_rect();
        let items = self.items();
        let mut seen = BTreeSet::new();
        let mut images = false;
        let mut bottom = 0.0_f32;
        for (id, item) in items.iter().filter(|(_, i)| !i.is_line()) {
            bottom = bottom.max(item.y + item.h);
            let visible = rect.is_none_or(|rect| overlaps(item, rect));
            if !visible && !self.selected.contains(id) && self.editing != Some(*id) {
                continue;
            }
            seen.insert(*id);
            let sig = self.sig(id, item);
            if self.editing == Some(*id) {
                if let Some((node, _)) = self.nodes.get(id) {
                    self.place_node(node, id, item);
                }
                continue;
            }
            match self.nodes.get_mut(id) {
                Some((_, current)) if *current == sig => continue,
                Some((_, current)) => *current = sig,
                None => {
                    let node = element(&document, "div", "");
                    let _ = node.set_attribute("data-item-id", &id.to_string());
                    let _ = self.world.append_child(&node);
                    self.nodes.insert(*id, (node, sig));
                }
            }
            let node = self.nodes[id].0.clone();
            self.place_node(&node, id, item);
            node.set_inner_html(&self.content(id, item));
            images |= item.kind == ItemKind::Image;
        }
        let editing = self.editing;
        self.nodes.retain(|id, (node, _)| {
            let keep = seen.contains(id) || editing == Some(*id);
            if !keep {
                node.remove();
            }
            keep
        });
        if !self.board {
            if let Some(parent) = self.host.parent_element() {
                let style = parent.unchecked_into::<web_sys::HtmlElement>().style();
                let height = format!("{}px", bottom + 120.0);
                if bottom <= 0.0 {
                    let _ = style.remove_property("min-height");
                } else if style.get_property_value("min-height").ok().as_deref() != Some(&height) {
                    let _ = style.set_property("min-height", &height);
                }
            }
        }
        self.paint_links(&items, rect);
        images
    }

    fn paint_links(&mut self, items: &[(ItemId, CanvasItem)], rect: Option<(f64, f64, f64, f64)>) {
        let by_id: HashMap<ItemId, &CanvasItem> = items.iter().map(|(id, i)| (*id, i)).collect();
        let mut svg = String::new();
        for (id, item) in items {
            let (from, to) = if item.kind == ItemKind::Arrow {
                ends(item)
            } else if let Some((a, b)) = item
                .ends
                .and_then(|(a, b)| Some((*by_id.get(&a)?, *by_id.get(&b)?)))
            {
                (edge(a, center(b)), edge(b, center(a)))
            } else {
                continue;
            };
            if let Some(r) = rect
                && (from.0.max(to.0) < r.0
                    || from.0.min(to.0) > r.2
                    || from.1.max(to.1) < r.1
                    || from.1.min(to.1) > r.3)
            {
                continue;
            }
            let d = arrow(from, to);
            let selected = self.selected.contains(id);
            let grips = if selected && self.editable && item.kind == ItemKind::Arrow {
                [(from, "0"), (to, "1")]
                    .map(|((x, y), end)| {
                        format!("<circle class=\"canvas-end\" data-end=\"{end}\" cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"6\"/>")
                    })
                    .concat()
            } else {
                String::new()
            };
            svg.push_str(&format!(
                "<g class=\"canvas-link{}\" data-item-id=\"{id}\"{}><path class=\"hit\" d=\"{d}\"/><path d=\"{d}\"/>{grips}</g>",
                if selected { " selected" } else { "" },
                if item.color.is_empty() { String::new() } else { format!(" style=\"--c:{}\"", item.color) }
            ));
        }
        match &self.gesture {
            Some(Gesture::Connect(from, start, to)) => {
                let tail = from
                    .and_then(|a| by_id.get(&a))
                    .map_or(*start, |a| edge(a, *to));
                svg.push_str(&format!(
                    "<path class=\"canvas-draft\" d=\"{}\"/>",
                    arrow(tail, *to)
                ));
            }
            Some(Gesture::Place(a, start, b))
                if (a.0 - b.0).hypot(a.1 - b.1) * self.cam.2 >= 8.0
                    && tool_kind(&self.tool).is_some() =>
            {
                let _ = start;
                svg.push_str(&format!(
                    "<rect class=\"canvas-marquee\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/>",
                    a.0.min(b.0),
                    a.1.min(b.1),
                    (a.0 - b.0).abs(),
                    (a.1 - b.1).abs()
                ))
            }
            Some(Gesture::Marquee(a, b)) => svg.push_str(&format!(
                "<rect class=\"canvas-marquee\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/>",
                a.0.min(b.0),
                a.1.min(b.1),
                (a.0 - b.0).abs(),
                (a.1 - b.1).abs()
            )),
            _ => {}
        }
        for (vertical, at) in &self.guides {
            let d = if *vertical {
                format!("M{at} -1e6V1e6")
            } else {
                format!("M-1e6 {at}H1e6")
            };
            svg.push_str(&format!("<path class=\"canvas-guide\" d=\"{d}\"/>"));
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        svg.hash(&mut hasher);
        let sig = hasher.finish();
        if sig != self.links_sig {
            self.links_sig = sig;
            self.links.set_inner_html(&svg);
        }
    }

    fn apply_local(&mut self, op: &DocumentOp) {
        let doc_id = self.shadow.id;
        sequenced_replay(
            &mut self.shadow,
            DocumentUpdate {
                version: op.update_version(),
                update_id: UpdateId::new_v4(),
                doc_id,
                applied_at_ms: 0,
                op: op.clone(),
            },
        );
    }

    fn commit(&mut self, op: DocumentOp, out: &mut Vec<Effect>) {
        let undo = invert(&self.shadow, &op);
        self.apply_local(&op);
        if !undo.is_empty() {
            self.undo.push(Step::Ops(undo));
            self.redo.clear();
        }
        out.push(Effect::Op(op));
    }

    pub(crate) fn history(&mut self, back: bool) -> Vec<Effect> {
        let Some(step) = (if back { &mut self.undo } else { &mut self.redo }).pop() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let step = match step {
            Step::Ink => {
                if let Some((_, ink)) = self.ink.as_mut() {
                    if back {
                        ink.handle.undo();
                    } else {
                        ink.handle.redo();
                    }
                    if let Ok(Some(update)) = ink.take_update() {
                        out.push(Effect::Ink(update));
                    }
                }
                Step::Ink
            }
            Step::Ops(group) => {
                let mut inverse = Vec::new();
                for op in group {
                    inverse.splice(0..0, invert(&self.shadow, &op));
                    self.apply_local(&op);
                    out.push(Effect::Op(op));
                }
                Step::Ops(inverse)
            }
        };
        if back {
            self.redo.push(step);
        } else {
            self.undo.push(step);
        }
        self.selected
            .retain(|id| self.shadow.items.contains_key(id));
        self.paint();
        out
    }

    pub(crate) fn delete_selection(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        if self.editable && !self.selected.is_empty() {
            let ids = std::mem::take(&mut self.selected).into_iter().collect();
            self.commit(DocumentOp::DeleteItems { ids }, &mut out);
            self.paint();
        }
        out
    }

    pub(crate) fn recolor(&mut self, color: (u8, u8, u8)) -> Vec<Effect> {
        let mut out = Vec::new();
        if self.editable && !self.selected.is_empty() {
            let patches = self
                .selected
                .iter()
                .map(|id| {
                    (
                        *id,
                        ItemPatch {
                            color: Some(rgb(color)),
                            ..Default::default()
                        },
                    )
                })
                .collect();
            self.commit(DocumentOp::PatchItems { patches }, &mut out);
            self.paint();
        }
        out
    }

    fn duplicate(&mut self, out: &mut Vec<Effect>) {
        let mut fresh: BTreeMap<ItemId, ItemId> = BTreeMap::new();
        let mut items = BTreeMap::new();
        let mut z = self.shadow.next_item_z();
        let ids = self.selected.clone();
        for id in &ids {
            if let Some(item) = self.shadow.items.get(id).filter(|i| i.ends.is_none()) {
                let new_id = ItemId::new_v4();
                fresh.insert(*id, new_id);
                items.insert(
                    new_id,
                    CanvasItem {
                        x: item.x + 24.0,
                        y: item.y + 24.0,
                        z,
                        ..item.clone()
                    },
                );
                z += 1.0;
            }
        }
        for item in self.shadow.items.values() {
            if let Some((a, b)) = item.ends
                && let (Some(a), Some(b)) = (fresh.get(&a), fresh.get(&b))
            {
                items.insert(
                    ItemId::new_v4(),
                    CanvasItem {
                        ends: Some((*a, *b)),
                        z,
                        ..item.clone()
                    },
                );
            }
        }
        if !items.is_empty() {
            self.selected = fresh.values().copied().collect();
            self.commit(DocumentOp::PutItems { items }, out);
        }
    }

    fn create(
        &mut self,
        kind: ItemKind,
        (x, y): (f64, f64),
        size: (f32, f32),
        link: String,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        let id = ItemId::new_v4();
        let item = CanvasItem {
            z: self.shadow.next_item_z(),
            color: match kind {
                ItemKind::Sticky | ItemKind::Text | ItemKind::Note | ItemKind::Image => {
                    String::new()
                }
                _ => rgb(self.color),
            },
            link,
            ..CanvasItem::new(
                kind,
                x as f32 - size.0 / 2.0,
                y as f32 - size.1 / 2.0,
                size.0,
                size.1,
            )
        };
        self.commit(
            DocumentOp::PutItems {
                items: [(id, item)].into(),
            },
            &mut out,
        );
        self.selected = [id].into();
        if matches!(kind, ItemKind::Sticky | ItemKind::Text) {
            self.paint();
            self.start_editing(id);
        }
        out.push(Effect::Tool("select".into()));
        out
    }

    fn start_editing(&mut self, id: ItemId) {
        let Some((node, _)) = self.nodes.get(&id) else {
            return;
        };
        let Some(text) = self.shadow.items.get(&id).map(|item| item.text.clone()) else {
            return;
        };
        self.editing = Some(id);
        node.set_inner_html(
            "<textarea class=\"canvas-editor\" aria-label=\"Item text\"></textarea>",
        );
        if let Some(editor) = node
            .first_element_child()
            .and_then(|e| e.dyn_into::<web_sys::HtmlTextAreaElement>().ok())
        {
            editor.set_value(&text);
            crate::page_driver::focus_in_place(&editor);
            editor.select();
        }
    }

    fn finish_editing(&mut self, out: &mut Vec<Effect>) {
        let Some(id) = self.editing.take() else {
            return;
        };
        let value = self
            .nodes
            .get(&id)
            .and_then(|(node, _)| node.query_selector(".canvas-editor").ok().flatten())
            .and_then(|e| e.dyn_into::<web_sys::HtmlTextAreaElement>().ok())
            .map(|editor| editor.value());
        if let Some((_, sig)) = self.nodes.get_mut(&id) {
            *sig = 0;
        }
        if let (Some(value), Some(item)) = (value, self.shadow.items.get(&id)) {
            if item.kind == ItemKind::Text && value.trim().is_empty() {
                self.selected.remove(&id);
                self.commit(DocumentOp::DeleteItems { ids: vec![id] }, out);
            } else if value != item.text {
                self.commit(
                    DocumentOp::PatchItems {
                        patches: [(
                            id,
                            ItemPatch {
                                text: Some(value),
                                ..Default::default()
                            },
                        )]
                        .into(),
                    },
                    out,
                );
            }
        }
        self.paint();
        crate::page_driver::focus_in_place(&self.host);
    }

    fn snap(
        &mut self,
        start: &BTreeMap<ItemId, (f32, f32)>,
        mut dx: f64,
        mut dy: f64,
    ) -> (f64, f64) {
        self.guides.clear();
        let moving: Vec<CanvasItem> = start
            .iter()
            .filter_map(|(id, (x, y))| {
                let item = self.shadow.items.get(id)?;
                Some(CanvasItem {
                    x: *x,
                    y: *y,
                    ..item.clone()
                })
            })
            .collect();
        let Some(first) = moving.first() else {
            return (dx, dy);
        };
        let (mut x0, mut y0, mut x1, mut y1) =
            (first.x, first.y, first.x + first.w, first.y + first.h);
        for item in &moving {
            (x0, y0) = (x0.min(item.x), y0.min(item.y));
            (x1, y1) = (x1.max(item.x + item.w), y1.max(item.y + item.h));
        }
        let rect = self.view_rect();
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for (id, item) in &self.shadow.items {
            if start.contains_key(id)
                || item.is_line()
                || rect.is_some_and(|rect| !overlaps(item, rect))
            {
                continue;
            }
            xs.extend([item.x, item.x + item.w / 2.0, item.x + item.w]);
            ys.extend([item.y, item.y + item.h / 2.0, item.y + item.h]);
        }
        let limit = SNAP_PX / self.cam.2;
        let best = |own: [f32; 3], lines: &[f32], delta: f64| {
            own.iter()
                .flat_map(|o| {
                    lines
                        .iter()
                        .map(move |l| (f64::from(*l) - f64::from(*o) - delta, *l))
                })
                .filter(|(gap, _)| gap.abs() <= limit)
                .min_by(|a, b| a.0.abs().total_cmp(&b.0.abs()))
        };
        if let Some((gap, line)) = best([x0, (x0 + x1) / 2.0, x1], &xs, dx) {
            dx += gap;
            self.guides.push((true, f64::from(line)));
        }
        if let Some((gap, line)) = best([y0, (y0 + y1) / 2.0, y1], &ys, dy) {
            dy += gap;
            self.guides.push((false, f64::from(line)));
        }
        (dx, dy)
    }

    fn pointer_down(&mut self, event: &web_sys::PointerEvent) -> Vec<Effect> {
        let Some(target) = target(event) else {
            return Vec::new();
        };
        if inside(&target, ".canvas-editor, .canvas-picker") {
            return Vec::new();
        }
        let mut out = Vec::new();
        self.finish_editing(&mut out);
        self.close_picker();
        let screen = self.local(event);
        let at = self.world_at(screen);
        crate::page_driver::focus_in_place(&self.host);
        if self.board {
            if event.pointer_type() == "touch" {
                self.touches.insert(event.pointer_id(), screen);
                if self.touches.len() == 2 {
                    let mut points = self.touches.values();
                    let (a, b) = (*points.next().unwrap(), *points.next().unwrap());
                    self.preview.clear();
                    self.gesture = Some(Gesture::Pinch(
                        (a.0 - b.0).hypot(a.1 - b.1).max(1.0),
                        ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
                    ));
                    return out;
                }
            }
        }
        let hit = item_id(&target).filter(|id| self.shadow.items.contains_key(id));
        let erasing = self.board && crate::page_touch::pen_erasing(event);
        let tool = if erasing {
            "eraser".to_string()
        } else {
            self.tool.clone()
        };
        let finger_pans = event.pointer_type() == "touch"
            && (crate::page_driver::tool_draws(&tool) || tool == "eraser")
            && !crate::page_touch::finger_draws(&tool);
        let pan = self.board && (self.space || event.button() == 1 || finger_pans);
        self.gesture = if pan {
            Some(Gesture::Pan(screen.0, screen.1))
        } else if self.editable
            && self.board
            && (crate::page_driver::tool_draws(&tool)
                || matches!(tool.as_str(), "eraser" | "lasso"))
        {
            let started = self.ink.as_mut().is_some_and(|(_, ink)| {
                if erasing {
                    ink.handle
                        .set_tool(crate::page_driver::engine_tool("eraser"));
                }
                ink.handle.forward_pointer_down(event)
            });
            started.then(|| Gesture::Ink(event.pointer_id()))
        } else if self.editable && tool == "connector" {
            let from = hit.filter(|id| !self.shadow.items[id].is_line());
            Some(Gesture::Connect(from, at, at))
        } else if self.editable && (tool_kind(&tool).is_some() || tool == "insert") {
            Some(Gesture::Place(at, screen, at))
        } else if self.editable
            && let Some(id) = hit
            && let Some(handle) = target
                .closest("[data-handle], [data-rotate], [data-end]")
                .ok()
                .flatten()
        {
            let item = self.shadow.items[&id].clone();
            if let Some(end) = handle.get_attribute("data-end") {
                Some(Gesture::End {
                    id,
                    tail: end == "0",
                })
            } else if let Some(corner) = handle.get_attribute("data-handle") {
                let sign = |c: char| if corner.contains(c) { 1.0 } else { -1.0 };
                Some(Gesture::Resize {
                    id,
                    corner: (sign('e'), sign('s')),
                    origin: at,
                    start: item,
                })
            } else {
                let center = center(&item);
                Some(Gesture::Rotate {
                    id,
                    center,
                    from: (at.1 - center.1).atan2(at.0 - center.0),
                    rot: item.rot,
                })
            }
        } else if let Some(id) = hit {
            if event.shift_key() {
                if !self.selected.remove(&id) {
                    self.selected.insert(id);
                }
            } else if !self.selected.contains(&id) {
                self.selected = [id].into();
            }
            let start = self
                .selected
                .iter()
                .filter_map(|id| {
                    let item = self.shadow.items.get(id)?;
                    item.ends.is_none().then_some((*id, (item.x, item.y)))
                })
                .collect();
            self.editable.then_some(Gesture::Move {
                origin: at,
                start,
                moved: false,
            })
        } else if self.board && event.shift_key() {
            Some(Gesture::Marquee(at, at))
        } else {
            self.selected.clear();
            self.board.then_some(Gesture::Pan(screen.0, screen.1))
        };
        if self.gesture.is_some() {
            let _ = self.host.set_pointer_capture(event.pointer_id());
            event.prevent_default();
            event.stop_propagation();
        }
        self.paint();
        out
    }

    fn pointer_move(&mut self, event: &web_sys::PointerEvent) -> Vec<Effect> {
        let screen = self.local(event);
        let at = self.world_at(screen);
        if self.touches.contains_key(&event.pointer_id()) {
            self.touches.insert(event.pointer_id(), screen);
        }
        let mut repaint = true;
        match self.gesture.take() {
            Some(Gesture::Pan(x, y)) => {
                self.cam.0 += screen.0 - x;
                self.cam.1 += screen.1 - y;
                self.gesture = Some(Gesture::Pan(screen.0, screen.1));
            }
            Some(Gesture::Pinch(spread, mid)) => {
                let mut points = self.touches.values();
                if let (Some(a), Some(b)) = (points.next().copied(), points.next().copied()) {
                    let next = (a.0 - b.0).hypot(a.1 - b.1).max(1.0);
                    let center = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
                    self.cam.0 += center.0 - mid.0;
                    self.cam.1 += center.1 - mid.1;
                    self.zoom_at(self.cam.2 * next / spread, center);
                    self.gesture = Some(Gesture::Pinch(next, center));
                } else {
                    self.gesture = Some(Gesture::Pinch(spread, mid));
                }
            }
            Some(Gesture::Move {
                origin,
                start,
                moved,
            }) => {
                let raw = (at.0 - origin.0, at.1 - origin.1);
                let moved = moved || raw.0.hypot(raw.1) * self.cam.2 > 3.0;
                if moved {
                    let (dx, dy) = self.snap(&start, raw.0, raw.1);
                    self.preview = start
                        .iter()
                        .map(|(id, (x, y))| {
                            (
                                *id,
                                ItemPatch {
                                    x: Some(*x + dx as f32),
                                    y: Some(*y + dy as f32),
                                    ..Default::default()
                                },
                            )
                        })
                        .collect();
                }
                self.gesture = Some(Gesture::Move {
                    origin,
                    start,
                    moved,
                });
            }
            Some(Gesture::Resize {
                id,
                corner,
                origin,
                start,
            }) => {
                let (dx, dy) = turn((at.0 - origin.0, at.1 - origin.1), -start.rot);
                let span = |half: f32, sign: f32, delta: f64| {
                    let moved = sign * half + delta as f32;
                    let (lo, hi) = if sign > 0.0 {
                        (-half, moved.max(-half + MIN_SIZE))
                    } else {
                        (moved.min(half - MIN_SIZE), half)
                    };
                    (hi - lo, (lo + hi) / 2.0)
                };
                let (w, ox) = span(start.w / 2.0, corner.0, dx);
                let (h, oy) = span(start.h / 2.0, corner.1, dy);
                let (cx, cy) = center(&start);
                let (ox, oy) = turn((f64::from(ox), f64::from(oy)), start.rot);
                let patch = ItemPatch {
                    x: Some((cx + ox) as f32 - w / 2.0),
                    y: Some((cy + oy) as f32 - h / 2.0),
                    w: Some(w),
                    h: Some(h),
                    ..Default::default()
                };
                self.preview = [(id, patch)].into();
                self.gesture = Some(Gesture::Resize {
                    id,
                    corner,
                    origin,
                    start,
                });
            }
            Some(Gesture::Rotate {
                id,
                center,
                from,
                rot,
            }) => {
                let turned =
                    rot as f64 + ((at.1 - center.1).atan2(at.0 - center.0) - from).to_degrees();
                let step = if event.shift_key() { 15.0 } else { 90.0 };
                let near = (turned / step).round() * step;
                let deg = if event.shift_key() || (turned - near).abs() < 4.0 {
                    near
                } else {
                    turned
                };
                self.preview = [(
                    id,
                    ItemPatch {
                        rot: Some(deg.rem_euclid(360.0) as f32),
                        ..Default::default()
                    },
                )]
                .into();
                self.gesture = Some(Gesture::Rotate {
                    id,
                    center,
                    from,
                    rot,
                });
            }
            Some(Gesture::End { id, tail }) => {
                if let Some(item) = self.shadow.items.get(&id) {
                    let ((x0, y0), (x1, y1)) = ends(item);
                    let ((x0, y0), (x1, y1)) = if tail { (at, (x1, y1)) } else { ((x0, y0), at) };
                    self.preview = [(
                        id,
                        ItemPatch {
                            x: Some(x0 as f32),
                            y: Some(y0 as f32),
                            w: Some((x1 - x0) as f32),
                            h: Some((y1 - y0) as f32),
                            ..Default::default()
                        },
                    )]
                    .into();
                }
                self.gesture = Some(Gesture::End { id, tail });
            }
            Some(Gesture::Marquee(origin, _)) => {
                self.gesture = Some(Gesture::Marquee(origin, at));
            }
            Some(Gesture::Connect(from, start, _)) => {
                self.gesture = Some(Gesture::Connect(from, start, at))
            }
            Some(Gesture::Place(origin, start, _)) => {
                self.gesture = Some(Gesture::Place(origin, start, at))
            }
            Some(Gesture::Ink(pointer)) => {
                if let Some((_, ink)) = self.ink.as_mut() {
                    ink.handle.forward_pointer_move(event);
                }
                self.gesture = Some(Gesture::Ink(pointer));
                repaint = false;
            }
            other => {
                self.gesture = other;
                repaint = false;
            }
        }
        if repaint {
            self.paint();
        }
        Vec::new()
    }

    fn pointer_up(&mut self, event: &web_sys::PointerEvent, cancelled: bool) -> Vec<Effect> {
        self.touches.remove(&event.pointer_id());
        let mut out = Vec::new();
        let screen = self.local(event);
        let at = self.world_at(screen);
        let preview = std::mem::take(&mut self.preview);
        self.guides.clear();
        match self.gesture.take() {
            Some(
                Gesture::Move { moved: true, .. }
                | Gesture::Resize { .. }
                | Gesture::Rotate { .. }
                | Gesture::End { .. },
            ) if !cancelled => {
                if !preview.is_empty() {
                    self.commit(DocumentOp::PatchItems { patches: preview }, &mut out);
                }
            }
            Some(Gesture::Marquee(a, b)) => {
                let rect = (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
                self.selected.extend(
                    self.shadow
                        .items
                        .iter()
                        .filter(|(_, item)| {
                            item.kind != ItemKind::Connector && overlaps(item, rect)
                        })
                        .map(|(id, _)| *id),
                );
            }
            Some(Gesture::Connect(from, start, _)) if !cancelled => {
                let to = self
                    .host
                    .owner_document()
                    .and_then(|d| {
                        d.element_from_point(event.client_x() as f32, event.client_y() as f32)
                    })
                    .and_then(|e| item_id(&e))
                    .filter(|id| {
                        Some(*id) != from && self.shadow.items.get(id).is_some_and(|i| !i.is_line())
                    });
                let far = (at.0 - start.0).hypot(at.1 - start.1) * self.cam.2 >= 8.0;
                let item = match (from, to) {
                    (Some(from), Some(to)) => Some(CanvasItem {
                        ends: Some((from, to)),
                        ..CanvasItem::new(ItemKind::Connector, 0.0, 0.0, 0.0, 0.0)
                    }),
                    _ if far => Some(CanvasItem::new(
                        ItemKind::Arrow,
                        start.0 as f32,
                        start.1 as f32,
                        (at.0 - start.0) as f32,
                        (at.1 - start.1) as f32,
                    )),
                    _ => None,
                };
                if let Some(item) = item {
                    let item = CanvasItem {
                        color: rgb(self.color),
                        z: self.shadow.next_item_z(),
                        ..item
                    };
                    let id = ItemId::new_v4();
                    self.commit(
                        DocumentOp::PutItems {
                            items: [(id, item)].into(),
                        },
                        &mut out,
                    );
                    self.selected = [id].into();
                }
            }
            Some(Gesture::Place(origin, start, _)) if !cancelled => {
                let dragged = (screen.0 - start.0).hypot(screen.1 - start.1) >= 8.0;
                match tool_kind(&self.tool) {
                    Some((kind, w, h)) if !dragged => {
                        out.extend(self.create(kind, origin, (w, h), String::new()))
                    }
                    Some((kind, _, _)) => {
                        let size = (
                            ((at.0 - origin.0).abs() as f32).max(MIN_SIZE),
                            ((at.1 - origin.1).abs() as f32).max(MIN_SIZE),
                        );
                        let mid = ((origin.0 + at.0) / 2.0, (origin.1 + at.1) / 2.0);
                        out.extend(self.create(kind, mid, size, String::new()))
                    }
                    None if !dragged => self.open_picker(screen, origin),
                    None => {}
                }
            }
            Some(Gesture::Ink(_)) => {
                if let Some((_, ink)) = self.ink.as_mut() {
                    if cancelled {
                        ink.handle.forward_pointer_cancel(event);
                    } else {
                        ink.handle.forward_pointer_up(event);
                    }
                    ink.handle
                        .set_tool(crate::page_driver::engine_tool(&self.tool));
                    if let Ok(Some(update)) = ink.take_update() {
                        out.push(Effect::Ink(update));
                        self.undo.push(Step::Ink);
                        self.redo.clear();
                    }
                }
            }
            _ => {}
        }
        let _ = at;
        if self.paint() {
            out.push(Effect::Painted);
        }
        out
    }

    fn double_click(&mut self, event: &web_sys::MouseEvent) -> Vec<Effect> {
        let Some(id) = target(event).and_then(|t| item_id(&t)) else {
            return Vec::new();
        };
        match self.shadow.items.get(&id) {
            Some(item) if item.kind == ItemKind::Note => vec![Effect::Open(item.link.clone())],
            Some(item) if self.editable && texty(item.kind) => {
                self.selected = [id].into();
                self.paint();
                self.start_editing(id);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn focus_out(&mut self, event: &web_sys::FocusEvent) -> Vec<Effect> {
        let mut out = Vec::new();
        if target(event).is_some_and(|t| t.class_list().contains("canvas-editor")) {
            self.finish_editing(&mut out);
        }
        out
    }

    fn wheel(&mut self, event: &web_sys::WheelEvent) -> Vec<Effect> {
        if target(event).is_some_and(|t| inside(&t, ".canvas-editor")) {
            return Vec::new();
        }
        event.prevent_default();
        let lines = if event.delta_mode() == 1 { 16.0 } else { 1.0 };
        let (dx, dy) = (event.delta_x() * lines, event.delta_y() * lines);
        if event.ctrl_key() || event.meta_key() {
            let screen = self.local(event);
            self.zoom_at(self.cam.2 * (-dy.clamp(-60.0, 60.0) * 0.01).exp(), screen);
        } else {
            self.cam.0 -= dx;
            self.cam.1 -= dy;
        }
        self.paint();
        Vec::new()
    }

    fn open_picker(&mut self, screen: (f64, f64), at: (f64, f64)) {
        let document = self.host.owner_document().unwrap();
        let picker = element(&document, "div", "canvas-picker");
        let list = format!("canvas-paths-{}", self.uid);
        let options: String = self
            .owner
            .insertable_paths()
            .iter()
            .map(|path| format!("<option value=\"{}\"></option>", escape_html(path)))
            .collect();
        picker.set_inner_html(&format!(
            "<input list=\"{list}\" placeholder=\"Note or image path, then Enter\" aria-label=\"Insert note or image\"><datalist id=\"{list}\">{options}</datalist>"
        ));
        let _ = picker.set_attribute("style", &format!("left:{}px;top:{}px", screen.0, screen.1));
        let _ = self.host.append_child(&picker);
        if let Some(input) = picker
            .first_element_child()
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        {
            crate::page_driver::focus_in_place(&input);
        }
        self.picking = Some(at);
    }

    fn close_picker(&mut self) {
        self.picking = None;
        if let Ok(Some(picker)) = self.host.query_selector(".canvas-picker") {
            picker.remove();
        }
    }

    fn key_down(&mut self, event: &web_sys::KeyboardEvent) -> Vec<Effect> {
        let key = event.key();
        let mut out = Vec::new();
        let Some(target) = target(event) else {
            return out;
        };
        let command = event.ctrl_key() || event.meta_key();
        if target.class_list().contains("canvas-editor") {
            if key == "Escape" || (key == "Enter" && command) {
                event.prevent_default();
                self.finish_editing(&mut out);
            }
            return out;
        }
        if inside(&target, ".canvas-picker") {
            if key == "Escape" {
                self.close_picker();
                crate::page_driver::focus_in_place(&self.host);
            } else if key == "Enter"
                && let Some(at) = self.picking
            {
                let path = target
                    .dyn_ref::<web_sys::HtmlInputElement>()
                    .map(|input| input.value().trim().to_string())
                    .unwrap_or_default();
                self.close_picker();
                if !path.is_empty() {
                    let note = path.to_lowercase().ends_with(".md");
                    let (kind, size) = if note {
                        (ItemKind::Note, (280.0, 150.0))
                    } else {
                        (ItemKind::Image, (320.0, 240.0))
                    };
                    out.extend(self.create(kind, at, size, path));
                }
                if self.paint() {
                    out.push(Effect::Painted);
                }
            }
            return out;
        }
        if target != *self.host {
            return out;
        }
        let nudge = if event.shift_key() { 10.0 } else { 1.0 };
        let handled = match key.as_str() {
            " " if self.board => {
                self.space = true;
                true
            }
            "Delete" | "Backspace" => {
                out.extend(self.delete_selection());
                true
            }
            "Escape" => {
                self.selected.clear();
                true
            }
            "z" | "Z" if command => {
                out.extend(self.history(!event.shift_key()));
                true
            }
            "y" if command => {
                out.extend(self.history(false));
                true
            }
            "d" if command && self.editable => {
                self.duplicate(&mut out);
                true
            }
            "a" if command => {
                self.selected = self
                    .shadow
                    .items
                    .iter()
                    .filter(|(_, i)| i.ends.is_none())
                    .map(|(id, _)| *id)
                    .collect();
                true
            }
            "!" if self.board => {
                self.fit();
                true
            }
            "Enter" if self.selected.len() == 1 && self.editable => {
                let id = *self.selected.first().unwrap();
                if self.shadow.items.get(&id).is_some_and(|i| texty(i.kind)) {
                    self.start_editing(id);
                }
                true
            }
            "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown"
                if self.editable && !self.selected.is_empty() =>
            {
                let (dx, dy) = match key.as_str() {
                    "ArrowLeft" => (-nudge, 0.0),
                    "ArrowRight" => (nudge, 0.0),
                    "ArrowUp" => (0.0, -nudge),
                    _ => (0.0, nudge),
                };
                let patches = self
                    .selected
                    .iter()
                    .filter_map(|id| {
                        let item = self.shadow.items.get(id).filter(|i| i.ends.is_none())?;
                        Some((
                            *id,
                            ItemPatch {
                                x: Some(item.x + dx),
                                y: Some(item.y + dy),
                                ..Default::default()
                            },
                        ))
                    })
                    .collect();
                self.commit(DocumentOp::PatchItems { patches }, &mut out);
                true
            }
            _ if !command && !event.alt_key() && self.editable => {
                let tool = match key.as_str() {
                    "v" => "select",
                    "n" => "sticky",
                    "t" => "textbox",
                    "r" => "rect",
                    "o" => "ellipse",
                    "d" => "diamond",
                    "l" => "connector",
                    "p" if self.board => "pen",
                    _ => "",
                };
                if !tool.is_empty() {
                    out.push(Effect::Tool(tool.into()));
                }
                !tool.is_empty()
            }
            _ => false,
        };
        if handled {
            event.prevent_default();
            event.stop_propagation();
            self.paint();
        }
        out
    }

    pub(crate) fn destroy(&mut self) -> Option<inkstone_core::PageInkUpdate> {
        let (_, mut ink) = self.ink.take()?;
        let update = ink.take_update().ok().flatten();
        ink.handle.destroy();
        update
    }

    pub(crate) fn resize_ink(&mut self) {
        let cam = self.cam;
        let size = (self.host.client_width(), self.host.client_height());
        if let Some((last, ink)) = self.ink.as_mut() {
            if *last != size {
                *last = size;
                ink.handle.resize();
            }
            ink.handle
                .set_view(cam.0 as f32, cam.1 as f32, cam.2 as f32);
        }
    }
}

fn listen<E: JsCast + 'static>(
    view: &Rc<RefCell<CanvasView>>,
    owner: &Rc<dyn CanvasHost>,
    name: &str,
    handler: impl Fn(&mut CanvasView, &E) -> Vec<Effect> + 'static,
) {
    let weak = Rc::downgrade(view);
    let owner = owner.clone();
    let callback = Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
        let Some(view) = weak.upgrade() else {
            return;
        };
        let effects = match view.try_borrow_mut() {
            Ok(mut view) => {
                let effects = handler(&mut view, event.unchecked_ref());
                view.resize_ink();
                effects
            }
            Err(_) => return,
        };
        if !effects.is_empty() {
            owner.canvas_effects(effects);
        }
    });
    let options = web_sys::AddEventListenerOptions::new();
    options.set_passive(false);
    let _ = view
        .borrow()
        .host
        .add_event_listener_with_callback_and_add_event_listener_options(
            name,
            callback.as_ref().unchecked_ref(),
            &options,
        );
    callback.forget();
}

impl CanvasHost for crate::Driver {
    fn canvas_effects(&self, effects: Vec<Effect>) {
        let mut render = false;
        for effect in effects {
            match effect {
                Effect::Op(op) => self.dispatch_page_op(op),
                Effect::Ink(payload) => {
                    self.dispatch_page_op(DocumentOp::ApplyPageInkUpdate { payload })
                }
                Effect::Tool(tool) => {
                    let mut inner = self.0.borrow_mut();
                    let board = inner.client_state.effective_view_doc().is_board();
                    if tool == "select" && !board {
                        inner.ink_mode = false;
                    } else {
                        inner.ink_tool = tool;
                        inner.ink_mode = true;
                    }
                    inner.ink_panel_open = false;
                    inner.canvas_tray_open = false;
                    render = true;
                }
                Effect::Open(path) => self.select_entry(&path),
                Effect::Painted => {
                    if let Some(document) = web_sys::window().and_then(|w| w.document()) {
                        self.hydrate_markdown_assets(&document);
                    }
                }
            }
        }
        if render {
            self.render();
        }
    }

    fn note_card(&self, path: &str) -> (String, String) {
        let inner = self.0.borrow();
        let title = inner
            .search_documents
            .iter()
            .find(|doc| doc.path == path)
            .map(|doc| crate::home::display_title(&doc.title, path))
            .unwrap_or_else(|| crate::home::display_title("", path));
        let snippet = inner
            .note_summaries
            .get(path)
            .map(|summary| summary.snippet.clone())
            .unwrap_or_default();
        (title, snippet)
    }

    fn insertable_paths(&self) -> Vec<String> {
        self.0
            .borrow()
            .entries
            .iter()
            .map(|entry| entry.path.as_str().to_string())
            .filter(|path| {
                let lower = path.to_lowercase();
                !path.starts_with('.')
                    && [
                        ".md", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".pdf",
                    ]
                    .iter()
                    .any(|ext| lower.ends_with(ext))
            })
            .collect()
    }
}

impl crate::Driver {
    pub(crate) fn sync_canvases(&self, doc: &InkstoneDocument, editable: bool) {
        let Some(document) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        let hosts = document
            .query_selector_all("[data-canvas-host]")
            .map(|list| {
                (0..list.length())
                    .filter_map(|i| list.item(i)?.dyn_into::<web_sys::HtmlElement>().ok())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let (tool, color, brush, actor) = {
            let inner = self.0.borrow();
            let board = doc.is_board();
            let tool = match (inner.ink_mode, board) {
                (true, _) => inner.ink_tool.clone(),
                (false, _) => "select".to_string(),
            };
            (
                tool,
                inner.ink_brush_color,
                inner.ink_brush_width,
                crate::ink_actor_id(inner.device_id, doc.id, BlockId(uuid::Uuid::from_u128(1))),
            )
        };
        let mut leftovers = Vec::new();
        let views = {
            let Ok(mut registry) = self.1.try_borrow_mut() else {
                return;
            };
            registry.canvases.retain(|view| {
                let Ok(mut current) = view.try_borrow_mut() else {
                    return true;
                };
                let keep = current.host().is_connected() && hosts.contains(current.host());
                if !keep {
                    leftovers.extend(current.destroy().map(|update| (current.doc_id(), update)));
                }
                keep
            });
            for host in &hosts {
                let doc_matches =
                    host.get_attribute("data-doc-id").as_deref() == Some(&doc.id.to_string());
                if doc_matches
                    && !registry
                        .canvases
                        .iter()
                        .any(|view| view.borrow().host() == host)
                {
                    let owner: Rc<dyn CanvasHost> = Rc::new(self.clone());
                    registry
                        .canvases
                        .push(CanvasView::mount(host, doc, owner, actor, editable));
                }
            }
            registry.canvases.clone()
        };
        for (doc_id, update) in leftovers {
            if doc_id == doc.id {
                self.dispatch_page_op(DocumentOp::ApplyPageInkUpdate { payload: update });
            }
        }
        let mut images = false;
        for view in views {
            if let Ok(mut view) = view.try_borrow_mut()
                && view.doc_id() == doc.id
            {
                images |= view.sync(doc, editable, &tool, color, brush);
                view.resize_ink();
            }
        }
        if images {
            self.hydrate_markdown_assets(&document);
        }
    }

    pub(crate) fn with_canvas<T>(&self, run: impl FnOnce(&mut CanvasView) -> T) -> Option<T> {
        let view = {
            let registry = self.1.try_borrow().ok()?;
            let selected = |view: &&Rc<RefCell<CanvasView>>| {
                view.try_borrow().is_ok_and(|view| view.has_selection())
            };
            registry
                .canvases
                .iter()
                .find(selected)
                .or(registry.canvases.first())
                .cloned()?
        };
        let mut view = view.try_borrow_mut().ok()?;
        Some(run(&mut view))
    }
}
