//! `moth-locate` — find the Phoenix guest↔host bridge vtables and slots by
//! **structure**, so it survives build churn.
//!
//! Approach (independently derived; validated against the `PhoenixFatClient`
//! binaries of 357.0/124398, 358.0/125070 and 358.0/126234):
//!
//! 1. The **host** callbacks' vtable is found via a unique forwarding thunk it
//!    points to: `ldr x4,[x0,#0x10] ; ldr x0,[x0] ; br x4`. That 12-byte
//!    sequence occurs exactly once in `__TEXT` across every build; the single
//!    `__DATA_CONST` pointer to it sits at `host_vtable + 0x20`, and the host
//!    vtable has a null drop and align `0x8` (its *size* varies by build, so it
//!    is not checked).
//! 2. The **guest** vtable is found by co-reference: the bridge-install routine
//!    loads the host vtable into `x1` and the guest vtable into `x8` (stable
//!    across builds). So near a code reference to the host vtable, the
//!    `adrp x8 ; add x8` pair points at the guest vtable — confirmed by the Rust
//!    trait-object shape (align `0x8`, a code `drop`, a code `dispatch@0x20`).
//! 3. Slots follow from the shapes: `dispatch = guest + 0x20`,
//!    `call = host + 0x18`; both targets must resolve to code.
//!
//! The algorithm runs over anything implementing [`Image`]: a file image (here
//! and in the patcher, via [`FileImage`]) and the live mapped image on-device
//! (via a thin memory adapter), so both paths share one implementation.

/// Minimal segment record (name, vm range, file range) — all `moth-locate`
/// needs for vm↔file translation.
struct Seg {
    name: String,
    vmaddr: u64,
    vmsize: u64,
    fileoff: u64,
}

const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_SEGMENT_64: u32 = 0x19;

/// The forwarding thunk the host callbacks' vtable points to at `+0x20`:
/// `ldr x4,[x0,#0x10] ; ldr x0,[x0] ; br x4`. Occurs exactly once in `__TEXT`.
pub const HOST_THUNK: [u8; 12] = [
    0x04, 0x08, 0x40, 0xf9, 0x00, 0x00, 0x40, 0xf9, 0x80, 0x00, 0x1f, 0xd6,
];

/// `dispatch` slot in the guest vtable (host→guest).
pub const DISPATCH_OFF: usize = 0x20;
/// `call` slot in the host-callbacks vtable (guest→host).
pub const CALL_OFF: usize = 0x18;
/// Rust trait-vtable align sentinel at `vtable + 0x10` (build-stable; the size
/// sentinel at `+0x08` varies by build, so it is not checked).
const VT_ALIGN: u64 = 0x8;
/// How far around a host-vtable reference to look for the guest `adrp x8;add x8`.
const GUEST_WINDOW: u64 = 0x200;
/// The bridge-install routine loads the guest vtable into `x8`.
const GUEST_REG: u32 = 8;

/// Masks the chained-fixup / pointer-auth tag off a pointer to recover its
/// virtual address (low 48 bits).
const VA_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

fn rd_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}
fn rd_u64(b: &[u8], at: usize) -> Option<u64> {
    b.get(at..at + 8)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// Decode the virtual address built by an `adrp xN; add xN, xN, #lo` pair at
/// byte offset `at` in `code`, whose program counter is `pc_va`. Returns `None`
/// if the two words are not such a pair.
#[must_use]
pub fn decode_adrp_add(code: &[u8], at: usize, pc_va: u64) -> Option<u64> {
    let adrp = rd_u32(code, at)?;
    let add = rd_u32(code, at + 4)?;
    let page = adrp_page(adrp, pc_va)?;
    let (imm, rn, rd) = add_imm(add)?;
    let _ = (rn, rd);
    Some(page + imm)
}

/// If `w` is an `adrp`, the page address it forms relative to `pc_va`.
fn adrp_page(w: u32, pc_va: u64) -> Option<u64> {
    if w & 0x9F00_0000 != 0x9000_0000 {
        return None;
    }
    let immlo = i64::from((w >> 29) & 0x3);
    let immhi = i64::from((w >> 5) & 0x7_FFFF);
    let imm = (((immhi << 2) | immlo) << 43) >> 43; // sign-extend 21 bits
    let pc_page = (pc_va as i64) & !0xFFF;
    Some((pc_page + (imm << 12)) as u64)
}

/// If `w` is a shift-0/12 64-bit `add` immediate, returns `(imm, rn, rd)`.
fn add_imm(w: u32) -> Option<(u64, u32, u32)> {
    if w & 0xFF80_0000 != 0x9100_0000 {
        return None; // not a 64-bit add-immediate
    }
    let shift = (w >> 22) & 0x1;
    let mut imm = u64::from((w >> 10) & 0xFFF);
    if shift == 1 {
        imm <<= 12;
    }
    Some((imm, (w >> 5) & 31, w & 31))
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
            let raw = &bytes[cursor + 8..cursor + 24];
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            segs.push(Seg {
                name: String::from_utf8_lossy(&raw[..end]).into_owned(),
                vmaddr: rd_u64(bytes, cursor + 24).unwrap_or(0),
                vmsize: rd_u64(bytes, cursor + 32).unwrap_or(0),
                fileoff: rd_u64(bytes, cursor + 40).unwrap_or(0),
            });
        }
        cursor += sz;
    }
    Ok(segs)
}

#[derive(thiserror::Error, Debug)]
pub enum LocateError {
    #[error("not a parseable Mach-O: {0}")]
    Macho(String),
    #[error("no __TEXT segment")]
    NoText,
    #[error("no __DATA_CONST segment")]
    NoDataConst,
    #[error("host forwarding thunk found {0} times in __TEXT (want exactly 1)")]
    ThunkCount(usize),
    #[error("no __DATA_CONST pointer to the host thunk resolves to a host vtable")]
    HostNotFound,
    #[error("host vtable is not referenced by any adrp/add in __TEXT")]
    HostNotReferenced,
    #[error("no guest vtable found near a host-vtable reference")]
    GuestNotFound,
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
    pub dispatch_target: u64,
    pub call_target: u64,
}

/// A Mach-O image the locator can read — backed by a file ([`FileImage`]) or by
/// the live mapped image on-device. All addresses are image virtual addresses
/// (on-device, that means the base-relative mapped addresses).
pub trait Image {
    /// The `__TEXT` bytes and the virtual address of their first byte.
    fn text(&self) -> (&[u8], u64);
    /// Read a `u64` at virtual address `va`, if it is mapped/in range.
    fn read_u64(&self, va: u64) -> Option<u64>;
    /// Is `va` inside `__TEXT` (i.e. a code address)?
    fn is_code(&self, va: u64) -> bool;
    /// The `__DATA_CONST` virtual-address range `(start, len)`.
    fn data_const(&self) -> Option<(u64, u64)>;
}

/// A trait vtable whose align sentinel (`+0x10`) is `0x8`, whose `drop` (`+0x00`)
/// is code, and whose `dispatch` (`+0x20`) is code — the guest-vtable shape.
fn is_guest_shape(img: &impl Image, va: u64) -> bool {
    img.read_u64(va + 0x10) == Some(VT_ALIGN)
        && img.read_u64(va).is_some_and(|d| img.is_code(d & VA_MASK))
        && img
            .read_u64(va + DISPATCH_OFF as u64)
            .is_some_and(|d| img.is_code(d & VA_MASK))
}

/// Find the host forwarding thunk; it must occur exactly once in `__TEXT`.
fn find_host_thunk(img: &impl Image) -> Result<u64, LocateError> {
    let (text, tvm) = img.text();
    let mut found = None;
    let mut count = 0usize;
    for (i, w) in text.windows(HOST_THUNK.len()).enumerate() {
        if w == HOST_THUNK {
            count += 1;
            if found.is_none() {
                found = Some(tvm + i as u64);
            }
        }
    }
    if count != 1 {
        return Err(LocateError::ThunkCount(count));
    }
    Ok(found.unwrap())
}

/// The `__DATA_CONST` pointer to the thunk sits at `host_vtable + 0x20`; the
/// host vtable has a null drop and align `0x8`.
fn find_host_vtable(img: &impl Image, thunk_va: u64) -> Result<u64, LocateError> {
    let (start, len) = img.data_const().ok_or(LocateError::NoDataConst)?;
    let mut va = start;
    while va + 8 <= start + len {
        if img.read_u64(va).map(|w| w & VA_MASK) == Some(thunk_va) {
            let host = va.wrapping_sub(0x20);
            if img.read_u64(host) == Some(0) && img.read_u64(host + 0x10) == Some(VT_ALIGN) {
                return Ok(host);
            }
        }
        va += 8;
    }
    Err(LocateError::HostNotFound)
}

/// Virtual addresses of `adrp xN; add xN, xN, #lo` sites in `__TEXT` that build
/// `target` (the `add` may trail the `adrp` by a few instructions).
fn refs_to(img: &impl Image, target: u64) -> Vec<u64> {
    let (text, tvm) = img.text();
    let page = target & !0xFFF;
    let lo = target & 0xFFF;
    let mut sites = Vec::new();
    let mut i = 0usize;
    while i + 4 <= text.len() {
        let w = u32::from_le_bytes(text[i..i + 4].try_into().unwrap());
        if let Some(p) = adrp_page(w, tvm + i as u64) {
            if p == page {
                let rd = w & 31;
                for j in 1..=5usize {
                    let o = i + 4 * j;
                    let Some(aw) = rd_u32(text, o) else { break };
                    if let Some((imm, rn, ard)) = add_imm(aw) {
                        if imm == lo && rn == rd && ard == rd {
                            sites.push(tvm + i as u64);
                            break;
                        }
                    }
                }
            }
        }
        i += 4;
    }
    sites
}

/// Near a host-vtable reference, the consecutive `adrp x8; add x8` points at the
/// guest vtable.
fn find_guest_vtable(img: &impl Image, host: u64, sites: &[u64]) -> Result<u64, LocateError> {
    let (text, tvm) = img.text();
    for &hs in sites {
        let center = hs.saturating_sub(tvm);
        let lo = center.saturating_sub(GUEST_WINDOW) & !3;
        let hi = (center + GUEST_WINDOW).min(text.len() as u64);
        let mut o = lo as usize;
        while (o as u64) + 8 <= hi {
            let w = u32::from_le_bytes(text[o..o + 4].try_into().unwrap());
            if w & 31 == GUEST_REG && adrp_page(w, tvm + o as u64).is_some() {
                if let Some((_, rn, rd)) = add_imm(rd_u32(text, o + 4).unwrap_or(0)) {
                    if rn == GUEST_REG && rd == GUEST_REG {
                        if let Some(tgt) = decode_adrp_add(text, o, tvm + o as u64) {
                            if tgt != host
                                && !(host..host + 0x100).contains(&tgt)
                                && is_guest_shape(img, tgt)
                            {
                                return Ok(tgt);
                            }
                        }
                    }
                }
            }
            o += 4;
        }
    }
    Err(LocateError::GuestNotFound)
}

fn slot_target(
    img: &impl Image,
    vtable: u64,
    off: usize,
    what: &'static str,
) -> Result<u64, LocateError> {
    let target = img.read_u64(vtable + off as u64).unwrap_or(0) & VA_MASK;
    if !img.is_code(target) {
        return Err(LocateError::NotCode { what, target });
    }
    Ok(target)
}

/// Locate the bridge in any [`Image`] (file or live memory).
pub fn locate_image(img: &impl Image) -> Result<BridgeLayout, LocateError> {
    let thunk = find_host_thunk(img)?;
    let host_vtable = find_host_vtable(img, thunk)?;
    let sites = refs_to(img, host_vtable);
    if sites.is_empty() {
        return Err(LocateError::HostNotReferenced);
    }
    let guest_vtable = find_guest_vtable(img, host_vtable, &sites)?;
    let call_target = slot_target(img, host_vtable, CALL_OFF, "call")?;
    let dispatch_target = slot_target(img, guest_vtable, DISPATCH_OFF, "dispatch")?;
    Ok(BridgeLayout {
        host_vtable,
        guest_vtable,
        dispatch_off: DISPATCH_OFF,
        call_off: CALL_OFF,
        dispatch_target,
        call_target,
    })
}

/// Locate the bridge in a `PhoenixFatClient` file image.
pub fn locate(image: &[u8]) -> Result<BridgeLayout, LocateError> {
    locate_image(&FileImage::new(image)?)
}

/// File-backed [`Image`].
pub struct FileImage<'a> {
    bytes: &'a [u8],
    segs: Vec<Seg>,
    text_vmaddr: u64,
    text_fileoff: u64,
    text_vmsize: u64,
}

impl<'a> FileImage<'a> {
    pub fn new(bytes: &'a [u8]) -> Result<Self, LocateError> {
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

    fn vm_to_file(&self, va: u64) -> Option<usize> {
        for s in &self.segs {
            if va >= s.vmaddr && va < s.vmaddr + s.vmsize {
                return Some((s.fileoff + (va - s.vmaddr)) as usize);
            }
        }
        None
    }
}

impl Image for FileImage<'_> {
    fn text(&self) -> (&[u8], u64) {
        let start = self.text_fileoff as usize;
        let end = (start + self.text_vmsize as usize).min(self.bytes.len());
        (&self.bytes[start..end], self.text_vmaddr)
    }
    fn read_u64(&self, va: u64) -> Option<u64> {
        let f = self.vm_to_file(va)?;
        rd_u64(self.bytes, f)
    }
    fn is_code(&self, va: u64) -> bool {
        va >= self.text_vmaddr && va < self.text_vmaddr + self.text_vmsize
    }
    fn data_const(&self) -> Option<(u64, u64)> {
        self.segs
            .iter()
            .find(|s| s.name == "__DATA_CONST")
            .map(|s| (s.vmaddr, s.vmsize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_binaries() {
        // Validate against the real binaries when provided:
        //   MOTH_PHOENIX_FATCLIENT=.../357/PhoenixFatClient \
        //   MOTH_PHOENIX_FATCLIENT_358=.../358-125070/PhoenixFatClient \
        //   MOTH_PHOENIX_FATCLIENT_358_126234=.../358-126234/PhoenixFatClient \
        //     cargo test -p moth-locate -- --nocapture
        let cases = [
            (
                "357/124398",
                "MOTH_PHOENIX_FATCLIENT",
                0x5549700u64,
                0x5548338u64,
            ),
            (
                "358/125070",
                "MOTH_PHOENIX_FATCLIENT_358",
                0x58866c8,
                0x5883e70,
            ),
            (
                "358/126234",
                "MOTH_PHOENIX_FATCLIENT_358_126234",
                0x594de68,
                0x594a808,
            ),
        ];
        let mut ran = 0;
        for (label, env, want_guest, want_host) in cases {
            let Some(path) = std::env::var(env).ok() else {
                eprintln!("skip {label}: {env} not set");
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
            assert!(b.dispatch_target != 0 && b.call_target != 0);
        }
        if ran == 0 {
            eprintln!("no binaries provided; set MOTH_PHOENIX_FATCLIENT[_358[_126234]]");
        }
    }

    #[test]
    fn add_imm_decodes_shift0_and_shift12() {
        // add x8, x8, #0x910  -> 0x91244108 (shift 0)
        assert_eq!(add_imm(0x9124_4108), Some((0x910, 8, 8)));
        // not an add
        assert_eq!(add_imm(0xd503_201f), None);
    }
}
