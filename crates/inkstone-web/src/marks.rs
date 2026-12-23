use std::collections::BTreeMap;

use inkstone_core::document::{InkstoneDocument, MarkStyle};
use inkstone_core::{BlockId, MarkId};
use leptos::prelude::*;

use crate::{
    page_surface::{PageSurface, TextLine},
    ui::{Ui, driver},
};
use inkstone_client::text_sync::TextClientState;

const FRESH_MS: f64 = 10_000.0;

#[derive(Clone, PartialEq)]
pub(crate) struct Drawn {
    id: MarkId,
    style: MarkStyle,
    color: String,
    author: String,
    quote: String,
    created_at_ms: i64,
    paths: Vec<(String, f64)>,
}

struct Wobble(u64);

impl Wobble {
    fn next(&mut self, spread: f64) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 % 2001) as f64 / 1000.0 - 1.0) * spread
    }
}

fn smooth(points: &[(f64, f64)]) -> String {
    let mut path = format!("M{:.1} {:.1}", points[0].0, points[0].1);
    for pair in points[1..].windows(2) {
        let (a, b) = (pair[0], pair[1]);
        path += &format!(
            "Q{:.1} {:.1} {:.1} {:.1}",
            a.0,
            a.1,
            (a.0 + b.0) / 2.0,
            (a.1 + b.1) / 2.0
        );
    }
    let last = points[points.len() - 1];
    path + &format!("L{:.1} {:.1}", last.0, last.1)
}

fn outline(lines: &[TextLine]) -> Option<Vec<(f64, f64)>> {
    let h = lines.first()?.h;
    let mut rows = lines
        .iter()
        .map(|line| (line.x - h * 0.3, line.x + line.w + h * 0.3))
        .collect::<Vec<_>>();
    for i in 1..rows.len() {
        let (above, below) = (rows[i - 1], rows[i]);
        if above.1.min(below.1) - above.0.max(below.0) < h {
            return None;
        }
        if (above.0 - below.0).abs() < h {
            rows[i].0 = above.0.min(below.0);
            rows[i - 1].0 = rows[i].0;
        }
        if (above.1 - below.1).abs() < h {
            rows[i].1 = above.1.max(below.1);
            rows[i - 1].1 = rows[i].1;
        }
    }
    let last = lines.last()?;
    let mut edges = vec![lines[0].y - h * 0.15];
    edges.extend(
        lines
            .windows(2)
            .map(|pair| (pair[0].y + pair[0].h + pair[1].y) / 2.0),
    );
    edges.push(last.y + last.h + h * 0.15);
    let mut corners = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        corners.extend([(row.1, edges[i]), (row.1, edges[i + 1])]);
    }
    for (i, row) in rows.iter().enumerate().rev() {
        corners.extend([(row.0, edges[i + 1]), (row.0, edges[i])]);
    }
    corners.dedup();
    Some(corners)
}

fn encircle(lines: &[TextLine], wobble: &mut Wobble) -> Option<(String, f64)> {
    let corners = outline(lines)?;
    let h = lines[0].h;
    let (left, right) = (corners[corners.len() - 1], corners[0]);
    let along = |t: f64| (left.0 + (right.0 - left.0) * t, left.1);
    let mut route = vec![along(0.3)];
    route.extend(corners);
    route.push(along(0.45));
    let mut points = vec![route[0]];
    for (i, pair) in route.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        let length = (b.0 - a.0).hypot(b.1 - a.1).max(0.1);
        let cut = (h * 0.4).min(length / 2.0) / length;
        let from = if i == 0 { 0.0 } else { cut };
        let to = if i + 2 == route.len() { 1.0 } else { 1.0 - cut };
        let steps = (length / 80.0).ceil() as usize;
        points.extend((0..=steps).map(|step| {
            let t = from + (to - from) * step as f64 / steps as f64;
            (
                a.0 + (b.0 - a.0) * t + wobble.next(0.8),
                a.1 + (b.1 - a.1) * t + wobble.next(0.8),
            )
        }));
    }
    Some((smooth(&points), 2.2))
}

fn strokes(style: MarkStyle, lines: Vec<TextLine>, wobble: &mut Wobble) -> Vec<(String, f64)> {
    if style == MarkStyle::Circle && lines.len() > 1 {
        if let Some(path) = encircle(&lines, wobble) {
            return vec![path];
        }
    }
    lines
        .into_iter()
        .map(|line| stroke(style, line, wobble))
        .collect()
}

fn stroke(style: MarkStyle, line: TextLine, wobble: &mut Wobble) -> (String, f64) {
    let TextLine { x, y, w, h } = line;
    if style == MarkStyle::Circle {
        let (rx, ry) = (w / 2.0 + h * 0.45, h * 0.68);
        let points = (0..=14)
            .map(|step| {
                let angle = (step as f64 * 27.0 - 115.0).to_radians();
                let grow = 1.0 + step as f64 * 0.006 + wobble.next(0.03);
                (
                    x + w / 2.0 + rx * grow * angle.cos(),
                    y + h / 2.0 + ry * grow * angle.sin(),
                )
            })
            .collect::<Vec<_>>();
        return (smooth(&points), 2.2);
    }
    let (level, width, drift) = match style {
        MarkStyle::Highlight | MarkStyle::Comment => (0.54, h * 0.82, 0.6),
        MarkStyle::Strike => (0.56, 2.0, 1.2),
        _ => (0.98, 2.2, 1.1),
    };
    let steps = (w / 60.0).ceil().clamp(2.0, 12.0) as usize;
    let points = (0..=steps)
        .map(|step| {
            (
                x + w * step as f64 / steps as f64,
                y + h * level + wobble.next(drift),
            )
        })
        .collect::<Vec<_>>();
    (smooth(&points), width)
}

pub(crate) fn draw(
    page: &PageSurface,
    doc: &InkstoneDocument,
    text: Option<&TextClientState>,
    editing: Option<BlockId>,
) -> Vec<Drawn> {
    let source = editing
        .filter(|_| !doc.marks.is_empty())
        .and_then(|block| Some((block, page.source_text(block)?)));
    let editing = source.as_ref().map(|(block, source)| (*block, source));
    let mut drawn = doc
        .marks
        .iter()
        .filter_map(|(id, mark)| {
            let (quote, lines) = page.mark_lines(doc, text?, editing, mark)?;
            let mut wobble = Wobble(id.as_u128() as u64 | 1);
            Some(Drawn {
                id: *id,
                style: mark.style,
                color: mark.color.clone(),
                author: mark.author.clone().unwrap_or_default(),
                quote,
                created_at_ms: mark.created_at_ms,
                paths: strokes(mark.style, lines, &mut wobble),
            })
        })
        .collect::<Vec<_>>();
    drawn.sort_by_key(|mark| (mark.created_at_ms, mark.id));
    drawn
}

fn class(style: MarkStyle) -> &'static str {
    match style {
        MarkStyle::Highlight => "highlight",
        MarkStyle::Underline => "underline",
        MarkStyle::Circle => "circle",
        MarkStyle::Strike => "strike",
        MarkStyle::Comment => "comment",
    }
}

pub(crate) fn layer(marks: Signal<Vec<Drawn>>) -> impl IntoView {
    view! {
        <svg class="mark-layer" aria-hidden="true">
            <For each=move || marks.get() key=|mark| mark.id let:mark>
                {
                    let id = mark.id;
                    let fresh = js_sys::Date::now() - (mark.created_at_ms as f64) < FRESH_MS;
                    let paths = Memo::new(move |_| {
                        marks.with(|marks| {
                            marks
                                .iter()
                                .find(|mark| mark.id == id)
                                .map(|mark| mark.paths.clone())
                                .unwrap_or_default()
                        })
                    });
                    view! {
                        <g
                            class=format!("mark {}{}", class(mark.style), if fresh { " fresh" } else { "" })
                            data-mark-id=id.to_string()
                            data-color=mark.color
                        >
                            {move || {
                                paths
                                    .get()
                                    .into_iter()
                                    .map(|(d, width)| {
                                        view! { <path d=d stroke-width=width pathLength="1"></path> }
                                    })
                                    .collect_view()
                            }}
                        </g>
                    }
                }
            </For>
        </svg>
    }
}

fn remove(ids: Vec<MarkId>) {
    driver().remove_marks(&ids);
}

pub(crate) fn list(marks: Signal<Vec<Drawn>>, can_edit: Signal<bool>) -> impl IntoView {
    move || {
        let mut groups = BTreeMap::<String, Vec<Drawn>>::new();
        for mark in marks.get() {
            if mark.style != MarkStyle::Comment {
                groups.entry(mark.author.clone()).or_default().push(mark);
            }
        }
        groups
            .into_iter()
            .map(|(author, rows)| {
                let all = rows.iter().map(|mark| mark.id).collect::<Vec<_>>();
                let label = format!("Remove all marks by {author}");
                view! {
                    <div class="mark-list-head">
                        <span>{format!("Marks by {author}")}</span>
                        {can_edit.get().then(|| view! {
                            <button
                                class="mark-remove"
                                aria-label=label
                                on:click=move |_| remove(all.clone())
                            >
                                "Remove all"
                            </button>
                        })}
                    </div>
                    {rows
                        .into_iter()
                        .map(|mark| {
                            let id = mark.id;
                            let label = format!("Remove {} on {}", class(mark.style), mark.quote);
                            view! {
                                <div class="mark-list-item" data-color=mark.color>
                                    <span class="mark-quote">{mark.quote}</span>
                                    {can_edit.get().then(|| view! {
                                        <button
                                            class="mark-remove"
                                            aria-label=label
                                            on:click=move |_| remove(vec![id])
                                        >
                                            "Remove"
                                        </button>
                                    })}
                                </div>
                            }
                        })
                        .collect_view()}
                }
            })
            .collect_view()
    }
}

pub(crate) fn drawn(ui: Ui) -> Signal<Vec<Drawn>> {
    Memo::new(move |_| ui.comments.with(|pins| pins.marks.clone())).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(x: f64, y: f64, w: f64) -> TextLine {
        TextLine { x, y, w, h: 20.0 }
    }

    #[test]
    fn a_circle_over_wrapped_lines_is_one_loop() {
        let lines = vec![
            line(200.0, 0.0, 150.0),
            line(0.0, 30.0, 345.0),
            line(0.0, 60.0, 60.0),
        ];
        let corners = outline(&lines).unwrap();
        let steps = corners
            .iter()
            .filter(|c| c.1 == 25.0 || c.1 == 55.0)
            .count();
        assert_eq!(steps, 6);
        assert_eq!(strokes(MarkStyle::Circle, lines, &mut Wobble(1)).len(), 1);
    }

    #[test]
    fn a_circle_whose_lines_do_not_meet_stays_in_parts() {
        let lines = vec![line(300.0, 0.0, 50.0), line(0.0, 30.0, 60.0)];
        assert!(outline(&lines).is_none());
        assert_eq!(strokes(MarkStyle::Circle, lines, &mut Wobble(1)).len(), 2);
    }
}
