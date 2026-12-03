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
    /// `0x07` — set a node's properties carried as a single typed object (vs
    /// `SetNode`, which lists them inline). The value is normally a
    /// [`Tlv::Object`].
    SetNodeObject { node: u32, value: Tlv },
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
            0x07 => {
                // node:u32, then one typed value (normally an object of props).
                if pos + 4 > bytes.len() {
                    return Some(trunc(version, ops));
                }
                let node = rd_u32(bytes, pos);
                pos += 4;
                let Some((value, next)) = tlv::decode_value_at(bytes, pos) else {
                    return Some(trunc(version, ops));
                };
                pos = next;
                ops.push(Op::SetNodeObject { node, value });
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

/// Encode a batch (marker, version, then the ops) back to wire bytes — the
/// inverse of [`decode_batch`]. For any batch that decoded fully this reproduces
/// the original bytes exactly, and it is how Moth emits its own UI (create
/// nodes, set props, attach children) to draw natively without JS injection.
#[must_use]
pub fn encode_batch(batch: &Batch) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&BATCH_MARKER);
    out.push(batch.version);
    for op in &batch.ops {
        encode_op(op, &mut out);
    }
    out
}

/// Encode the ops with the default batch version (`1`).
#[must_use]
pub fn encode_ops(ops: &[Op]) -> Vec<u8> {
    encode_batch(&Batch {
        version: 1,
        ops: ops.to_vec(),
        truncated: false,
    })
}

fn encode_op(op: &Op, out: &mut Vec<u8>) {
    match op {
        Op::CreateNode { node, kind, props } => {
            out.push(0x01);
            out.extend_from_slice(&node.to_le_bytes());
            out.extend_from_slice(&(kind.len() as u16).to_le_bytes());
            out.extend_from_slice(kind.as_bytes());
            write_props(props, out);
        }
        Op::SetNode { node, props } => {
            out.push(0x02);
            out.extend_from_slice(&node.to_le_bytes());
            write_props(props, out);
        }
        Op::NodeList(ids) => {
            out.push(0x04);
            out.extend_from_slice(&(ids.len() as u32).to_le_bytes());
            for id in ids {
                out.extend_from_slice(&id.to_le_bytes());
            }
        }
        Op::SetNodeObject { node, value } => {
            out.push(0x07);
            out.extend_from_slice(&node.to_le_bytes());
            tlv::encode_value_into(value, out);
        }
        Op::Numeric(words) => {
            out.push(0x09);
            out.extend_from_slice(&(words.len() as u32).to_le_bytes());
            for w in words {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }
    }
}

fn write_props(props: &[(u16, Tlv)], out: &mut Vec<u8>) {
    out.extend_from_slice(&(props.len() as u16).to_le_bytes());
    for (key, val) in props {
        out.extend_from_slice(&key.to_le_bytes());
        tlv::encode_value_into(val, out);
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

    fn roundtrip(bytes: &[u8]) {
        let batch = decode_batch(bytes).expect("decodes");
        assert!(!batch.truncated, "fully decodes: {batch:?}");
        assert_eq!(encode_batch(&batch), bytes, "byte-exact re-encode");
    }

    #[test]
    fn roundtrip_real_batches_byte_exact() {
        // SetNode f64
        roundtrip(&[
            0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x02, 0x13, 0x00, 0x00, 0x01, 0x00, 0xeb, 0x00,
            0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x40,
        ]);
        // Two SetNode with null/false singletons
        roundtrip(&[
            0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0xac, 0x02, 0x00, 0x00, 0x01, 0x00, 0x05, 0x00,
            0x02, 0x02, 0xae, 0x02, 0x00, 0x00, 0x01, 0x00, 0xa1, 0x01, 0x00,
        ]);
        // SetNode with a nested-object prop
        roundtrip(&[
            0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x1f, 0x00, 0x00, 0x00, 0x01, 0x00, 0x7b, 0x01,
            0x08, 0x01, 0x00, 0x00, 0x00, 0x84, 0x01, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x75, 0x40,
        ]);
        // Numeric op
        roundtrip(&[
            0x00, 0x00, 0x00, 0x00, 0x01, 0x09, 0x04, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00,
            0x5a, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x59, 0x00, 0x00, 0x00,
        ]);
    }

    #[test]
    fn decodes_and_roundtrips_setnodeobject() {
        // Real op 0x07 (len=51): node 0x1051, object of 5 props.
        let b = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x07, 0x51, 0x10, 0x00, 0x00, 0x08, 0x05, 0x00, 0x00,
            0x00, 0xfc, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x3f, 0x00, 0x06, 0x05, 0x00, 0x00,
            0x00, 0x73, 0x74, 0x61, 0x72, 0x74, 0x3d, 0x01, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x4e, 0x02, 0x02, 0x31, 0x03, 0x02,
        ];
        let batch = decode_batch(&b).expect("batch");
        assert!(!batch.truncated, "{batch:?}");
        let Op::SetNodeObject { node, value } = &batch.ops[0] else {
            panic!("expected SetNodeObject: {:?}", batch.ops);
        };
        assert_eq!(*node, 0x1051);
        assert_eq!(
            value,
            &Tlv::Object(vec![
                (252, Tlv::U32(0)),
                (63, Tlv::Str("start".into())),
                (317, Tlv::F64(0.0)),
                (590, Tlv::False),
                (817, Tlv::False),
            ])
        );
        assert_eq!(encode_batch(&batch), b, "byte-exact re-encode");
    }

    #[test]
    fn encode_ops_builds_a_createnode_batch() {
        // Build a batch by hand and confirm it decodes back to the same ops.
        let ops = vec![
            Op::CreateNode {
                node: 0x5000,
                kind: "text".into(),
                props: vec![(90, Tlv::I64(0xff00_00ff))],
            },
            Op::NodeList(vec![0x5000]),
        ];
        let bytes = encode_ops(&ops);
        let back = decode_batch(&bytes).expect("decodes");
        assert!(!back.truncated);
        assert_eq!(back.ops, ops);
    }
}
