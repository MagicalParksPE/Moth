//! Payload TLV decoder for Phoenix bridge host-call frames.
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
//!   0x03 -> u32 (little-endian integer)
//!   0x06 -> len:u32  bytes (UTF-8 string)
//!   0x07 -> array  (count:u32 then bare typed elements)
//!   0x08 -> object (count:u32 then keyed fields)
//! ```
//!
//! Only tags confirmed from captured frames are decoded. Any other type tag has
//! an as-yet-unknown length, so the decoder cannot safely skip it: it stops and
//! reports [`Object::truncated`] rather than guessing a size and desyncing.

use crate::Value;

const TYPE_INT_U32: u8 = 0x03;
const TYPE_STRING: u8 = 0x06;
const TYPE_ARRAY: u8 = 0x07;
const TYPE_OBJECT: u8 = 0x08;

/// A decoded host-call payload object: its top-level fields in wire order, and
/// whether decoding stopped early at a not-yet-known type tag.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    /// `(field key, value)` pairs, in wire order. Nested objects appear as
    /// [`Value::Map`] (keys are the field numbers, stringified) and arrays as
    /// [`Value::List`].
    pub fields: Vec<(u16, Value)>,
    /// True if decoding stopped before all fields because it reached an unknown
    /// type tag or ran off the end. Fields decoded before that point are valid.
    pub truncated: bool,
}

impl Object {
    /// First value stored under `key`, if any.
    #[must_use]
    pub fn get(&self, key: u16) -> Option<&Value> {
        self.fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// Compact one-line rendering for logs, e.g. `{477=[{394="…", …}]}` with a
    /// trailing `…` when truncated.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut s = String::from("{");
        for (i, (k, v)) in self.fields.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&format!("{k}="));
            fmt_value(v, &mut s);
        }
        if self.truncated {
            s.push_str(if self.fields.is_empty() {
                "…"
            } else {
                ", …"
            });
        }
        s.push('}');
        s
    }
}

fn fmt_value(v: &Value, out: &mut String) {
    match v {
        Value::Int(n) => out.push_str(&n.to_string()),
        Value::Str(t) => out.push_str(&format!("{t:?}")),
        Value::List(items) => {
            out.push('[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_value(it, out);
            }
            out.push(']');
        }
        Value::Map(pairs) => {
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("{k}="));
                fmt_value(val, out);
            }
            out.push('}');
        }
        other => out.push_str(&format!("{other:?}")),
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

/// Decode one typed value beginning at `pos` with the given `ty`. Returns the
/// value and the position just past it, or `None` on an unknown tag or a short
/// buffer (either of which forces the caller to report truncation).
fn decode_value(p: &[u8], pos: usize, ty: u8) -> Option<(Value, usize)> {
    match ty {
        TYPE_INT_U32 => {
            if pos + 4 > p.len() {
                return None;
            }
            Some((Value::Int(i64::from(rd_u32(p, pos))), pos + 4))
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
            let s = String::from_utf8_lossy(&p[start..start + len]).into_owned();
            Some((Value::Str(s), start + len))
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
            Some((Value::List(items), cur))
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
                pairs.push((key.to_string(), val));
                cur = next;
            }
            Some((Value::Map(pairs), cur))
        }
        _ => None, // unknown type: length unknown, cannot continue safely
    }
}

/// Decode a host-call payload as a typed object. Returns `None` if the payload
/// is not an object (does not start with the object tag + a u32 count); returns
/// `Some` with `truncated = true` if it is an object but hits an unknown tag or
/// a short buffer partway through.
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
            });
        }
        let key = rd_u16(payload, pos);
        let ty = payload[pos + 2];
        match decode_value(payload, pos + 3, ty) {
            Some((val, next)) => {
                fields.push((key, val));
                pos = next;
            }
            // Unknown tag or short buffer: stop honestly, keep prior fields.
            None => {
                return Some(Object {
                    fields,
                    truncated: true,
                })
            }
        }
    }

    Some(Object {
        fields,
        truncated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_heartbeat_two_int_fields() {
        let payload = [
            0x08, 0x02, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00, 0xb6, 0x01,
            0x03, 0x60, 0x00, 0x00, 0x00,
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(!obj.truncated);
        assert_eq!(obj.get(417), Some(&Value::Int(13)));
        assert_eq!(obj.get(438), Some(&Value::Int(96)));
    }

    #[test]
    fn decodes_string_field() {
        let payload = [
            0x08, 0x01, 0x00, 0x00, 0x00, 0x95, 0x01, 0x06, 0x07, 0x00, 0x00, 0x00, b'a', b'c',
            b'c', b'o', b'u', b'n', b't',
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(!obj.truncated);
        assert_eq!(obj.get(405), Some(&Value::Str("account".into())));
    }

    #[test]
    fn decodes_array_of_nested_objects() {
        // Real op=0x23 shape, trimmed: one array field (key 477) of one nested
        // object with a string, a string, and a one-element string array.
        let payload = [
            0x08, 0x01, 0x00, 0x00, 0x00, // object count=1
            0xdd, 0x01, 0x07, 0x01, 0x00, 0x00, 0x00, // key=477 array count=1
            0x08, 0x03, 0x00, 0x00, 0x00, // element: object count=3
            0x8a, 0x01, 0x06, 0x03, 0x00, 0x00, 0x00, b'a', b'b', b'c', // key=394 "abc"
            0xda, 0x01, 0x06, 0x01, 0x00, 0x00, 0x00, b'k', // key=474 "k"
            0xdb, 0x01, 0x07, 0x01, 0x00, 0x00, 0x00, // key=475 array count=1
            0x06, 0x07, 0x00, 0x00, 0x00, b'c', b'o', b'm', b'm', b'a', b'n',
            b'd', // "command"
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(!obj.truncated, "fully decodes: {}", obj.summary());
        let Some(Value::List(items)) = obj.get(477) else {
            panic!("field 477 should be a list: {:?}", obj.fields);
        };
        assert_eq!(items.len(), 1);
        let Value::Map(inner) = &items[0] else {
            panic!("element should be an object");
        };
        assert_eq!(inner[0], ("394".into(), Value::Str("abc".into())));
        assert_eq!(inner[2].0, "475");
        assert_eq!(inner[2].1, Value::List(vec![Value::Str("command".into())]));
    }

    #[test]
    fn stops_at_unknown_tag_but_keeps_prior_fields() {
        // one good int field, then an unproven type tag 0x05.
        let payload = [
            0x08, 0x02, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00, 0x14, 0x03,
            0x05, 0x02, 0x00, 0x00, 0x00,
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(obj.truncated, "must flag the unknown tag");
        assert_eq!(obj.fields.len(), 1);
        assert_eq!(obj.get(417), Some(&Value::Int(13)));
    }

    #[test]
    fn non_object_payload_is_none() {
        assert!(decode_object(&[]).is_none());
        assert!(decode_object(&[0x06, 0x01]).is_none());
    }

    #[test]
    fn short_count_truncates() {
        let payload = [
            0x08, 0x03, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00,
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(obj.truncated);
        assert_eq!(obj.fields.len(), 1);
    }
}
