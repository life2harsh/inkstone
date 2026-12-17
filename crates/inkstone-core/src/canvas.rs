use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::doc_ops::{ApplyError, DocumentOp};
use crate::document::InkstoneDocument;
use crate::ids::ItemId;

pub const KIND_KEY: &str = "kind";
pub const BOARD_KIND: &str = "board";
pub const MAX_ITEM_TEXT: usize = 20_000;
const MAX_EXTENT: f32 = 1.0e7;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Sticky,
    Text,
    Rect,
    Ellipse,
    Diamond,
    Connector,
    Note,
    Image,
    Arrow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasItem {
    pub kind: ItemKind,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub z: f64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub color: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub link: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<(ItemId, ItemId)>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rot: f32,
}

fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rot: Option<f32>,
}

fn coord_ok(value: f32) -> bool {
    value.is_finite() && value.abs() <= MAX_EXTENT
}

fn size_ok(value: f32) -> bool {
    coord_ok(value) && value >= 0.0
}

impl CanvasItem {
    pub fn new(kind: ItemKind, x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            kind,
            x,
            y,
            w,
            h,
            z: 0.0,
            text: String::new(),
            color: String::new(),
            link: String::new(),
            ends: None,
            rot: 0.0,
        }
    }

    fn valid(&self) -> bool {
        let line = self.kind == ItemKind::Arrow;
        coord_ok(self.x)
            && coord_ok(self.y)
            && (size_ok(self.w) || line && coord_ok(self.w))
            && (size_ok(self.h) || line && coord_ok(self.h))
            && self.rot.is_finite()
            && self.z.is_finite()
            && self.text.len() <= MAX_ITEM_TEXT
            && (self.kind == ItemKind::Connector) == self.ends.is_some()
    }
}

impl CanvasItem {
    pub fn is_line(&self) -> bool {
        matches!(self.kind, ItemKind::Connector | ItemKind::Arrow)
    }
}

impl ItemPatch {
    pub fn apply(&self, item: &mut CanvasItem) {
        let set = |slot: &mut f32, value: Option<f32>| {
            if let Some(value) = value {
                *slot = value;
            }
        };
        set(&mut item.x, self.x);
        set(&mut item.y, self.y);
        set(&mut item.w, self.w);
        set(&mut item.h, self.h);
        set(&mut item.rot, self.rot);
        item.z = self.z.unwrap_or(item.z);
        if let Some(text) = &self.text {
            item.text.clone_from(text);
        }
        if let Some(color) = &self.color {
            item.color.clone_from(color);
        }
    }

    pub fn capture(&self, item: &CanvasItem) -> ItemPatch {
        ItemPatch {
            x: self.x.map(|_| item.x),
            y: self.y.map(|_| item.y),
            w: self.w.map(|_| item.w),
            h: self.h.map(|_| item.h),
            z: self.z.map(|_| item.z),
            text: self.text.as_ref().map(|_| item.text.clone()),
            color: self.color.as_ref().map(|_| item.color.clone()),
            rot: self.rot.map(|_| item.rot),
        }
    }

    fn valid(&self) -> bool {
        [self.x, self.y, self.w, self.h, self.rot]
            .into_iter()
            .flatten()
            .all(coord_ok)
            && self.z.is_none_or(f64::is_finite)
            && self.text.as_ref().is_none_or(|t| t.len() <= MAX_ITEM_TEXT)
    }
}

impl InkstoneDocument {
    pub fn is_board(&self) -> bool {
        self.metadata.get(KIND_KEY).map(String::as_str) == Some(BOARD_KIND)
    }

    pub fn next_item_z(&self) -> f64 {
        self.items.values().map(|item| item.z).fold(0.0, f64::max) + 1.0
    }
}

fn attached(doc: &InkstoneDocument, ids: &BTreeSet<ItemId>) -> BTreeSet<ItemId> {
    let mut all = ids.clone();
    all.extend(doc.items.iter().filter_map(|(id, item)| {
        item.ends
            .filter(|(a, b)| ids.contains(a) || ids.contains(b))
            .map(|_| *id)
    }));
    all.retain(|id| doc.items.contains_key(id));
    all
}

fn reject(strict: bool, skipped: &mut usize, reason: String) -> Result<(), ApplyError> {
    if strict {
        return Err(ApplyError::InvalidItem(reason));
    }
    *skipped += 1;
    Ok(())
}

pub(crate) fn apply_item_op(
    doc: &mut InkstoneDocument,
    op: DocumentOp,
    strict: bool,
) -> Result<usize, ApplyError> {
    let mut skipped = 0;
    match op {
        DocumentOp::PutItems { items } => {
            let node = |id: &ItemId| {
                items
                    .get(id)
                    .or(doc.items.get(id))
                    .is_some_and(|item| !item.is_line() && item.valid())
            };
            let mut accepted = Vec::with_capacity(items.len());
            for (id, item) in &items {
                let ends_ok = item
                    .ends
                    .is_none_or(|(a, b)| a != *id && b != *id && node(&a) && node(&b));
                if item.valid() && ends_ok {
                    accepted.push(*id);
                } else {
                    reject(strict, &mut skipped, format!("item {id} is invalid"))?;
                }
            }
            let mut items = items;
            for id in accepted {
                if let Some(item) = items.remove(&id) {
                    doc.items.insert(id, item);
                }
            }
        }
        DocumentOp::PatchItems { patches } => {
            let fits = |item: &CanvasItem, patch: &ItemPatch| {
                let mut next = item.clone();
                patch.apply(&mut next);
                patch.valid() && next.valid()
            };
            for (id, patch) in &patches {
                match doc.items.get(id) {
                    None => reject(strict, &mut skipped, format!("item {id} not found"))?,
                    Some(item) if !fits(item, patch) => {
                        reject(strict, &mut skipped, format!("patch for {id} is invalid"))?
                    }
                    _ => {}
                }
            }
            for (id, patch) in patches {
                if let Some(item) = doc.items.get_mut(&id).filter(|item| fits(item, &patch)) {
                    patch.apply(item);
                }
            }
        }
        DocumentOp::DeleteItems { ids } => {
            for id in attached(doc, &ids.into_iter().collect()) {
                doc.items.remove(&id);
            }
        }
        DocumentOp::SetMetadata { key, value } => {
            if key.is_empty() || key.len() > 64 || value.as_ref().is_some_and(|v| v.len() > 1024) {
                reject(strict, &mut skipped, "metadata entry is invalid".into())?;
                return Ok(skipped);
            }
            match value {
                Some(value) => doc.metadata.insert(key, value),
                None => doc.metadata.remove(&key),
            };
        }
        _ => unreachable!("not a canvas op"),
    }
    Ok(skipped)
}

pub fn invert(doc: &InkstoneDocument, op: &DocumentOp) -> Vec<DocumentOp> {
    let restore = |ids: &mut dyn Iterator<Item = ItemId>| -> BTreeMap<ItemId, CanvasItem> {
        ids.filter_map(|id| doc.items.get(&id).map(|item| (id, item.clone())))
            .collect()
    };
    let mut undo = Vec::new();
    match op {
        DocumentOp::PutItems { items } => {
            let created = items
                .keys()
                .filter(|id| !doc.items.contains_key(id))
                .copied()
                .collect::<Vec<_>>();
            if !created.is_empty() {
                undo.push(DocumentOp::DeleteItems { ids: created });
            }
            let previous = restore(&mut items.keys().copied());
            if !previous.is_empty() {
                undo.push(DocumentOp::PutItems { items: previous });
            }
        }
        DocumentOp::PatchItems { patches } => {
            let patches = patches
                .iter()
                .filter_map(|(id, patch)| doc.items.get(id).map(|item| (*id, patch.capture(item))))
                .collect::<BTreeMap<_, _>>();
            if !patches.is_empty() {
                undo.push(DocumentOp::PatchItems { patches });
            }
        }
        DocumentOp::DeleteItems { ids } => {
            let items = restore(&mut attached(doc, &ids.iter().copied().collect()).into_iter());
            if !items.is_empty() {
                undo.push(DocumentOp::PutItems { items });
            }
        }
        DocumentOp::SetMetadata { key, .. } => undo.push(DocumentOp::SetMetadata {
            key: key.clone(),
            value: doc.metadata.get(key).cloned(),
        }),
        _ => {}
    }
    undo
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_ops::{DocumentUpdate, ReplayOutcome, apply_update, sequenced_replay};
    use crate::ids::{DocId, UpdateId};

    fn update(doc_id: DocId, op: DocumentOp) -> DocumentUpdate {
        DocumentUpdate {
            version: op.update_version(),
            update_id: UpdateId::new_v4(),
            doc_id,
            applied_at_ms: 1,
            op,
        }
    }

    fn apply(doc: &mut InkstoneDocument, op: DocumentOp) -> Result<(), ApplyError> {
        apply_update(doc, update(doc.id, op))
    }

    fn replay(doc: &mut InkstoneDocument, op: DocumentOp) -> ReplayOutcome {
        sequenced_replay(doc, update(doc.id, op))
    }

    fn sticky(x: f32) -> CanvasItem {
        CanvasItem::new(ItemKind::Sticky, x, 0.0, 200.0, 200.0)
    }

    fn connector(a: ItemId, b: ItemId) -> CanvasItem {
        CanvasItem {
            ends: Some((a, b)),
            ..CanvasItem::new(ItemKind::Connector, 0.0, 0.0, 0.0, 0.0)
        }
    }

    fn put(items: Vec<(ItemId, CanvasItem)>) -> DocumentOp {
        DocumentOp::PutItems {
            items: items.into_iter().collect(),
        }
    }

    fn patch(id: ItemId, patch: ItemPatch) -> DocumentOp {
        DocumentOp::PatchItems {
            patches: [(id, patch)].into(),
        }
    }

    fn board_with(items: Vec<(ItemId, CanvasItem)>) -> InkstoneDocument {
        let mut doc = InkstoneDocument::new(DocId::new_v4());
        apply(&mut doc, put(items)).unwrap();
        doc
    }

    fn json(doc: &InkstoneDocument) -> String {
        serde_json::to_string(doc).unwrap()
    }

    #[test]
    fn put_patch_delete_round_trip() {
        let (a, b) = (ItemId::new_v4(), ItemId::new_v4());
        let mut doc = board_with(vec![(a, sticky(0.0)), (b, sticky(300.0))]);
        apply(
            &mut doc,
            patch(
                a,
                ItemPatch {
                    text: Some("hello".into()),
                    x: Some(40.0),
                    ..Default::default()
                },
            ),
        )
        .unwrap();
        assert_eq!(doc.items[&a].text, "hello");
        assert_eq!(doc.items[&a].x, 40.0);
        apply(&mut doc, DocumentOp::DeleteItems { ids: vec![b] }).unwrap();
        assert_eq!(doc.items.len(), 1);
        let back: InkstoneDocument = serde_json::from_str(&json(&doc)).unwrap();
        assert_eq!(back.items, doc.items);
    }

    #[test]
    fn documents_without_items_still_load() {
        let doc = InkstoneDocument::new(DocId::new_v4());
        let text = json(&doc);
        assert!(!text.contains("items"));
        let back: InkstoneDocument = serde_json::from_str(&text).unwrap();
        assert!(back.items.is_empty() && !back.is_board());
    }

    #[test]
    fn concurrent_patches_to_different_fields_commute() {
        let a = ItemId::new_v4();
        let base = board_with(vec![(a, sticky(0.0))]);
        let moved = patch(
            a,
            ItemPatch {
                x: Some(500.0),
                y: Some(80.0),
                ..Default::default()
            },
        );
        let typed = patch(
            a,
            ItemPatch {
                text: Some("plan".into()),
                ..Default::default()
            },
        );
        let (mut left, mut right) = (base.clone(), base);
        assert_eq!(replay(&mut left, moved.clone()), ReplayOutcome::Applied);
        assert_eq!(replay(&mut left, typed.clone()), ReplayOutcome::Applied);
        assert_eq!(replay(&mut right, typed), ReplayOutcome::Applied);
        assert_eq!(replay(&mut right, moved), ReplayOutcome::Applied);
        assert_eq!(left.items, right.items);
        assert_eq!(left.items[&a].text, "plan");
        assert_eq!(left.items[&a].x, 500.0);
    }

    #[test]
    fn same_field_is_last_sequenced_writer_wins_on_every_replica() {
        let a = ItemId::new_v4();
        let base = board_with(vec![(a, sticky(0.0))]);
        let ops = [10.0, 20.0].map(|x| {
            patch(
                a,
                ItemPatch {
                    x: Some(x),
                    ..Default::default()
                },
            )
        });
        let (mut left, mut right) = (base.clone(), base);
        for op in &ops {
            replay(&mut left, op.clone());
            replay(&mut right, op.clone());
        }
        assert_eq!(json(&left), json(&right));
        assert_eq!(left.items[&a].x, 20.0);
    }

    #[test]
    fn delete_wins_over_concurrent_edit_in_either_order() {
        let a = ItemId::new_v4();
        let base = board_with(vec![(a, sticky(0.0))]);
        let edit = patch(
            a,
            ItemPatch {
                text: Some("late".into()),
                ..Default::default()
            },
        );
        let delete = DocumentOp::DeleteItems { ids: vec![a] };
        let mut first = base.clone();
        replay(&mut first, edit.clone());
        replay(&mut first, delete.clone());
        let mut second = base;
        replay(&mut second, delete);
        assert!(matches!(
            replay(&mut second, edit),
            ReplayOutcome::Adjusted { .. }
        ));
        assert!(first.items.is_empty() && second.items.is_empty());
    }

    #[test]
    fn connectors_follow_their_endpoints() {
        let (a, b, c) = (ItemId::new_v4(), ItemId::new_v4(), ItemId::new_v4());
        let mut doc = board_with(vec![(a, sticky(0.0)), (b, sticky(400.0))]);
        apply(&mut doc, put(vec![(c, connector(a, b))])).unwrap();
        apply(&mut doc, DocumentOp::DeleteItems { ids: vec![b] }).unwrap();
        assert!(!doc.items.contains_key(&c));
    }

    #[test]
    fn connector_to_concurrently_deleted_item_is_dropped() {
        let (a, b, c) = (ItemId::new_v4(), ItemId::new_v4(), ItemId::new_v4());
        let base = board_with(vec![(a, sticky(0.0)), (b, sticky(400.0))]);
        let link = put(vec![(c, connector(a, b))]);
        let delete = DocumentOp::DeleteItems { ids: vec![b] };
        let mut first = base.clone();
        replay(&mut first, link.clone());
        replay(&mut first, delete.clone());
        let mut second = base;
        replay(&mut second, delete);
        assert!(matches!(
            replay(&mut second, link.clone()),
            ReplayOutcome::Adjusted { .. }
        ));
        assert_eq!(first.items, second.items);
        assert_eq!(first.items.len(), 1);
        let mut strict = second.clone();
        assert!(matches!(
            apply(&mut strict, link),
            Err(ApplyError::InvalidItem(_))
        ));
    }

    #[test]
    fn free_arrows_point_any_way_but_boxes_stay_positive() {
        let (a, s) = (ItemId::new_v4(), ItemId::new_v4());
        let arrow = CanvasItem::new(ItemKind::Arrow, 10.0, 10.0, -80.0, -40.0);
        let mut doc = board_with(vec![(a, arrow), (s, sticky(0.0))]);
        assert_eq!(doc.items[&a].w, -80.0);
        let flip = ItemPatch {
            w: Some(-5.0),
            rot: Some(45.0),
            ..Default::default()
        };
        assert!(apply(&mut doc, patch(s, flip)).is_err());
        let turn = ItemPatch {
            rot: Some(45.0),
            ..Default::default()
        };
        apply(&mut doc, patch(s, turn)).unwrap();
        assert_eq!(doc.items[&s].rot, 45.0);
        assert!(!json(&doc).contains("\"rot\":0"));
    }

    #[test]
    fn connector_and_endpoints_can_arrive_in_one_batch() {
        let (a, b, c) = (ItemId::new_v4(), ItemId::new_v4(), ItemId::new_v4());
        let doc = board_with(vec![
            (a, sticky(0.0)),
            (b, sticky(400.0)),
            (c, connector(a, b)),
        ]);
        assert_eq!(doc.items.len(), 3);
    }

    #[test]
    fn invalid_items_are_rejected_locally_and_skipped_on_replay() {
        let a = ItemId::new_v4();
        let mut bad = sticky(0.0);
        bad.w = f32::NAN;
        let mut doc = InkstoneDocument::new(DocId::new_v4());
        assert!(apply(&mut doc, put(vec![(a, bad.clone())])).is_err());
        assert!(matches!(
            replay(&mut doc, put(vec![(a, bad)])),
            ReplayOutcome::Adjusted { .. }
        ));
        assert!(doc.items.is_empty());
        let loose = CanvasItem::new(ItemKind::Connector, 0.0, 0.0, 0.0, 0.0);
        assert!(apply(&mut doc, put(vec![(a, loose)])).is_err());
    }

    #[test]
    fn inverse_ops_restore_the_previous_state() {
        let (a, b, c) = (ItemId::new_v4(), ItemId::new_v4(), ItemId::new_v4());
        let mut doc = board_with(vec![
            (a, sticky(0.0)),
            (b, sticky(400.0)),
            (c, connector(a, b)),
        ]);
        let ops = [
            DocumentOp::DeleteItems { ids: vec![a] },
            patch(
                b,
                ItemPatch {
                    x: Some(9.0),
                    color: Some("blue".into()),
                    ..Default::default()
                },
            ),
            put(vec![(ItemId::new_v4(), sticky(7.0)), (b, sticky(1.0))]),
            DocumentOp::SetMetadata {
                key: KIND_KEY.into(),
                value: Some(BOARD_KIND.into()),
            },
        ];
        for op in ops {
            let before = json(&doc);
            let undo = invert(&doc, &op);
            apply(&mut doc, op).unwrap();
            for step in undo {
                apply(&mut doc, step).unwrap();
            }
            assert_eq!(json(&doc), before);
        }
    }

    #[test]
    fn metadata_marks_a_board() {
        let mut doc = InkstoneDocument::new(DocId::new_v4());
        apply(
            &mut doc,
            DocumentOp::SetMetadata {
                key: KIND_KEY.into(),
                value: Some(BOARD_KIND.into()),
            },
        )
        .unwrap();
        assert!(doc.is_board());
        assert!(
            apply(
                &mut doc,
                DocumentOp::SetMetadata {
                    key: String::new(),
                    value: None,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn next_z_stacks_new_items_on_top() {
        let doc = board_with(vec![(
            ItemId::new_v4(),
            CanvasItem {
                z: 4.0,
                ..sticky(0.0)
            },
        )]);
        assert_eq!(doc.next_item_z(), 5.0);
    }
}
