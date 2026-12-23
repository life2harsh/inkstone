pub mod canvas;
pub mod crypto;
pub mod crypto_types;
pub mod doc_ops;
pub mod document;
pub mod export;
pub mod graph;
pub mod ids;
pub mod ink_snapshot;
pub mod markdown;
pub mod page_ink;
pub mod protocol;
pub mod text_crdt;

pub use canvas::{BOARD_KIND, CanvasItem, ItemKind, ItemPatch, KIND_KEY};
pub use doc_ops::{
    CollaborativeInkUpdate, DOCUMENT_UPDATE_V2_VERSION, DOCUMENT_UPDATE_VERSION, DocumentOp,
    DocumentUpdate, INK_UPDATE_PAYLOAD_VERSION, InkBlockConversion, PageInkUpdate, ReplayOutcome,
    SYNCED_DOCUMENT_SNAPSHOT_VERSION, SyncedDocumentSnapshot, replay_document,
    replay_document_with_text, sequenced_replay,
};
pub use document::{
    AnchorTarget, BlockContent, Comment, DEFAULT_SPACE_HEIGHT, DocumentBlock,
    INK_COLLABORATION_VERSION, InkAnchor, InkCollaborationState, Mark, MarkStyle, PAGE_WIDTH,
    PageInkLayer, first_page_ink_layer, new_document, new_opaque_ink_content, new_page_ink_layer,
};
pub use ids::{BlockId, CommentId, DocId, InkGroupId, ItemId, MarkId, UpdateId};
pub use ink_snapshot::InkSnapshot;
pub use page_ink::plan_ink_block_migration;
pub use protocol::{INK_PRESENCE_VERSION, InkPresencePayload};
pub use text_crdt::{
    CollaborativeTextSnapshot, CollaborativeTextState, CollaborativeTextUpdate, RelativePosition,
    RelativeSelection, TextAssociation, TextCrdtError, TextEdit, TextReplicaId, TextStateVector,
    TextTarget, TextUpdateOutcome,
};
