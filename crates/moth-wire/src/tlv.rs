//! Payload TLV codec for Phoenix bridge host-call frames.
//!
//! Past the fixed [`crate::BridgeHeader`], a host-call payload is a typed,
//! recursive value. The grammar below was derived by decoding live 358.0 frames
//! on-device (binary facts, not third-party source):
//!
//! ```text
//! object : 0x08  count:u32   field * count
//! field  : key:u16  type:u8  value
//! array  : 0x07  count:u32   element * count
//! element:          type:u8  value          (bare — no key)
//! value by type:
//!   0x01 -> true    (no value bytes)
//!   0x02 -> false   (no value bytes; exact semantics unconfirmed)
//!   0x03 -> u32     (4-byte little-endian integer)
//!   0x04 -> i64     (8-byte little-endian integer)
//!   0x05 -> f64     (8-byte IEEE-754 double)
//!   0x06 -> len:u32  bytes (UTF-8 string)
//!   0x07 -> array  (count:u32 then bare typed elements)
//!   0x08 -> object (count:u32 then keyed fields)
//! ```
//!
//! [`Tlv`] mirrors the wire types exactly (not the lossy [`crate::Value`]), so
//! [`decode_object`] → [`encode_object`] is **byte-exact** for any frame that
//! decodes fully: a rewrite sink changes only the field it means to and
//! reproduces every other byte. Only confirmed tags are decoded; an unknown tag
//! (unknown length) stops the decode with [`Object::truncated`] rather than
//! guessing a size and desyncing. A non-UTF-8 string is likewise treated as
//! undecodable, so whatever decodes can always be re-encoded exactly.

const TYPE_NULL: u8 = 0x00;
const TYPE_TRUE: u8 = 0x01;
const TYPE_FALSE: u8 = 0x02;
const TYPE_INT_U32: u8 = 0x03;
const TYPE_INT_I64: u8 = 0x04;
const TYPE_FLOAT_F64: u8 = 0x05;
const TYPE_STRING: u8 = 0x06;
const TYPE_ARRAY: u8 = 0x07;
const TYPE_OBJECT: u8 = 0x08;

// 0x01 and 0x02 are self-contained (no value bytes): they appear as the final
// field of small frames with nothing after them. Rendered `true` / `false`;
// the exact semantics (true/false vs a null sentinel) are unconfirmed, but the
// zero-length framing is — which is what keeps the codec in sync and exact.

/// A wire value, typed exactly as it appears on the bridge. Distinct from
/// [`crate::Value`] so that an `0x03` u32 and an `0x04` i64 never collapse
/// together and re-encoding is byte-exact.
#[derive(Clone, Debug, PartialEq)]
pub enum Tlv {
    Null,
    True,
    False,
    U32(u32),
    I64(i64),
    F64(f64),
    Str(String),
    Array(Vec<Tlv>),
    Object(Vec<(u16, Tlv)>),
}

/// A decoded host-call payload object: its top-level fields in wire order,
/// whether decoding stopped early at a not-yet-known tag, and any bytes left
/// after the declared fields.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    /// `(field key, value)` pairs, in wire order.
    pub fields: Vec<(u16, Tlv)>,
    /// True if decoding stopped before all fields (unknown tag or short/invalid
    /// buffer). Fields decoded before that point are valid.
    pub truncated: bool,
    /// Bytes remaining after the declared field count. Normally 0; a store-write
    /// frame carries a small header object then a raw value blob, which shows up
    /// here rather than as fields.
    pub trailing: usize,
}

impl Object {
    /// First value stored under `key`, if any.
    #[must_use]
    pub fn get(&self, key: u16) -> Option<&Tlv> {
        self.fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// Compact one-line rendering for logs, e.g. `{477=[{394="…"}]}` with a
    /// trailing `…` when truncated and ` +Nb` when a blob follows the fields.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut s = String::from("{");
        for (i, (k, v)) in self.fields.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&format!("{k}="));
            fmt_tlv(v, &mut s);
        }
        if self.truncated {
            s.push_str(if self.fields.is_empty() {
                "…"
            } else {
                ", …"
            });
        }
        s.push('}');
        if self.trailing > 0 {
            s.push_str(&format!(" +{}b", self.trailing));
        }
        s
    }
}

fn fmt_tlv(v: &Tlv, out: &mut String) {
    match v {
        Tlv::Null => out.push_str("null"),
        Tlv::True => out.push_str("true"),
        Tlv::False => out.push_str("false"),
        Tlv::U32(n) => out.push_str(&n.to_string()),
        Tlv::I64(n) => out.push_str(&n.to_string()),
        Tlv::F64(x) => out.push_str(&x.to_string()),
        Tlv::Str(t) => out.push_str(&format!("{t:?}")),
        Tlv::Array(items) => {
            out.push('[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_tlv(it, out);
            }
            out.push(']');
        }
        Tlv::Object(pairs) => {
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("{k}="));
                fmt_tlv(val, out);
            }
            out.push('}');
        }
    }
}

#[inline]
fn rd_u16(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}
#[inline]
fn rd_u32(p: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]])
}

/// Decode one typed value at `pos` with tag `ty`. Returns the value and the
/// position just past it, or `None` on an unknown tag, a short buffer, or a
/// non-UTF-8 string (any of which forces the caller to report truncation and
/// preserves the byte-exact re-encode guarantee).
fn decode_value(p: &[u8], pos: usize, ty: u8) -> Option<(Tlv, usize)> {
    match ty {
        TYPE_NULL => Some((Tlv::Null, pos)),
        TYPE_TRUE => Some((Tlv::True, pos)),
        TYPE_FALSE => Some((Tlv::False, pos)),
        TYPE_INT_U32 => {
            if pos + 4 > p.len() {
                return None;
            }
            Some((Tlv::U32(rd_u32(p, pos)), pos + 4))
        }
        TYPE_INT_I64 => {
            if pos + 8 > p.len() {
                return None;
            }
            let mut b = [0u8; 8];
            b.copy_from_slice(&p[pos..pos + 8]);
            Some((Tlv::I64(i64::from_le_bytes(b)), pos + 8))
        }
        TYPE_FLOAT_F64 => {
            if pos + 8 > p.len() {
                return None;
            }
            let mut b = [0u8; 8];
            b.copy_from_slice(&p[pos..pos + 8]);
            Some((Tlv::F64(f64::from_le_bytes(b)), pos + 8))
        }
        TYPE_STRING => {
            if pos + 4 > p.len() {
                return None;
            }
            let len = rd_u32(p, pos) as usize;
            let start = pos + 4;
            if start + len > p.len() {
                return None;
            }
            // Strict UTF-8: only decode what we can reproduce exactly.
            let s = core::str::from_utf8(&p[start..start + len])
                .ok()?
                .to_owned();
            Some((Tlv::Str(s), start + len))
        }
        TYPE_ARRAY => {
            if pos + 4 > p.len() {
                return None;
            }
            let count = rd_u32(p, pos) as usize;
            let mut cur = pos + 4;
            let mut items = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                if cur + 1 > p.len() {
                    return None;
                }
                let et = p[cur];
                let (val, next) = decode_value(p, cur + 1, et)?;
                items.push(val);
                cur = next;
            }
            Some((Tlv::Array(items), cur))
        }
        TYPE_OBJECT => {
            if pos + 4 > p.len() {
                return None;
            }
            let count = rd_u32(p, pos) as usize;
            let mut cur = pos + 4;
            let mut pairs = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                if cur + 3 > p.len() {
                    return None;
                }
                let key = rd_u16(p, cur);
                let ft = p[cur + 2];
                let (val, next) = decode_value(p, cur + 3, ft)?;
                pairs.push((key, val));
                cur = next;
            }
            Some((Tlv::Object(pairs), cur))
        }
        _ => None, // unknown type: length unknown, cannot continue safely
    }
}

/// Decode one bare typed value whose type tag is at `buf[pos]` — the shape used
/// for array elements and for UI-op node properties (see `moth-ui`). Returns the
/// value and the position just past it, or `None` on an unknown tag / short
/// buffer. The `0x08` object and `0x07` array forms parse recursively.
#[must_use]
pub fn decode_value_at(buf: &[u8], pos: usize) -> Option<(Tlv, usize)> {
    if pos >= buf.len() {
        return None;
    }
    decode_value(buf, pos + 1, buf[pos])
}

/// Encode one bare typed value (its tag byte followed by its value) to `out` —
/// the inverse of [`decode_value_at`].
pub fn encode_value_into(v: &Tlv, out: &mut Vec<u8>) {
    encode_value(v, out);
}

/// Decode a host-call payload as a typed object. `None` if it is not an object
/// (does not start with the object tag + a u32 count); `Some` with
/// `truncated = true` if it is an object but hits an unknown tag or short
/// buffer partway through.
#[must_use]
pub fn decode_object(payload: &[u8]) -> Option<Object> {
    if payload.len() < 5 || payload[0] != TYPE_OBJECT {
        return None;
    }
    let count = rd_u32(payload, 1) as usize;
    let mut pos = 5usize;
    let mut fields = Vec::with_capacity(count.min(64));

    for _ in 0..count {
        if pos + 3 > payload.len() {
            return Some(Object {
                fields,
                truncated: true,
                trailing: 0,
            });
        }
        let key = rd_u16(payload, pos);
        let ty = payload[pos + 2];
        match decode_value(payload, pos + 3, ty) {
            Some((val, next)) => {
                fields.push((key, val));
                pos = next;
            }
            None => {
                return Some(Object {
                    fields,
                    truncated: true,
                    trailing: 0,
                })
            }
        }
    }

    Some(Object {
        fields,
        truncated: false,
        trailing: payload.len() - pos,
    })
}

/// Encode one typed value (its tag byte followed by its value) to `out`.
fn encode_value(v: &Tlv, out: &mut Vec<u8>) {
    match v {
        Tlv::Null => out.push(TYPE_NULL),
        Tlv::True => out.push(TYPE_TRUE),
        Tlv::False => out.push(TYPE_FALSE),
        Tlv::U32(n) => {
            out.push(TYPE_INT_U32);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Tlv::I64(n) => {
            out.push(TYPE_INT_I64);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Tlv::F64(x) => {
            out.push(TYPE_FLOAT_F64);
            out.extend_from_slice(&x.to_le_bytes());
        }
        Tlv::Str(s) => {
            out.push(TYPE_STRING);
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        Tlv::Array(items) => {
            out.push(TYPE_ARRAY);
            out.extend_from_slice(&(items.len() as u32).to_le_bytes());
            for it in items {
                encode_value(it, out);
            }
        }
        Tlv::Object(pairs) => {
            out.push(TYPE_OBJECT);
            encode_fields(pairs, out);
        }
    }
}

fn encode_fields(fields: &[(u16, Tlv)], out: &mut Vec<u8>) {
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for (k, v) in fields {
        out.extend_from_slice(&k.to_le_bytes());
        encode_value(v, out);
    }
}

/// Encode a top-level object (the object tag, field count, then the fields)
/// back to wire bytes. For a frame that [`decode_object`] decoded fully, this
/// reproduces the original object bytes exactly; append the original trailing
/// blob (if any) to rebuild the whole payload.
#[must_use]
pub fn encode_object(fields: &[(u16, Tlv)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(TYPE_OBJECT);
    encode_fields(fields, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(bytes: &[u8]) {
        let obj = decode_object(bytes).expect("decodes");
        assert!(!obj.truncated, "decodes fully");
        assert_eq!(obj.trailing, 0, "no trailing in roundtrip fixtures");
        assert_eq!(encode_object(&obj.fields), bytes, "byte-exact re-encode");
    }

    #[test]
    fn roundtrip_heartbeat() {
        roundtrip(&[
            0x08, 0x02, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00, 0xb6, 0x01,
            0x03, 0x60, 0x00, 0x00, 0x00,
        ]);
    }

    #[test]
    fn roundtrip_string() {
        roundtrip(&[
            0x08, 0x01, 0x00, 0x00, 0x00, 0x95, 0x01, 0x06, 0x07, 0x00, 0x00, 0x00, b'a', b'c',
            b'c', b'o', b'u', b'n', b't',
        ]);
    }

    #[test]
    fn roundtrip_array_of_nested_objects() {
        roundtrip(&[
            0x08, 0x01, 0x00, 0x00, 0x00, 0xdd, 0x01, 0x07, 0x01, 0x00, 0x00, 0x00, 0x08, 0x03,
            0x00, 0x00, 0x00, 0x8a, 0x01, 0x06, 0x03, 0x00, 0x00, 0x00, b'a', b'b', b'c', 0xda,
            0x01, 0x06, 0x01, 0x00, 0x00, 0x00, b'k', 0xdb, 0x01, 0x07, 0x01, 0x00, 0x00, 0x00,
            0x06, 0x07, 0x00, 0x00, 0x00, b'c', b'o', b'm', b'm', b'a', b'n', b'd',
        ]);
    }

    #[test]
    fn roundtrip_i64_f64_bools() {
        let mut p = vec![0x08, 0x04, 0x00, 0x00, 0x00];
        p.extend_from_slice(&[0xa1, 0x01, 0x04]);
        p.extend_from_slice(&(-5i64).to_le_bytes());
        p.extend_from_slice(&[0xb6, 0x01, 0x05]);
        p.extend_from_slice(&1.5f64.to_le_bytes());
        p.extend_from_slice(&[0xb7, 0x01, 0x01, 0xb8, 0x01, 0x02]);
        roundtrip(&p);
        let obj = decode_object(&p).unwrap();
        assert_eq!(obj.get(417), Some(&Tlv::I64(-5)));
        assert_eq!(obj.get(438), Some(&Tlv::F64(1.5)));
        assert_eq!(obj.get(439), Some(&Tlv::True));
        assert_eq!(obj.get(440), Some(&Tlv::False));
    }

    #[test]
    fn edit_then_reencode_changes_only_that_field() {
        let bytes = [
            0x08, 0x01, 0x00, 0x00, 0x00, 0x95, 0x01, 0x06, 0x03, 0x00, 0x00, 0x00, b'o', b'l',
            b'd',
        ];
        let mut obj = decode_object(&bytes).unwrap();
        obj.fields[0].1 = Tlv::Str("new!".into());
        let out = encode_object(&obj.fields);
        let again = decode_object(&out).unwrap();
        assert_eq!(again.get(405), Some(&Tlv::Str("new!".into())));
    }

    #[test]
    fn reports_trailing_blob_after_header() {
        let payload = [
            0x08, 0x01, 0x00, 0x00, 0x00, 0x95, 0x01, 0x06, 0x03, 0x00, 0x00, 0x00, b'k', b'e',
            b'y', 0x7b, 0x22, 0x76, 0x7d,
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(!obj.truncated);
        assert_eq!(obj.fields.len(), 1);
        assert_eq!(obj.trailing, 4);
    }

    #[test]
    fn stops_at_unknown_tag() {
        let payload = [
            0x08, 0x02, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00, 0x14, 0x03,
            0x7f, 0x02, 0x00, 0x00, 0x00,
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(obj.truncated);
        assert_eq!(obj.fields.len(), 1);
    }

    #[test]
    fn non_utf8_string_is_not_decoded() {
        // A string field whose bytes are not valid UTF-8 must truncate, so we
        // never hold a value we cannot reproduce exactly.
        let payload = [
            0x08, 0x01, 0x00, 0x00, 0x00, 0x95, 0x01, 0x06, 0x02, 0x00, 0x00, 0x00, 0xff, 0xfe,
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(obj.truncated);
        assert!(obj.fields.is_empty());
    }

    #[test]
    fn non_object_payload_is_none() {
        assert!(decode_object(&[]).is_none());
        assert!(decode_object(&[0x06, 0x01]).is_none());
    }
}
