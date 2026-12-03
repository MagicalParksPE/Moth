//! `moth-wire` — typed values and frame envelopes that cross the Phoenix
//! guest↔host bridge.
//!
//! Phoenix moves work between its Rust/guest side and the native/host
//! (React Native + Hermes) renderer as serialized, typed frames. See
//! `docs/architecture.md`.
//!
//! The frame **envelope** is now confirmed by decoding live 358.0 frames
//! on-device (M2). There are two guest→host frame types, distinguished by the
//! leading bytes: a **UI-op batch** (leading four zero bytes — the guest
//! describing a view tree, see [`classify`] / [`FrameKind::UiOpBatch`]) and a
//! **host call** (`tag` byte `01`). Host calls carry the fixed
//! [`BridgeHeader`]: the guest→host side exposes the channel `opcode`, an
//! object `id`, and a monotonic `seq`; the host→guest side is a shorter,
//! opcode-less header. [`BridgeHeader::parse`] returns `None` for a UI-op batch
//! (its tag is not a host call) — callers fall back to [`classify`].
//!
//! What is still being decoded incrementally is the **payload** serialization
//! past the header (a typed TLV form); that is why [`Value`] / [`WireError`]
//! remain placeholders and the payload is handed out as opaque bytes.

use std::fmt;

pub mod tlv;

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

    /// Parse the fixed bridge header for this frame, using its direction to
    /// pick the layout. Returns `None` if the frame is too short or its tag
    /// does not match the expected value for that direction (an unrecognised
    /// envelope we must not pretend to understand).
    #[must_use]
    pub fn header(&self) -> Option<BridgeHeader> {
        BridgeHeader::parse(self.direction, &self.bytes)
    }

    /// The payload bytes after the fixed header, or an empty slice if the
    /// header does not parse. The payload's own serialization is still being
    /// decoded, so this is handed out opaque.
    #[must_use]
    pub fn payload(&self) -> &[u8] {
        match self.header() {
            Some(h) if self.bytes.len() >= h.header_len => &self.bytes[h.header_len..],
            _ => &[],
        }
    }
}

/// The fixed, confirmed header at the front of a bridge frame. Field set and
/// offsets were derived by decoding live 358.0 frames on-device (M2); only the
/// payload past [`BridgeHeader::header_len`] is still opaque.
///
/// Guest→host (16 bytes): `tag:u16=1`, `opcode:u16`, `id:u32`, `seq:u32`,
/// `declared_len:u32`. Host→guest (20 bytes): `tag:u32=4`, 12 reserved bytes,
/// `declared_len:u32` — no opcode/id/seq on this side.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BridgeHeader {
    pub direction: Direction,
    /// Envelope tag: 1 for guest→host, 4 for host→guest.
    pub tag: u32,
    /// Channel / method id (guest→host only).
    pub opcode: Option<u16>,
    /// Object / handle id the call targets (guest→host only).
    pub id: Option<u32>,
    /// Monotonic call sequence number (guest→host only).
    pub seq: Option<u32>,
    /// The length field the header declares for its payload. Equals
    /// `bytes.len() - header_len` for simple frames; batched channels can
    /// declare the first sub-message's length instead, so it is reported as-is
    /// rather than enforced.
    pub declared_len: u32,
    /// Size of this header in bytes (16 guest→host, 20 host→guest).
    pub header_len: usize,
}

impl BridgeHeader {
    const GUEST_TAG: u16 = 1;
    const HOST_TAG: u32 = 4;
    const GUEST_HEADER_LEN: usize = 16;
    const HOST_HEADER_LEN: usize = 20;

    /// Parse a header for a frame travelling in `direction`. Returns `None` on
    /// a short buffer or an unexpected tag.
    #[must_use]
    pub fn parse(direction: Direction, bytes: &[u8]) -> Option<Self> {
        let rd_u16 = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
        let rd_u32 =
            |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
        match direction {
            Direction::GuestToHost => {
                if bytes.len() < Self::GUEST_HEADER_LEN || rd_u16(0) != Self::GUEST_TAG {
                    return None;
                }
                Some(Self {
                    direction,
                    tag: Self::GUEST_TAG as u32,
                    opcode: Some(rd_u16(2)),
                    id: Some(rd_u32(4)),
                    seq: Some(rd_u32(8)),
                    declared_len: rd_u32(12),
                    header_len: Self::GUEST_HEADER_LEN,
                })
            }
            Direction::HostToGuest => {
                if bytes.len() < Self::HOST_HEADER_LEN || rd_u32(0) != Self::HOST_TAG {
                    return None;
                }
                Some(Self {
                    direction,
                    tag: Self::HOST_TAG,
                    opcode: None,
                    id: None,
                    seq: None,
                    declared_len: rd_u32(16),
                    header_len: Self::HOST_HEADER_LEN,
                })
            }
        }
    }
}

/// Extract runs of printable ASCII (length ≥ `min`) from a payload — a quick
/// way to surface method names and string args (e.g. `login`, `store`) while
/// the full payload codec is still being derived. Observability only.
#[must_use]
pub fn printable_tokens(payload: &[u8], min: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for &b in payload {
        if (0x20..=0x7e).contains(&b) {
            cur.push(b as char);
        } else {
            if cur.len() >= min {
                out.push(core::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= min {
        out.push(cur);
    }
    out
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

    // Real frames captured from a live 358.0 session (binary facts, not source).
    fn frame(direction: Direction, bytes: &[u8]) -> Frame {
        Frame {
            direction,
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn parses_guest_to_host_header() {
        // op=0x39 id=0xeb seq=0x77 len=0x13; 16-byte header + 19-byte payload.
        let f = frame(
            Direction::GuestToHost,
            &[
                0x01, 0x00, 0x39, 0x00, 0xeb, 0x00, 0x00, 0x00, 0x77, 0x00, 0x00, 0x00, 0x13, 0x00,
                0x00, 0x00, 0x08, 0x02, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00,
                0xb6, 0x01, 0x03, 0x60, 0x00, 0x00, 0x00,
            ],
        );
        let h = f.header().expect("guest header parses");
        assert_eq!(h.tag, 1);
        assert_eq!(h.opcode, Some(0x39));
        assert_eq!(h.id, Some(0xeb));
        assert_eq!(h.seq, Some(0x77));
        assert_eq!(h.declared_len, 0x13);
        assert_eq!(h.header_len, 16);
        assert_eq!(f.payload().len(), 19); // 35 - 16, matches declared_len
    }

    #[test]
    fn parses_host_to_guest_header() {
        // tag=4, 12 reserved zero bytes, len=0x1c; 20-byte header + 28 payload.
        let f = frame(
            Direction::HostToGuest,
            &[
                0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x1c, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x70, 0x01, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        );
        let h = f.header().expect("host header parses");
        assert_eq!(h.tag, 4);
        assert_eq!(h.opcode, None);
        assert_eq!(h.seq, None);
        assert_eq!(h.declared_len, 0x1c);
        assert_eq!(h.header_len, 20);
        assert_eq!(f.payload().len(), 28); // 48 - 20
    }

    #[test]
    fn empty_payload_guest_frame() {
        // op=0x2f id=0xbb seq=0x93 len=0 — a 16-byte header, no payload.
        let f = frame(
            Direction::GuestToHost,
            &[
                0x01, 0x00, 0x2f, 0x00, 0xbb, 0x00, 0x00, 0x00, 0x93, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00,
            ],
        );
        let h = f.header().expect("parses");
        assert_eq!(h.opcode, Some(0x2f));
        assert_eq!(h.declared_len, 0);
        assert!(f.payload().is_empty());
    }

    #[test]
    fn rejects_short_or_mistagged() {
        assert!(BridgeHeader::parse(Direction::GuestToHost, &[0x01, 0x00, 0x39]).is_none());
        // A host-tagged buffer read as guest (tag 0x04 != 1) must not parse.
        assert!(BridgeHeader::parse(Direction::GuestToHost, &[0x04; 20]).is_none());
    }

    #[test]
    fn ui_op_batch_is_not_a_host_call_header() {
        // A real guest→host UI-op batch starts with four zero bytes: it is a
        // distinct envelope, so the host-call header parse must decline it and
        // classify must tag it as a batch.
        let batch = [
            0u8, 0, 0, 0, 0x01, 0x02, 0x07, 0x00, 0x00, 0x00, 0x01, 0x00, 0xfc, 0x00,
        ];
        assert!(BridgeHeader::parse(Direction::GuestToHost, &batch).is_none());
        assert_eq!(classify(&batch), FrameKind::UiOpBatch);
    }

    #[test]
    fn printable_tokens_pulls_method_names() {
        // "...95 01 06 0a 00 00 00 s t o r e ..." — the string arg "store".
        let payload = [
            0x08, 0x01, 0x00, 0x00, 0x00, 0x95, 0x01, 0x06, 0x0a, 0x00, 0x00, 0x00, b's', b't',
            b'o', b'r', b'e',
        ];
        let toks = printable_tokens(&payload, 3);
        assert!(toks.iter().any(|t| t == "store"), "got {toks:?}");
    }
}
