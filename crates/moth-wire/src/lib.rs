//! `moth-wire` — typed values and frame envelopes that cross the Phoenix
//! guest↔host bridge.
//!
//! Phoenix moves work between its Rust/guest side and the native/host
//! (React Native + Hermes) renderer as serialized, typed frames. A frame
//! that begins with four zero bytes is a UI-op batch (the guest describing a
//! view tree for the host to realise); any other frame is a host call. See
//! `docs/architecture.md`.
//!
//! What is intentionally *not* final here: the concrete on-the-wire byte
//! encoding. It must be derived by decoding live frames on-device (milestone
//! M2) before it is trusted. This crate defines the stable abstractions the
//! rest of Moth programs against, so the decoder can be dropped in without
//! touching call sites.

use std::fmt;

/// Which way a frame is travelling across the bridge.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    /// Host → guest: view events, host events, dispatched gateway data.
    HostToGuest,
    /// Guest → host: host calls and UI-op batches.
    GuestToHost,
}

/// The two kinds of frame, distinguished by the leading bytes on the wire.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameKind {
    /// A UI-op batch (guest → host); begins with four zero bytes on the wire.
    UiOpBatch,
    /// A host call (either direction depending on the vtable it arrived on).
    HostCall,
}

/// Leading marker that identifies a UI-op batch on the wire.
pub const UI_OP_BATCH_MARKER: [u8; 4] = [0, 0, 0, 0];

/// Classify a raw frame by its leading bytes. This is the one piece of the
/// wire format we are confident about from static analysis; everything past
/// the marker is decoded by the (M2) codec.
#[must_use]
pub fn classify(bytes: &[u8]) -> FrameKind {
    if bytes.len() >= UI_OP_BATCH_MARKER.len() && bytes[..4] == UI_OP_BATCH_MARKER {
        FrameKind::UiOpBatch
    } else {
        FrameKind::HostCall
    }
}

/// A frame as it crosses the bridge: raw bytes plus the direction it is
/// travelling. Sinks operate on these (see `moth-bridge`).
#[derive(Clone)]
pub struct Frame {
    pub direction: Direction,
    pub bytes: Vec<u8>,
}

impl Frame {
    #[must_use]
    pub fn kind(&self) -> FrameKind {
        classify(&self.bytes)
    }
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("direction", &self.direction)
            .field("kind", &self.kind())
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// Errors from decoding/encoding the (M2) wire format.
#[derive(thiserror::Error, Debug)]
pub enum WireError {
    #[error("wire codec not yet derived for this build (see M2)")]
    CodecUnavailable,
    #[error("malformed frame: {0}")]
    Malformed(&'static str),
}

/// A decoded value. Placeholder shape: the real variant set is finalised once
/// the codec is derived on-device (M2). Kept deliberately small so the API
/// does not pretend to know the format yet.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_classifies_batches() {
        assert_eq!(classify(&[0, 0, 0, 0, 7, 7]), FrameKind::UiOpBatch);
        assert_eq!(classify(&[1, 0, 0, 0]), FrameKind::HostCall);
        assert_eq!(classify(&[0, 0]), FrameKind::HostCall); // too short to be a batch
    }
}
