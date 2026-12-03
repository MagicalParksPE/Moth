//! UI-op batch codec — the view-tree protocol the Phoenix host renders.
//!
//! A guest→host UI-op batch (the frame that begins with four zero bytes) is a
//! version byte followed by a stream of ops. Grammar derived by decoding live
//! 358.0 batches (binary facts, not third-party source):
//!
//! ```text
//! batch   : 00 00 00 00  version:u8  op*            (ops run to end of buffer)
//! op 0x01 : CreateNode  node:u32  kindLen:u16 kind:utf8  propCount:u16  prop*
//! op 0x02 : SetNode     node:u32  propCount:u16  prop * propCount
//! op 0x04 : NodeList     count:u32  nodeId:u32 * count   (child attachment)
//! op 0x09 : Numeric      count:u32  word:u32 * count     (positional; some f32)
//! prop    : key:u16  <typed value>      (moth_wire::tlv types, incl. 0x00 null)
//! ```
//!
//! Observed node kinds (op 0x01): `text`, `view`, `sheet`, `scroll`, `modal`, …
//!
//! Node property *values* reuse the exact same typed encoding as host-call
//! payloads, so [`moth_wire::tlv`] decodes them. Only confirmed ops are decoded;
//! an unknown opcode has an unknown length, so the decoder stops and reports
//! [`Batch::truncated`] rather than guessing a boundary and desyncing.

use moth_wire::tlv::{self, Tlv};

/// The four leading bytes that mark a UI-op batch frame.
pub const BATCH_MARKER: [u8; 4] = [0, 0, 0, 0];

/// One decoded UI op.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// `0x01` — create a node of a named `kind` (`text`, `view`, `sheet`, …)
    /// with initial typed properties.
    CreateNode {
        node: u32,
        kind: String,
        props: Vec<(u16, Tlv)>,
    },
    /// `0x02` — set typed properties on an existing node.
    SetNode { node: u32, props: Vec<(u16, Tlv)> },
    /// `0x04` — a list of node ids (observed as child attachment / ordering).
    NodeList(Vec<u32>),
    /// `0x09` — a positional list of 32-bit words (ints or floats, untagged on
    /// the wire; kept as raw `u32` for the caller to interpret).
    Numeric(Vec<u32>),
}

/// A decoded batch: the version byte, the ops in order, and whether decoding
/// stopped early at an unknown op or a short buffer.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub version: u8,
    pub ops: Vec<Op>,
    pub truncated: bool,
}

#[inline]
fn rd_u16(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}
#[inline]
fn rd_u32(p: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]])
}

/// Decode a UI-op batch frame. `None` if it does not start with the batch
/// marker; otherwise the ops, with `truncated = true` if an unknown op or short
/// buffer stopped the decode before the end.
#[must_use]
pub fn decode_batch(bytes: &[u8]) -> Option<Batch> {
    if bytes.len() < 5 || bytes[..4] != BATCH_MARKER {
        return None;
    }
    let version = bytes[4];
    let mut pos = 5usize;
    let mut ops = Vec::new();

    while pos < bytes.len() {
        let opcode = bytes[pos];
        pos += 1;
        match opcode {
            0x01 => {
                // node:u32, kindLen:u16, kind:utf8, propCount:u16, then props.
                if pos + 6 > bytes.len() {
                    return Some(trunc(version, ops));
                }
                let node = rd_u32(bytes, pos);
                let klen = rd_u16(bytes, pos + 4) as usize;
                pos += 6;
                if pos + klen + 2 > bytes.len() {
                    return Some(trunc(version, ops));
                }
                let Ok(kind) = core::str::from_utf8(&bytes[pos..pos + klen]) else {
                    return Some(trunc(version, ops));
                };
                let kind = kind.to_owned();
                pos += klen;
                let count = rd_u16(bytes, pos) as usize;
                pos += 2;
                let (props, next) = read_props(bytes, pos, count);
                match next {
                    Some(p) => {
                        pos = p;
                        ops.push(Op::CreateNode { node, kind, props });
                    }
                    None => {
                        ops.push(Op::CreateNode { node, kind, props });
                        return Some(trunc(version, ops));
                    }
                }
            }
            0x02 => {
                // node:u32, propCount:u16, then the props.
                if pos + 6 > bytes.len() {
                    return Some(trunc(version, ops));
                }
                let node = rd_u32(bytes, pos);
                let count = rd_u16(bytes, pos + 4) as usize;
                pos += 6;
                let (props, next) = read_props(bytes, pos, count);
                match next {
                    Some(p) => {
                        pos = p;
                        ops.push(Op::SetNode { node, props });
                    }
                    None => {
                        ops.push(Op::SetNode { node, props });
                        return Some(trunc(version, ops));
                    }
                }
            }
            0x04 => {
                if pos + 4 > bytes.len() {
                    return Some(trunc(version, ops));
                }
                let count = rd_u32(bytes, pos) as usize;
                pos += 4;
                if pos + count * 4 > bytes.len() {
                    return Some(trunc(version, ops));
                }
                let ids = (0..count).map(|i| rd_u32(bytes, pos + i * 4)).collect();
                pos += count * 4;
                ops.push(Op::NodeList(ids));
            }
            0x09 => {
                if pos + 4 > bytes.len() {
                    return Some(trunc(version, ops));
                }
                let count = rd_u32(bytes, pos) as usize;
                pos += 4;
                if pos + count * 4 > bytes.len() {
                    return Some(trunc(version, ops));
                }
                let words = (0..count).map(|i| rd_u32(bytes, pos + i * 4)).collect();
                pos += count * 4;
                ops.push(Op::Numeric(words));
            }
            // Unknown op: length unknown, cannot find the next boundary.
            _ => return Some(trunc(version, ops)),
        }
    }

    Some(Batch {
        version,
        ops,
        truncated: false,
    })
}

/// Read `count` properties (`key:u16` + a TLV value) starting at `pos`. Returns
/// the props plus the position past them, or `None` for the position if it ran
/// short or hit an undecodable value (the props decoded so far are still valid).
fn read_props(bytes: &[u8], mut pos: usize, count: usize) -> (Vec<(u16, Tlv)>, Option<usize>) {
    let mut props = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        if pos + 2 > bytes.len() {
            return (props, None);
        }
        let key = rd_u16(bytes, pos);
        let Some((val, next)) = tlv::decode_value_at(bytes, pos + 2) else {
            return (props, None);
        };
        props.push((key, val));
        pos = next;
    }
    (props, Some(pos))
}

fn trunc(version: u8, ops: Vec<Op>) -> Batch {
    Batch {
        version,
        ops,
        truncated: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_setnode_f64_prop() {
        // Real len=23 batch: op 0x02, node 4866, 1 prop key=235 f64 12.0.
        let b = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x02, 0x13, 0x00, 0x00, 0x01, 0x00, 0xeb, 0x00,
            0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x40,
        ];
        let batch = decode_batch(&b).expect("batch");
        assert!(!batch.truncated, "{batch:?}");
        assert_eq!(batch.version, 1);
        assert_eq!(
            batch.ops,
            vec![Op::SetNode {
                node: 0x1302,
                props: vec![(235, Tlv::F64(12.0))],
            }]
        );
    }

    #[test]
    fn decodes_two_setnode_ops_with_singletons() {
        // Real len=25 batch: node 684 {key5=false}, node 686 {key417=null}.
        let b = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0xac, 0x02, 0x00, 0x00, 0x01, 0x00, 0x05, 0x00,
            0x02, 0x02, 0xae, 0x02, 0x00, 0x00, 0x01, 0x00, 0xa1, 0x01, 0x00,
        ];
        let batch = decode_batch(&b).expect("batch");
        assert!(!batch.truncated, "{batch:?}");
        assert_eq!(
            batch.ops,
            vec![
                Op::SetNode {
                    node: 684,
                    props: vec![(5, Tlv::False)],
                },
                Op::SetNode {
                    node: 686,
                    props: vec![(417, Tlv::Null)],
                },
            ]
        );
    }

    #[test]
    fn decodes_setnode_nested_object_prop() {
        // Real len=30 batch: node 31, prop key=379 = object{388: f64 336.0}.
        let b = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x1f, 0x00, 0x00, 0x00, 0x01, 0x00, 0x7b, 0x01,
            0x08, 0x01, 0x00, 0x00, 0x00, 0x84, 0x01, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x75, 0x40,
        ];
        let batch = decode_batch(&b).expect("batch");
        assert!(!batch.truncated, "{batch:?}");
        assert_eq!(
            batch.ops,
            vec![Op::SetNode {
                node: 31,
                props: vec![(379, Tlv::Object(vec![(388, Tlv::F64(336.0))]))],
            }]
        );
    }

    #[test]
    fn decodes_numeric_op() {
        // Real len=26 batch: op 0x09, 4 words [9, 90, 9, 89].
        let b = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x09, 0x04, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00,
            0x5a, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x59, 0x00, 0x00, 0x00,
        ];
        let batch = decode_batch(&b).expect("batch");
        assert!(!batch.truncated, "{batch:?}");
        assert_eq!(batch.ops, vec![Op::Numeric(vec![9, 90, 9, 89])]);
    }

    #[test]
    fn decodes_createnode_with_kind_and_prop() {
        // op 0x01: create node 0x100 kind "view" with one string prop (key 147).
        let b = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x01, 0x00, 0x00, // node 0x100
            0x04, 0x00, b'v', b'i', b'e', b'w', // kind "view"
            0x01, 0x00, // propCount 1
            0x93, 0x00, 0x06, 0x03, 0x00, 0x00, 0x00, b'a', b'b', b'c', // key147 "abc"
        ];
        let batch = decode_batch(&b).expect("batch");
        assert!(!batch.truncated, "{batch:?}");
        assert_eq!(
            batch.ops,
            vec![Op::CreateNode {
                node: 0x100,
                kind: "view".into(),
                props: vec![(147, Tlv::Str("abc".into()))],
            }]
        );
    }

    #[test]
    fn decodes_nodelist_then_stops_at_unknown_op() {
        // Real op 0x04: 4 child node ids, then an unknown op 0x03 begins.
        let b = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x04, 0x04, 0x00, 0x00, 0x00, 0x62, 0x30, 0x00, 0x00,
            0x63, 0x30, 0x00, 0x00, 0x64, 0x30, 0x00, 0x00, 0x65, 0x30, 0x00, 0x00, 0x03,
        ];
        let batch = decode_batch(&b).expect("batch");
        assert!(batch.truncated, "stops at op 0x03");
        assert_eq!(
            batch.ops,
            vec![Op::NodeList(vec![0x3062, 0x3063, 0x3064, 0x3065])]
        );
    }

    #[test]
    fn unknown_op_truncates_keeping_prior() {
        // A valid numeric op, then an unknown opcode 0x7f.
        let b = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x09, 0x01, 0x00, 0x00, 0x00, 0x2a, 0x00, 0x00, 0x00,
            0x7f, 0x11, 0x22,
        ];
        let batch = decode_batch(&b).expect("batch");
        assert!(batch.truncated);
        assert_eq!(batch.ops, vec![Op::Numeric(vec![42])]);
    }

    #[test]
    fn non_batch_is_none() {
        assert!(decode_batch(&[0x01, 0x00, 0x00, 0x00, 0x01]).is_none());
        assert!(decode_batch(&[0, 0, 0]).is_none());
    }
}
