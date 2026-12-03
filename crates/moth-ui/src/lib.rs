//! `moth-ui` — build native-looking Discord UI by speaking Phoenix's own
//! UI-op (view) protocol.
//!
//! Because the host renders UI-op batches from the guest, Moth can draw its own
//! UI — settings pages, plugin cards, injected buttons and sections — by
//! emitting the same batches, with no JavaScript injection into the renderer.
//! The concrete op vocabulary (node kinds, props, slots) is captured by
//! decoding real batches on-device (M2) and realised here (M5).

pub mod batch;

/// A named host slot UI can be mounted into (e.g. the composer action row).
/// Names are resolved against the running build via `moth-host`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot(pub String);

/// Placeholder node type; the real tree + prop table arrive with the decoded
/// UI-op vocabulary (M2/M5).
#[derive(Clone, Debug)]
pub enum Node {
    Text(String),
    // TODO(M5): Button, Section, Row, Decorator, ... from the decoded op set.
}

/// TODO(M5): encode a batch of UI ops into the wire form the host consumes.
pub fn encode_placeholder(_nodes: &[Node]) -> Vec<u8> {
    Vec::new()
}
