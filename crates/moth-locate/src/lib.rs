//! `moth-locate` — find the Phoenix guest↔host bridge vtables and slots by
//! **structure**, so it survives build churn.
//!
//! Approach (independently derived; validated against 357.0/124398 and
//! 358.0/125070 `PhoenixFatClient`):
//!
//! 1. One wildcarded signature anchors the function where the guest publishes
//!    its vtable and wraps the host callbacks. Only the `adrp`/`add`/`bl`
//!    immediates differ between builds, so they are the wildcards; the
//!    surrounding instruction run is fixed. It matches **exactly once** on both
//!    builds.
//! 2. Two `adrp`/`add` pairs inside the match build the two vtable addresses —
//!    the host callbacks' vtable (into `x1`) and the guest's (into `x8`).
//! 3. The slot offsets are confirmed by the Rust trait-object vtable *shape*
//!    (`[drop, size=0x18, align=0x8, method0@0x18, dispatch@0x20, …]`), not a
//!    fragile instruction pattern: `dispatch = guest+0x20`, `call = host+0x18`.
//!    Both targets must resolve to code.
//!
//! This works on a file image (here, and the patcher) and, behind a thin
//! address-translation adapter, on the live mapped image on-device.

use moth_sigscan::Pattern;

/// Minimal segment record (name, vm range, file range) — all `moth-locate`
/// needs for vm↔file translation. Parsed inline so the crate depends only on
/// the signature scanner.
struct Seg {
    name: String,
    vmaddr: u64,
    vmsize: u64,
    fileoff: u64,
}

const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_SEGMENT_64: u32 = 0x19;

fn rd_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}
fn rd_u64(b: &[u8], at: usize) -> Option<u64> {
    b.get(at..at + 8)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// Decode the virtual address built by an `adrp xN; add xN, xN, #lo` pair
/// located at byte offset `at` in `code`, whose program counter is `pc_va`.
/// Reusable by the on-device locator (which supplies mapped `__TEXT` bytes and
/// base-relative VAs). Returns `None` if the two words are not such a pair.
#[must_use]
pub fn decode_adrp_add(code: &[u8], at: usize, pc_va: u64) -> Option<u64> {
    let adrp = rd_u32(code, at)?;
    let add = rd_u32(code, at + 4)?;
    if adrp & 0x9F00_0000 != 0x9000_0000 {
        return None; // not an adrp
    }
    if add & 0xFF80_0000 != 0x9100_0000 {
        return None; // not a shift-0 64-bit add
    }
    let immlo = ((adrp >> 29) & 0x3) as i64;
    let immhi = ((adrp >> 5) & 0x7_FFFF) as i64;
    let imm = (((immhi << 2) | immlo) << 43) >> 43; // sign-extend 21 bits
    let pc_page = (pc_va as i64) & !0xFFF;
    let lo = ((add >> 10) & 0xFFF) as i64;
    Some((pc_page + (imm << 12) + lo) as u64)
}

fn parse_segments(bytes: &[u8]) -> Result<Vec<Seg>, LocateError> {
    if rd_u32(bytes, 0) != Some(MH_MAGIC_64) {
        return Err(LocateError::Macho(
            "not a thin 64-bit little-endian Mach-O".into(),
        ));
    }
    let ncmds = rd_u32(bytes, 16).ok_or_else(|| LocateError::Macho("truncated header".into()))?;
    let mut segs = Vec::new();
    let mut cursor = 32usize;
    for _ in 0..ncmds {
        let cmd = rd_u32(bytes, cursor).ok_or_else(|| LocateError::Macho("truncated lc".into()))?;
        let sz = rd_u32(bytes, cursor + 4)
            .ok_or_else(|| LocateError::Macho("truncated lc".into()))? as usize;
        if sz < 8 || cursor + sz > bytes.len() {
            return Err(LocateError::Macho("bad load command size".into()));
        }
        if cmd == LC_SEGMENT_64 {
            let name = {
                let raw = &bytes[cursor + 8..cursor + 24];
                let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                String::from_utf8_lossy(&raw[..end]).into_owned()
            };
            segs.push(Seg {
                name,
                vmaddr: rd_u64(bytes, cursor + 24).unwrap_or(0),
                vmsize: rd_u64(bytes, cursor + 32).unwrap_or(0),
                fileoff: rd_u64(bytes, cursor + 40).unwrap_or(0),
            });
        }
        cursor += sz;
    }
    Ok(segs)
}

/// Unified guest/host "boxing" signature. Fixed bytes are the build-invariant
/// instructions; `??` are the per-build `adrp`/`add`/`bl` immediates.
pub const BOX_SIG: &str = "\
    ?? ?? ?? ?? ?? ?? ?? ?? e8 23 00 91 ?? ?? ?? ?? 00 03 80 52 ?? ?? ?? ?? \
    e0 01 00 b4 e0 83 c0 3c 00 00 80 3d e8 0f 40 f9 08 08 00 f9 ?? ?? ?? ?? \
    ?? ?? ?? ?? e0 a3 00 a9 e0 23 00 91 e1 03 13 aa";

/// Byte offset of the host-vtable `adrp x1; add x1` pair within a match.
pub const HOST_ADRP_AT: usize = 0;
/// Byte offset of the guest-vtable `adrp x8; add x8` pair within a match.
pub const GUEST_ADRP_AT: usize = 44;

/// `dispatch` slot in the guest vtable (host→guest). Confirmed by shape.
pub const DISPATCH_OFF: usize = 0x20;
/// `call` slot in the host-callbacks vtable (guest→host).
pub const CALL_OFF: usize = 0x18;

/// Rust vtable sentinels used to confirm the layout before trusting offsets.
const VT_SIZE: u64 = 0x18;
const VT_ALIGN: u64 = 0x8;

/// Masks the chained-fixup / pointer-auth tag off an on-disk pointer to recover
/// its virtual address (low 48 bits). On the live image dyld has already
/// resolved these; the memory adapter supplies raw pointers instead.
const VA_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

#[derive(thiserror::Error, Debug)]
pub enum LocateError {
    #[error("not a parseable Mach-O: {0}")]
    Macho(String),
    #[error("no __TEXT segment")]
    NoText,
    #[error("boxing signature matched {0} times (want exactly 1)")]
    SigCount(usize),
    #[error("{0}: address load is not an adrp+add pair")]
    BadAdrpAdd(&'static str),
    #[error("virtual address {0:#x} is not mapped in any segment")]
    Unmapped(u64),
    #[error("{what} vtable at {vtable:#x} failed the Rust-vtable shape check ({detail})")]
    BadVtable {
        what: &'static str,
        vtable: u64,
        detail: &'static str,
    },
    #[error("{what} slot target {target:#x} is not in __TEXT")]
    NotCode { what: &'static str, target: u64 },
}

/// Where the bridge lives, in image virtual addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BridgeLayout {
    pub host_vtable: u64,
    pub guest_vtable: u64,
    pub dispatch_off: usize,
    pub call_off: usize,
    /// Resolved (masked) code targets, for logging/sanity.
    pub dispatch_target: u64,
    pub call_target: u64,
}

struct FileImage<'a> {
    bytes: &'a [u8],
    segs: Vec<Seg>,
    text_vmaddr: u64,
    text_fileoff: u64,
    text_vmsize: u64,
}

impl<'a> FileImage<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, LocateError> {
        let segs = parse_segments(bytes)?;
        let text = segs
            .iter()
            .find(|s| s.name == "__TEXT")
            .ok_or(LocateError::NoText)?;
        let (text_vmaddr, text_fileoff, text_vmsize) = (text.vmaddr, text.fileoff, text.vmsize);
        Ok(Self {
            bytes,
            segs,
            text_vmaddr,
            text_fileoff,
            text_vmsize,
        })
    }

    /// File offset in __TEXT -> its virtual address.
    fn text_va(&self, file_off: usize) -> u64 {
        self.text_vmaddr + (file_off as u64 - self.text_fileoff)
    }

    fn vm_to_file(&self, va: u64) -> Result<usize, LocateError> {
        for s in &self.segs {
            if va >= s.vmaddr && va < s.vmaddr + s.vmsize {
                return Ok((s.fileoff + (va - s.vmaddr)) as usize);
            }
        }
        Err(LocateError::Unmapped(va))
    }

    fn u64_va(&self, va: u64) -> Result<u64, LocateError> {
        let f = self.vm_to_file(va)?;
        self.bytes
            .get(f..f + 8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
            .ok_or(LocateError::Unmapped(va))
    }

    fn is_code(&self, va: u64) -> bool {
        va >= self.text_vmaddr && va < self.text_vmaddr + self.text_vmsize
    }

    /// Decode the address built by an `adrp xN; add xN, xN, #lo` pair at a
    /// given file offset (whose PC is its __TEXT virtual address).
    fn adrp_add(&self, file_off: usize, what: &'static str) -> Result<u64, LocateError> {
        decode_adrp_add(self.bytes, file_off, self.text_va(file_off))
            .ok_or(LocateError::BadAdrpAdd(what))
    }

    /// Confirm a Rust trait vtable's size/align sentinels.
    fn check_vtable(&self, vtable: u64, what: &'static str) -> Result<(), LocateError> {
        let size = self
            .u64_va(vtable + 0x08)
            .map_err(|_| LocateError::BadVtable {
                what,
                vtable,
                detail: "size unmapped",
            })?;
        let align = self
            .u64_va(vtable + 0x10)
            .map_err(|_| LocateError::BadVtable {
                what,
                vtable,
                detail: "align unmapped",
            })?;
        if size != VT_SIZE || align != VT_ALIGN {
            return Err(LocateError::BadVtable {
                what,
                vtable,
                detail: "size/align mismatch",
            });
        }
        Ok(())
    }

    /// Read a vtable slot and mask it to its code virtual address.
    fn slot_target(&self, vtable: u64, off: usize, what: &'static str) -> Result<u64, LocateError> {
        let raw = self.u64_va(vtable + off as u64)?;
        let target = raw & VA_MASK;
        if !self.is_code(target) {
            return Err(LocateError::NotCode { what, target });
        }
        Ok(target)
    }
}

/// Locate the bridge in a `PhoenixFatClient` file image.
pub fn locate(image: &[u8]) -> Result<BridgeLayout, LocateError> {
    let img = FileImage::new(image)?;
    let pattern = Pattern::parse(BOX_SIG).expect("BOX_SIG is a valid pattern");
    let hits = pattern.find_all(image);
    if hits.len() != 1 {
        return Err(LocateError::SigCount(hits.len()));
    }
    let m = hits[0];

    let host_vtable = img.adrp_add(m + HOST_ADRP_AT, "host vtable")?;
    let guest_vtable = img.adrp_add(m + GUEST_ADRP_AT, "guest vtable")?;

    img.check_vtable(guest_vtable, "guest")?;
    img.check_vtable(host_vtable, "host")?;

    let dispatch_target = img.slot_target(guest_vtable, DISPATCH_OFF, "dispatch")?;
    let call_target = img.slot_target(host_vtable, CALL_OFF, "call")?;

    Ok(BridgeLayout {
        host_vtable,
        guest_vtable,
        dispatch_off: DISPATCH_OFF,
        call_off: CALL_OFF,
        dispatch_target,
        call_target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_sig_is_valid() {
        assert!(Pattern::parse(BOX_SIG).is_ok());
    }

    #[test]
    fn real_binaries() {
        // Validate against the real binaries when provided:
        //   MOTH_PHOENIX_FATCLIENT=.../357/PhoenixFatClient \
        //   MOTH_PHOENIX_FATCLIENT_358=.../358/PhoenixFatClient \
        //     cargo test -p moth-locate -- --nocapture
        let cases = [
            (
                "357",
                std::env::var("MOTH_PHOENIX_FATCLIENT").ok(),
                0x5549700u64,
                0x5548338u64,
            ),
            (
                "358",
                std::env::var("MOTH_PHOENIX_FATCLIENT_358").ok(),
                0x58866c8,
                0x5883e70,
            ),
        ];
        let mut ran = 0;
        for (label, path, want_guest, want_host) in cases {
            let Some(path) = path else {
                eprintln!("skip {label}: env not set");
                continue;
            };
            ran += 1;
            let bytes = std::fs::read(path).unwrap();
            let b = locate(&bytes).unwrap_or_else(|e| panic!("{label}: {e}"));
            eprintln!("{label}: {b:#x?}");
            assert_eq!(b.guest_vtable, want_guest, "{label} guest vtable");
            assert_eq!(b.host_vtable, want_host, "{label} host vtable");
            assert_eq!(b.dispatch_off, 0x20);
            assert_eq!(b.call_off, 0x18);
        }
        if ran == 0 {
            eprintln!("no binaries provided; set MOTH_PHOENIX_FATCLIENT[_358]");
        }
    }
}
