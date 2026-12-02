//! Payload TLV decoder for Phoenix bridge host-call frames.
//!
//! Past the fixed [`crate::BridgeHeader`], a host-call payload is a typed
//! object. The grammar below was derived by decoding live 358.0 frames
//! on-device (binary facts, not third-party source):
//!
//! ```text
//! object : 0x08  count:u32   field * count
//! field  : key:u16  type:u8  value
//! value  : 0x03 -> u32 (little-endian integer)
//!          0x06 -> len:u32  bytes (UTF-8 string)
//! ```
//!
//! Only the tags confirmed from captured frames are decoded. Any other type
//! tag has an as-yet-unknown length, so the decoder cannot safely skip it; it
//! stops at that point and reports [`Object::truncated`] rather than guessing a
//! size and desyncing. The remaining tags (arrays, nested objects, …) are being
//! captured with a raw-payload tap and will be added as each is proven.

use crate::Value;

/// Type tag for a little-endian u32 integer field.
const TYPE_INT_U32: u8 = 0x03;
/// Type tag for a `u32` length-prefixed UTF-8 string field.
const TYPE_STRING: u8 = 0x06;
/// Leading tag that marks the start of an object (then a u32 field count).
const OBJECT_TAG: u8 = 0x08;

/// A decoded host-call payload object: its fields in wire order, and whether
/// decoding stopped early at a not-yet-known type tag.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    /// `(field key, value)` pairs, in the order they appear on the wire.
    pub fields: Vec<(u16, Value)>,
    /// True if decoding stopped before `count` fields because it reached an
    /// unknown type tag or ran off the end of the buffer. The fields decoded
    /// before that point are still valid.
    pub truncated: bool,
}

impl Object {
    /// First value stored under `key`, if any.
    #[must_use]
    pub fn get(&self, key: u16) -> Option<&Value> {
        self.fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// Compact one-line rendering for logs, e.g. `{417=13, 405="account"}`
    /// with a trailing `…` when truncated.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut s = String::from("{");
        for (i, (k, v)) in self.fields.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            match v {
                Value::Int(n) => s.push_str(&format!("{k}={n}")),
                Value::Str(t) => s.push_str(&format!("{k}={t:?}")),
                other => s.push_str(&format!("{k}={other:?}")),
            }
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

/// Decode a host-call payload as a typed object. Returns `None` if the payload
/// is not an object (does not start with the object tag + a u32 count); returns
/// `Some` with `truncated = true` if it is an object but hits an unknown tag or
/// a short buffer partway through.
#[must_use]
pub fn decode_object(payload: &[u8]) -> Option<Object> {
    let rd_u16 = |p: &[u8], o: usize| u16::from_le_bytes([p[o], p[o + 1]]);
    let rd_u32 = |p: &[u8], o: usize| u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]);

    if payload.len() < 5 || payload[0] != OBJECT_TAG {
        return None;
    }
    let count = rd_u32(payload, 1) as usize;
    let mut pos = 5usize;
    let mut fields = Vec::with_capacity(count.min(64));

    for _ in 0..count {
        // field header: key:u16, type:u8
        if pos + 3 > payload.len() {
            return Some(Object {
                fields,
                truncated: true,
            });
        }
        let key = rd_u16(payload, pos);
        let ty = payload[pos + 2];
        pos += 3;

        match ty {
            TYPE_INT_U32 => {
                if pos + 4 > payload.len() {
                    return Some(Object {
                        fields,
                        truncated: true,
                    });
                }
                fields.push((key, Value::Int(i64::from(rd_u32(payload, pos)))));
                pos += 4;
            }
            TYPE_STRING => {
                if pos + 4 > payload.len() {
                    return Some(Object {
                        fields,
                        truncated: true,
                    });
                }
                let len = rd_u32(payload, pos) as usize;
                pos += 4;
                if pos + len > payload.len() {
                    return Some(Object {
                        fields,
                        truncated: true,
                    });
                }
                let s = String::from_utf8_lossy(&payload[pos..pos + len]).into_owned();
                fields.push((key, Value::Str(s)));
                pos += len;
            }
            // Unknown type: its length is not yet proven, so stop rather than
            // guess a size and desync the rest of the object.
            _ => {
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
        // Real op=0x39 payload: object with two u32 fields (keys 417, 438).
        let payload = [
            0x08, 0x02, 0x00, 0x00, 0x00, // object, count=2
            0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00, // key=417 int=13
            0xb6, 0x01, 0x03, 0x60, 0x00, 0x00, 0x00, // key=438 int=96
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(!obj.truncated);
        assert_eq!(obj.fields.len(), 2);
        assert_eq!(obj.get(417), Some(&Value::Int(13)));
        assert_eq!(obj.get(438), Some(&Value::Int(96)));
    }

    #[test]
    fn decodes_string_field() {
        // Real op=0x34 store call: one string field "account" (key 405).
        let payload = [
            0x08, 0x01, 0x00, 0x00, 0x00, // object, count=1
            0x95, 0x01, 0x06, 0x07, 0x00, 0x00, 0x00, // key=405 string len=7
            b'a', b'c', b'c', b'o', b'u', b'n', b't',
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(!obj.truncated);
        assert_eq!(obj.get(405), Some(&Value::Str("account".into())));
        assert_eq!(obj.summary(), "{405=\"account\"}");
    }

    #[test]
    fn mixed_int_then_string() {
        // count=2: int field, then a 4-byte string.
        let payload = [
            0x08, 0x02, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x05, 0x00, 0x00, 0x00, 0xa5, 0x01,
            0x06, 0x04, 0x00, 0x00, 0x00, b't', b'e', b's', b't',
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(!obj.truncated);
        assert_eq!(obj.get(417), Some(&Value::Int(5)));
        assert_eq!(obj.get(421), Some(&Value::Str("test".into())));
    }

    #[test]
    fn stops_at_unknown_tag_but_keeps_prior_fields() {
        // count=2: one good int field, then an unproven type tag 0x07.
        let payload = [
            0x08, 0x02, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00, 0x14, 0x03,
            0x07, 0x02, 0x00, 0x00, 0x00,
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(obj.truncated, "must flag the unknown tag");
        assert_eq!(obj.fields.len(), 1);
        assert_eq!(obj.get(417), Some(&Value::Int(13)));
    }

    #[test]
    fn non_object_payload_is_none() {
        assert!(decode_object(&[]).is_none());
        assert!(decode_object(&[0x06, 0x01]).is_none()); // not the object tag
    }

    #[test]
    fn short_count_truncates() {
        // Claims 3 fields but only one is present.
        let payload = [
            0x08, 0x03, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00,
        ];
        let obj = decode_object(&payload).expect("object");
        assert!(obj.truncated);
        assert_eq!(obj.fields.len(), 1);
    }
}
