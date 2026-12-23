use inkstone_client::page_text::fuzzy;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::page_export::ExportFormat;
use crate::prefs::{recent, remember};
use crate::theme::{self, ThemePreference};
use crate::ui::{autofocus, driver, refresh, state};

const RECENT: &str = "inkstone-recent-commands";

#[derive(Clone)]
struct Row {
    id: String,
    label: String,
    detail: String,
    icon: &'static str,
    key: &'static str,
}

fn row(id: &str, label: &str, icon: &'static str, key: &'static str) -> Row {
    Row {
        id: id.into(),
        label: label.into(),
        detail: String::new(),
        icon,
        key,
    }
}

fn commands() -> Vec<Row> {
    let driver = driver();
    let inner = driver.0.borrow();
    let edit = crate::can_edit_workspace(&inner);
    let note = inner.selected_path.is_some();
    let member = inner.public_view.is_none();
    let mut rows = Vec::new();
    if edit {
        rows.push(row("note", "New note", "plus", "N"));
        rows.push(row("board", "New board", "board", "B"));
        rows.push(row("today", "Today's note", "calendar", "T"));
    }
    if edit && note {
        rows.push(row("pen", "Turn pen on or off", "pen", "P"));
        rows.push(row("finger", "Draw with finger on or off", "hand", ""));
    }
    if member && !inner.local_mode && inner.guest_name.is_none() {
        rows.push(row("share", "Share this vault", "users", "S"));
    }
    for format in ExportFormat::ALL {
        if note || format == ExportFormat::Vault {
            let id = format!("export:{}", format.key());
            rows.push(row(&id, &format!("Export: {}", format.title()), "copy", ""));
        }
    }
    for theme in ["system", "light", "dark", "paper", "midnight"] {
        let mut label = format!("Theme: {theme}");
        label[7..8].make_ascii_uppercase();
        rows.push(row(&format!("theme:{theme}"), &label, "moon", ""));
    }
    if member {
        rows.push(row("settings", "Settings", "settings", ","));
    }
    rows
}

fn notes() -> Vec<Row> {
    let driver = driver();
    let inner = driver.0.borrow();
    let note = |path: &str| {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        Row {
            id: format!("open:{path}"),
            label: name.strip_suffix(".md").unwrap_or(name).into(),
            detail: folder.into(),
            icon: "notebook",
            key: "",
        }
    };
    let paths = inner
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .filter(|path| path.ends_with(".md"))
        .collect::<Vec<_>>();
    let used = inner
        .recent_notes
        .iter()
        .map(String::as_str)
        .filter(|path| paths.contains(path));
    let mut all = used.map(note).collect::<Vec<_>>();
    all.extend(
        paths
            .iter()
            .filter(|path| !inner.recent_notes.iter().any(|used| used == *path))
            .map(|path| note(path)),
    );
    all
}

fn matches(query: &str, commands: &[Row], notes: &[Row]) -> Vec<Row> {
    let query = query.trim();
    let used = recent(RECENT);
    let place = |row: &Row| {
        used.iter()
            .position(|id| *id == row.id)
            .unwrap_or(usize::MAX)
    };
    if query.is_empty() {
        let recent_notes = driver().0.borrow().recent_notes.len().min(5);
        let mut first = commands
            .iter()
            .filter(|row| place(row) < 3)
            .cloned()
            .collect::<Vec<_>>();
        first.sort_by_key(place);
        first.extend(notes.iter().take(recent_notes).cloned());
        first.extend(commands.iter().filter(|row| place(row) >= 3).cloned());
        return first;
    }
    let mut found = commands
        .iter()
        .chain(notes)
        .filter_map(|row| {
            let score = fuzzy(query, &row.label).or_else(|| {
                fuzzy(query, &format!("{} {}", row.detail, row.label)).map(|s| s / 2)
            })?;
            Some(((std::cmp::Reverse(score), place(row)), row.clone()))
        })
        .collect::<Vec<_>>();
    found.sort_by_key(|(key, _)| *key);
    let mut found = found.into_iter().map(|(_, row)| row).collect::<Vec<_>>();
    let hits = crate::search::rank_results(&driver().0.borrow().search_documents, query);
    for hit in hits {
        let id = format!("open:{}", hit.path);
        if let Some(note) = notes.iter().find(|note| note.id == id)
            && !found.iter().any(|row| row.id == id)
        {
            found.push(Row {
                detail: hit.snippet.unwrap_or_default(),
                ..note.clone()
            });
        }
    }
    found.truncate(30);
    if found.is_empty() && commands.iter().any(|row| row.id == "note") {
        found.push(row(
            &format!("create:{query}"),
            &format!("Create note named “{query}”"),
            "plus",
            "",
        ));
    }
    found
}

fn page_ink(kind: &str, tool: Option<&str>) {
    let Ok(action) = document().create_element("button") else {
        return;
    };
    let _ = action.set_attribute("data-page-ink", kind);
    if let Some(tool) = tool {
        let _ = action.set_attribute("data-tool", tool);
    }
    driver().page_ink_action(&action);
}

fn run(id: &str) {
    if !id.starts_with("open:") && !id.starts_with("create:") {
        remember(RECENT, id);
    }
    match id.split_once(':') {
        Some(("open", path)) => {
            state().reveal(path);
            driver().select_entry(path);
        }
        Some(("create", name)) => crate::home::new_file(name, false),
        Some(("theme", name)) => theme::persist_and_apply(ThemePreference::parse(name)),
        Some(("export", key)) => {
            if let Some(format) = ExportFormat::ALL.into_iter().find(|f| f.key() == key) {
                driver().export(format);
            }
        }
        _ => match id {
            "note" => crate::home::new_note(false),
            "board" => crate::home::new_note(true),
            "today" => crate::home::today_note(),
            "share" => crate::settings::open(true),
            "settings" => crate::settings::open(false),
            "finger" => page_ink("finger", None),
            "pen" => {
                let (on, tool) = {
                    let driver = driver();
                    let inner = driver.0.borrow();
                    (inner.ink_mode, inner.ink_tool.clone())
                };
                if on {
                    page_ink("type", None);
                } else if crate::page_driver::tool_draws(&tool) {
                    page_ink("tool", Some(&tool));
                } else {
                    page_ink("tool", Some("pen"));
                }
            }
            _ => {}
        },
    }
}

pub(crate) fn shortcut(event: &web_sys::KeyboardEvent) -> bool {
    if !event.alt_key() || event.ctrl_key() || event.meta_key() {
        return false;
    }
    let id = match event.code().as_str() {
        "KeyN" => "note",
        "KeyB" => "board",
        "KeyT" => "today",
        "KeyP" => "pen",
        "KeyS" => "share",
        "Comma" => "settings",
        _ => return false,
    };
    if driver().0.borrow().settings_open || !commands().iter().any(|row| row.id == id) {
        return false;
    }
    close(false);
    run(id);
    true
}

thread_local! {
    static OPENER: std::cell::RefCell<Option<web_sys::HtmlElement>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn toggle() {
    if state().palette.get_untracked() {
        return close(true);
    }
    let active = document()
        .active_element()
        .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok());
    OPENER.set(active);
    state().palette.set(true);
    refresh();
}

pub(crate) fn close(restore: bool) {
    let opener = OPENER.take();
    if !state().palette.get_untracked() {
        return;
    }
    state().palette.set(false);
    refresh();
    if restore && let Some(opener) = opener {
        let _ = opener.focus();
    }
}

pub(crate) fn view() -> impl IntoView {
    move || state().palette.get().then(panel)
}

fn panel() -> impl IntoView {
    let query = RwSignal::new(String::new());
    let selected = RwSignal::new(0usize);
    let (commands, notes) = (commands(), notes());
    let rows =
        Memo::new_owning(move |_| (query.with(|query| matches(query, &commands, &notes)), true));
    let pick = move |id: String| {
        close(!id.starts_with("open:"));
        run(&id);
    };
    let keydown = move |event: web_sys::KeyboardEvent| {
        let count = rows.with_untracked(Vec::len);
        let step = match event.key().as_str() {
            "ArrowDown" => 1,
            "ArrowUp" => count.saturating_sub(1),
            "Enter" => {
                event.prevent_default();
                if let Some(row) =
                    rows.with_untracked(|rows| rows.get(selected.get_untracked()).cloned())
                {
                    pick(row.id);
                }
                return;
            }
            "Escape" => {
                event.prevent_default();
                event.stop_propagation();
                return close(true);
            }
            "Tab" => return event.prevent_default(),
            _ => return,
        };
        event.prevent_default();
        if count > 0 {
            selected.update(|index| *index = (*index + step) % count);
        }
        if let Ok(Some(option)) =
            document().query_selector(&format!("#palette-{}", selected.get_untracked()))
        {
            let options = web_sys::ScrollIntoViewOptions::new();
            options.set_block(web_sys::ScrollLogicalPosition::Nearest);
            option.scroll_into_view_with_scroll_into_view_options(&options);
        }
    };
    view! {
        <div class="palette-backdrop" on:click=|event| {
            if event.target() == event.current_target() {
                close(true);
            }
        }>
            <div class="palette" role="dialog" aria-modal="true" aria-label="Search and commands">
                <div class="palette-head">
                    <input
                        class="palette-input"
                        node_ref=autofocus()
                        type="text"
                        role="combobox"
                        aria-expanded="true"
                        aria-controls="palette-list"
                        aria-activedescendant=move || format!("palette-{}", selected.get())
                        aria-label="Search notes or type a command"
                        placeholder="Search notes or type a command"
                        autocomplete="off"
                        enterkeyhint="go"
                        on:input=move |event| {
                            selected.set(0);
                            query.set(event_target_value(&event));
                        }
                        on:keydown=keydown
                    />
                    <button class="palette-close text-btn" on:click=|_| close(true)>"Close"</button>
                </div>
                <div class="palette-list" id="palette-list" role="listbox" aria-label="Results">
                    {move || rows.get().into_iter().enumerate().map(|(index, row)| {
                        let id = row.id.clone();
                        view! {
                            <button
                                type="button"
                                tabindex="-1"
                                class="palette-row"
                                id=format!("palette-{index}")
                                role="option"
                                data-command=row.id
                                aria-selected=move || crate::ui::bool_str(selected.get() == index)
                                on:mousemove=move |_| selected.set(index)
                                on:click=move |_| pick(id.clone())
                            >
                                {crate::icons::svg(row.icon, "icon")}
                                <span class="palette-label">{row.label}</span>
                                <span class="palette-detail">{row.detail}</span>
                                {(!row.key.is_empty()).then(|| view! {
                                    <span class="kbd">{format!("{}{}", alt(), row.key)}</span>
                                })}
                            </button>
                        }
                    }).collect_view()}
                </div>
            </div>
        </div>
    }
}

fn alt() -> &'static str {
    let apple = web_sys::window()
        .and_then(|window| window.navigator().platform().ok())
        .is_some_and(|platform| platform.starts_with("Mac") || platform.starts_with("iP"));
    if apple { "⌥" } else { "Alt+" }
}
