use crate::{
    icons::svg,
    ui::{Ui, bool_str, driver, put, state},
    zoom,
};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, OnceCell, RefCell};
use wasm_bindgen::JsCast;

const KEY: &str = "inkstone-panes:";
const MIN_SHARE: f64 = 0.15;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Pane {
    id: u32,
    tabs: Vec<String>,
    active: usize,
    size: f64,
    zoom: f64,
    scroll: i32,
}

impl Pane {
    fn new(id: u32, tab: String, size: f64) -> Self {
        Pane {
            id,
            tabs: vec![tab],
            active: 0,
            size,
            zoom: 1.0,
            scroll: 0,
        }
    }

    fn tab(&self) -> String {
        self.tabs.get(self.active).cloned().unwrap_or_default()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Layout {
    panes: Vec<Pane>,
    focus: usize,
    next: u32,
}

impl Default for Layout {
    fn default() -> Self {
        Layout {
            panes: vec![Pane::new(0, String::new(), 1.0)],
            focus: 0,
            next: 1,
        }
    }
}

impl Layout {
    fn index(&self, id: u32) -> Option<usize> {
        self.panes.iter().position(|pane| pane.id == id)
    }

    fn focused(&self) -> &Pane {
        &self.panes[self.focus]
    }

    fn show(&mut self, tab: String) {
        let pane = &mut self.panes[self.focus];
        match pane.tabs.iter().position(|open| *open == tab) {
            Some(index) => pane.active = index,
            None if pane.tabs.is_empty() => pane.tabs.push(tab),
            None => pane.tabs[pane.active] = tab,
        }
    }

    fn prune(&mut self, exists: impl Fn(&str) -> bool) {
        for pane in &mut self.panes {
            let active = pane.tab();
            pane.tabs.retain(|tab| tab.is_empty() || exists(tab));
            if pane.tabs.is_empty() {
                pane.tabs.push(String::new());
            }
            pane.active = pane.tabs.iter().position(|tab| *tab == active).unwrap_or(0);
        }
    }

    fn take(&mut self, pane: usize, tab: usize) -> String {
        let source = &mut self.panes[pane];
        let path = source.tabs.remove(tab);
        if source.active > tab || source.active >= source.tabs.len() {
            source.active = source.active.saturating_sub(1);
        }
        path
    }

    fn drop_empty(&mut self) {
        let focused = self.panes[self.focus].id;
        let mut freed = 0.0;
        self.panes.retain(|pane| {
            let keep = !pane.tabs.is_empty();
            if !keep {
                freed += pane.size;
            }
            keep
        });
        if self.panes.is_empty() {
            *self = Layout::default();
            return;
        }
        let count = self.panes.len() as f64;
        for pane in &mut self.panes {
            pane.size += freed / count;
        }
        self.focus = self.index(focused).unwrap_or(0);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Zone {
    Left,
    Center,
    Right,
}

thread_local! {
    static LIVE: OnceCell<web_sys::HtmlElement> = const { OnceCell::new() };
    static SCOPE: RefCell<Option<String>> = const { RefCell::new(None) };
    static SEEN: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
    static RESTORE: RefCell<Option<String>> = const { RefCell::new(None) };
    static DRAG: Cell<Option<(u32, usize)>> = const { Cell::new(None) };
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn save(layout: &Layout) {
    let scope = SCOPE.with(|scope| scope.borrow().clone());
    if let (Some(scope), Some(storage), Ok(json)) =
        (scope, storage(), serde_json::to_string(layout))
    {
        let _ = storage.set_item(&format!("{KEY}{scope}"), &json);
    }
}

fn load(scope: &str) -> Layout {
    storage()
        .and_then(|storage| storage.get_item(&format!("{KEY}{scope}")).ok().flatten())
        .and_then(|json| serde_json::from_str::<Layout>(&json).ok())
        .filter(|layout| layout.focus < layout.panes.len())
        .unwrap_or_default()
}

fn commit(layout: Layout) {
    save(&layout);
    put(state().panes, layout);
}

fn edit(change: impl FnOnce(&mut Layout)) -> Layout {
    let mut layout = state().panes.get_untracked();
    change(&mut layout);
    commit(layout.clone());
    layout
}

pub(crate) fn label(tab: &str) -> String {
    if tab.is_empty() {
        return "Home".into();
    }
    let name = tab.rsplit('/').next().unwrap_or(tab);
    name.strip_suffix(".md").unwrap_or(name).to_string()
}

pub(crate) fn sync(
    scope: String,
    location: Option<String>,
    exists: impl Fn(&str) -> bool,
    loaded: bool,
) {
    let ui = state();
    put(ui.narrow, crate::viewport_width() <= 760.0);
    let fresh = SCOPE.with(|current| current.borrow().as_deref() != Some(scope.as_str()));
    let mut layout = if fresh {
        SCOPE.with(|current| *current.borrow_mut() = Some(scope.clone()));
        SEEN.with(|seen| *seen.borrow_mut() = Some(location.clone()));
        let layout = load(&scope);
        RESTORE.with(|restore| {
            *restore.borrow_mut() = Some(layout.focused().tab()).filter(|tab| !tab.is_empty())
        });
        layout
    } else {
        ui.panes.get_untracked()
    };
    let moved = SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        let moved = seen.as_ref() != Some(&location);
        *seen = Some(location.clone());
        moved
    });
    if moved {
        RESTORE.with(|restore| restore.borrow_mut().take());
        layout.show(location.clone().unwrap_or_default());
    }
    if loaded {
        layout.prune(|tab| exists(tab) || location.as_deref() == Some(tab));
        if let Some(path) = RESTORE.with(|restore| restore.borrow_mut().take())
            && location.is_none()
            && exists(&path)
        {
            set_timeout(
                move || driver().select_entry(&path),
                std::time::Duration::ZERO,
            );
        }
    }
    if ui.panes.with_untracked(|current| *current != layout) {
        commit(layout);
    }
}

fn open(tab: String) {
    let driver = driver();
    let here = driver.0.borrow().selected_path.clone().unwrap_or_default();
    if tab == here {
        return;
    }
    if tab.is_empty() {
        driver.go_home();
    } else {
        driver.select_entry(&tab);
    }
}

fn document() -> web_sys::Document {
    leptos::prelude::document()
}

fn body(id: u32) -> Option<web_sys::Element> {
    document()
        .query_selector(&format!(".pane-body[data-pane-body=\"{id}\"]"))
        .ok()
        .flatten()
}

pub(crate) fn mount_live(live: web_sys::HtmlElement) {
    LIVE.with(|cell| {
        let _ = cell.set(live);
    });
}

fn place_live() {
    let id = state().panes.with_untracked(|layout| layout.focused().id);
    LIVE.with(|live| {
        if let (Some(live), Some(body)) = (live.get(), body(id))
            && live.parent_element().as_ref() != Some(&body)
        {
            let _ = body.append_child(live);
        }
    });
}

fn snapshot(id: u32) {
    let document = document();
    let (Some(live), Some(body)) = (
        document.query_selector(".main-content").ok().flatten(),
        body(id),
    ) else {
        return;
    };
    if let Ok(Some(old)) = body.query_selector(".pane-shot") {
        old.remove();
    }
    let Ok(host) = document.create_element("div") else {
        return;
    };
    host.set_class_name("pane-shot");
    let Ok(root) = host.attach_shadow(&web_sys::ShadowRootInit::new(
        web_sys::ShadowRootMode::Closed,
    )) else {
        return;
    };
    if let Ok(links) = document.query_selector_all("link[rel=stylesheet]") {
        for index in 0..links.length() {
            if let Some(link) = links.item(index).and_then(|link| link.clone_node().ok()) {
                let _ = root.append_child(&link);
            }
        }
    }
    let Ok(clone) = live.clone_node_with_deep(true) else {
        return;
    };
    let clone: web_sys::Element = clone.unchecked_into();
    let _ = clone.set_attribute("inert", "");
    if let (Ok(from), Ok(to)) = (
        live.query_selector_all("canvas"),
        clone.query_selector_all("canvas"),
    ) {
        for index in 0..from.length().min(to.length()) {
            let (Some(canvas), Some(copy)) = (
                from.item(index)
                    .and_then(|node| node.dyn_into::<web_sys::HtmlCanvasElement>().ok()),
                to.item(index)
                    .and_then(|node| node.dyn_into::<web_sys::Element>().ok()),
            ) else {
                continue;
            };
            if let (Ok(url), Ok(image)) = (canvas.to_data_url(), document.create_element("img")) {
                for name in ["class", "style", "width", "height"] {
                    if let Some(value) = copy.get_attribute(name) {
                        let _ = image.set_attribute(name, &value);
                    }
                }
                let _ = image.set_attribute("src", &url);
                let _ = copy.replace_with_with_node_1(&image);
            }
        }
    }
    let _ = root.append_child(&clone);
    let _ = host.set_attribute("style", &format!("--zoom: {}", zoom::get()));
    let _ = body.append_child(&host);
    clone.set_scroll_top(live.scroll_top());
}

fn scroller() -> Option<web_sys::Element> {
    document().query_selector(".main-content").ok().flatten()
}

fn focus(index: usize) {
    let layout = state().panes.get_untracked();
    if index == layout.focus || index >= layout.panes.len() {
        return;
    }
    let current = layout.focused().id;
    snapshot(current);
    let scroll = scroller().map_or(0, |element| element.scroll_top());
    let layout = edit(|layout| {
        layout.panes[layout.focus].zoom = zoom::get();
        layout.panes[layout.focus].scroll = scroll;
        layout.focus = index;
    });
    let pane = layout.focused().clone();
    if let Some(shot) =
        body(pane.id).and_then(|body| body.query_selector(".pane-shot").ok().flatten())
    {
        shot.remove();
    }
    place_live();
    zoom::resume(pane.zoom);
    open(pane.tab());
    set_timeout(
        move || {
            if let Some(element) = scroller() {
                element.set_scroll_top(pane.scroll);
            }
        },
        std::time::Duration::from_millis(180),
    );
}

fn activate(id: u32, tab: usize) {
    let Some(index) = state().panes.with_untracked(|layout| layout.index(id)) else {
        return;
    };
    if state().panes.with_untracked(|layout| layout.focus == index) {
        let layout = edit(|layout| layout.panes[index].active = tab);
        open(layout.focused().tab());
    } else {
        edit(|layout| layout.panes[index].active = tab);
        focus(index);
    }
}

fn close(id: u32, tab: usize) {
    let before = state().panes.get_untracked();
    let Some(index) = before.index(id) else {
        return;
    };
    let focused_id = before.focused().id;
    let mut layout = before.clone();
    layout.take(index, tab);
    if layout.panes.len() == 1 && layout.panes[0].tabs.is_empty() {
        layout.panes[0].tabs.push(String::new());
    }
    layout.drop_empty();
    let lost_focus = layout.index(focused_id).is_none();
    commit(layout.clone());
    if lost_focus {
        place_live();
        zoom::resume(layout.focused().zoom);
    }
    if lost_focus || index == before.focus {
        open(layout.focused().tab());
    }
}

fn split(target: u32, zone: Zone, from: Option<(u32, usize)>) {
    let layout = state().panes.get_untracked();
    let Some(index) = layout.index(target) else {
        return;
    };
    let mut next = layout.clone();
    let path = match from {
        Some((source, tab)) => {
            let Some(source_index) = next.index(source) else {
                return;
            };
            if zone == Zone::Center && source == target {
                return activate(target, tab);
            }
            if zone != Zone::Center && source == target && next.panes[source_index].tabs.len() == 1
            {
                return;
            }
            next.take(source_index, tab)
        }
        None => next.panes[index].tab(),
    };
    let landing = match zone {
        Zone::Center => {
            let pane = &mut next.panes[index];
            pane.tabs.push(path);
            pane.active = pane.tabs.len() - 1;
            pane.id
        }
        Zone::Left | Zone::Right => {
            let id = next.next;
            next.next += 1;
            let half = next.panes[index].size / 2.0;
            next.panes[index].size = half;
            let at = if zone == Zone::Left { index } else { index + 1 };
            next.panes.insert(at, Pane::new(id, path, half));
            if next.focus >= at {
                next.focus += 1;
            }
            id
        }
    };
    let kept = next.focused().id;
    next.drop_empty();
    let lost_focus = next.focused().id != kept;
    commit(next);
    if lost_focus {
        place_live();
    }
    let Some(index) = state().panes.with_untracked(|layout| layout.index(landing)) else {
        return;
    };
    if state().panes.with_untracked(|layout| layout.focus == index) {
        open(
            state()
                .panes
                .with_untracked(|layout| layout.focused().tab()),
        );
    } else {
        focus(index);
    }
}

fn zone_at(event: &web_sys::DragEvent) -> Option<Zone> {
    let target = event
        .current_target()?
        .dyn_into::<web_sys::Element>()
        .ok()?;
    let rect = target.get_bounding_client_rect();
    let x = (f64::from(event.client_x()) - rect.left()) / rect.width().max(1.0);
    Some(if x < 0.3 {
        Zone::Left
    } else if x > 0.7 {
        Zone::Right
    } else {
        Zone::Center
    })
}

fn tab_view(ui: Ui, owner: u32, index: usize, path: String) -> impl IntoView {
    let active = move || {
        ui.panes.with(|layout| {
            layout.index(owner).is_some_and(|pane| {
                layout.panes[pane].active == index && (!ui.narrow.get() || layout.focus == pane)
            })
        })
    };
    let name = label(&path);
    view! {
        <div
            class="pane-tab"
            role="tab"
            draggable="true"
            data-tab-path=path.clone()
            aria-selected=move || bool_str(active())
            title=if path.is_empty() { "Home".to_string() } else { path.clone() }
            on:dragstart=move |event: web_sys::DragEvent| {
                DRAG.with(|drag| drag.set(Some((owner, index))));
                if let Some(data) = event.data_transfer() {
                    let _ = data.set_data("text/plain", &label(&path));
                    data.set_effect_allowed("move");
                }
            }
            on:dragend=move |_| {
                DRAG.with(|drag| drag.set(None));
                ui.drop_zone.set(None);
            }
            on:click=move |_| activate(owner, index)
            on:auxclick=move |event: web_sys::MouseEvent| {
                if event.button() == 1 {
                    close(owner, index);
                }
            }
        >
            {svg(if name == "Home" { "home" } else { "file" }, "icon")}
            <span class="pane-tab-name">{name}</span>
            <button
                class="pane-tab-close"
                aria-label="Close tab"
                title="Close tab"
                on:click=move |event| {
                    event.stop_propagation();
                    close(owner, index);
                }
            >
                {svg("x", "icon")}
            </button>
        </div>
    }
}

fn divider(ui: Ui, right: u32) -> impl IntoView {
    let start = StoredValue::new(None::<(f64, f64, f64, f64, f64)>);
    let resize = move |event: web_sys::PointerEvent| {
        let Some((x, left, right_size, left_px, right_px)) = start.get_value() else {
            return;
        };
        let total_px = (left_px + right_px).max(1.0);
        let pair = left + right_size;
        let share = ((left_px + f64::from(event.client_x()) - x) / total_px)
            .clamp(MIN_SHARE, 1.0 - MIN_SHARE);
        ui.panes.update(|layout| {
            if let Some(index) = layout.index(right).filter(|index| *index > 0) {
                layout.panes[index - 1].size = pair * share;
                layout.panes[index].size = pair * (1.0 - share);
            }
        });
    };
    view! {
        <div
            class="pane-divider"
            role="separator"
            aria-orientation="vertical"
            aria-label="Resize panes"
            on:pointerdown=move |event: web_sys::PointerEvent| {
                let Some(element) = event
                    .current_target()
                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                else {
                    return;
                };
                let _ = element.set_pointer_capture(event.pointer_id());
                let width = |node: Option<web_sys::Element>| {
                    node.map_or(0.0, |node| node.get_bounding_client_rect().width())
                };
                let sizes = ui.panes.with_untracked(|layout| {
                    layout
                        .index(right)
                        .filter(|index| *index > 0)
                        .map(|index| (layout.panes[index - 1].size, layout.panes[index].size))
                });
                if let Some((left, right_size)) = sizes {
                    start.set_value(Some((
                        f64::from(event.client_x()),
                        left,
                        right_size,
                        width(element.previous_element_sibling()),
                        width(element.next_element_sibling()),
                    )));
                }
                event.prevent_default();
            }
            on:pointermove=resize
            on:pointerup=move |_| {
                start.set_value(None);
                save(&ui.panes.get_untracked());
            }
            on:dblclick=move |_| {
                edit(|layout| {
                    if let Some(index) = layout.index(right).filter(|index| *index > 0) {
                        let pair = layout.panes[index - 1].size + layout.panes[index].size;
                        layout.panes[index - 1].size = pair / 2.0;
                        layout.panes[index].size = pair / 2.0;
                    }
                });
            }
        ></div>
    }
}

fn pane_view(ui: Ui, id: u32) -> impl IntoView {
    let index = Memo::new(move |_| ui.panes.with(|layout| layout.index(id)));
    let focused = move || ui.panes.with(|layout| layout.focused().id == id);
    let tabs = Memo::new(move |_| {
        ui.panes.with(|layout| {
            let own = |pane: &Pane| {
                pane.tabs
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(tab, path)| (pane.id, tab, path))
                    .collect::<Vec<_>>()
            };
            if ui.narrow.get() {
                layout.panes.iter().flat_map(own).collect()
            } else {
                layout
                    .index(id)
                    .map(|index| own(&layout.panes[index]))
                    .unwrap_or_default()
            }
        })
    });
    let zone = move || {
        ui.drop_zone
            .with(|zone| zone.filter(|(pane, _)| *pane == id).map(|(_, zone)| zone))
    };
    let dragover = move |event: web_sys::DragEvent| {
        if DRAG.with(Cell::get).is_none() {
            return;
        }
        event.prevent_default();
        put(ui.drop_zone, zone_at(&event).map(|zone| (id, zone)));
    };
    let dropped = move |event: web_sys::DragEvent, zone: Option<Zone>| {
        let Some(from) = DRAG.with(Cell::take) else {
            return;
        };
        event.prevent_default();
        event.stop_propagation();
        ui.drop_zone.set(None);
        split(id, zone.unwrap_or(Zone::Center), Some(from));
    };
    let idle = move || {
        ui.panes.with(|layout| {
            layout
                .index(id)
                .map(|index| label(&layout.panes[index].tab()))
                .unwrap_or_default()
        })
    };
    view! {
        {move || (index.get() != Some(0)).then(|| divider(ui, id))}
        <section
            class="pane"
            class:focused=focused
            data-pane=id
            style:flex-grow=move || {
                ui.panes.with(|layout| {
                    layout.index(id).map_or(1.0, |index| layout.panes[index].size).to_string()
                })
            }
        >
            <div
                class="pane-tabs"
                role="tablist"
                aria-label="Open documents"
                hidden=move || ui.narrow.get() && tabs.with(Vec::len) < 2
                on:dragover=move |event: web_sys::DragEvent| {
                    if DRAG.with(Cell::get).is_some() {
                        event.prevent_default();
                        put(ui.drop_zone, Some((id, Zone::Center)));
                    }
                }
                on:drop=move |event| dropped(event, Some(Zone::Center))
            >
                <For
                    each=move || tabs.get()
                    key=|tab| tab.clone()
                    children=move |(owner, tab, path)| tab_view(ui, owner, tab, path)
                />
                <button
                    class="pane-tab-new"
                    aria-label="New tab"
                    title="New tab"
                    on:click=move |_| {
                        let Some(index) = index.get_untracked() else { return };
                        edit(|layout| {
                            let pane = &mut layout.panes[index];
                            pane.tabs.push(String::new());
                            pane.active = pane.tabs.len() - 1;
                        });
                        if state().panes.with_untracked(|layout| layout.focus == index) {
                            open(String::new());
                        } else {
                            focus(index);
                        }
                    }
                >
                    {svg("plus", "icon")}
                </button>
                <span class="pane-tabs-fill"></span>
                <button
                    class="pane-split-btn"
                    aria-label="Split right"
                    title="Split right"
                    on:click=move |_| split(id, Zone::Right, None)
                >
                    {svg("panel-right", "icon")}
                </button>
            </div>
            <div
                class="pane-body"
                data-pane-body=id
                on:pointerdown=move |_| {
                    if let Some(index) = index.get_untracked() {
                        focus(index);
                    }
                }
                on:dragover=dragover
                on:dragleave=move |_| ui.drop_zone.set(None)
                on:drop=move |event: web_sys::DragEvent| {
                    let zone = zone_at(&event);
                    dropped(event, zone)
                }
            >
                <div class="pane-idle">
                    <strong>{idle}</strong>
                    <span>"Click to open"</span>
                </div>
                {move || zone().map(|zone| view! {
                    <div class="pane-drop" data-zone=match zone {
                        Zone::Left => "left",
                        Zone::Center => "center",
                        Zone::Right => "right",
                    }></div>
                })}
            </div>
        </section>
    }
}

pub(crate) fn view(ui: Ui) -> impl IntoView {
    let ids = Memo::new(move |_| {
        ui.panes
            .with(|layout| layout.panes.iter().map(|pane| pane.id).collect::<Vec<_>>())
    });
    Effect::new(move |_| {
        ids.track();
        ui.panes.with(|layout| layout.focus);
        place_live();
    });
    view! {
        <div class="panes" class:narrow=move || ui.narrow.get() class:split=move || ids.with(|ids| ids.len() > 1)>
            <For each=move || ids.get() key=|id| *id children=move |id| pane_view(ui, id) />
        </div>
    }
}
