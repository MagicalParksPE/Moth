//! iOS vtable-swap glue — device-only (`--features ios-bridge` on macOS).
//!
//! This is the thin, `unsafe` marshalling layer. All policy decisions happen in
//! [`super::process`]; the trampolines here only convert raw C pointers to/from
//! byte slices and forward to the saved originals. The two slot ABIs and the
//! slot-location signature were confirmed on-device against 358.0 (host→guest
//! [`DispatchRet`], guest→host [`Answer`]); interception is transparent and
//! stable in both directions.

use core::ffi::c_void;
use core::sync::atomic::{AtomicUsize, Ordering};

use moth_wire::Direction;

/// Host → guest delivery. Returns a value the host consumes — a void trampoline
/// here crashed the host the instant the first dispatch returned (the staged
/// diagnostic pinned it to phase 1). We capture and forward the return
/// registers `x0:x1` ([`DispatchRet`]), which faithfully covers void, a scalar,
/// or a ≤16-byte struct return without needing to know which it is.
type DispatchFn = unsafe extern "C" fn(
    data: *mut c_void,
    bytes: *const u8,
    len: usize,
    out: *mut c_void,
) -> DispatchRet;

/// The host→guest dispatch return, taken as the two GP return registers. For a
/// true `void` dispatch these are ignored by the caller; for a scalar the value
/// is in `x0`; for a 16-byte struct it is `x0:x1`. Forwarding both verbatim is
/// correct in every one of those cases.
#[repr(C)]
pub struct DispatchRet {
    pub x0: usize,
    pub x1: usize,
}

/// Guest → host call: returns the host's 24-byte answer struct via x8.
/// Confirmed against 358.0 on-device (see [`Answer`]).
type CallFn = unsafe extern "C" fn(data: *mut c_void, bytes: *const u8, len: usize) -> Answer;

/// Host-call answer: a 24-byte, niche-tagged union returned via x8, confirmed on
/// 358.0 by dumping the raw words across many calls:
///
/// * `word0 == usize::MAX` → **Borrowed** `{ len: word1, ptr: word2 }` — a slice
///   into a shared response arena; nothing for the guest to free.
/// * otherwise → **Owned** `{ len: word0, ptr: word1, cap: word2 }` — a freshly
///   allocated buffer (every sample had `len == cap`).
///
/// The trampoline forwards whatever the host returned **verbatim**, so it never
/// interprets which variant this is. The only time Moth constructs one is to
/// answer a *dropped* call — see [`Answer::empty`].
#[repr(C)]
pub struct Answer {
    w0: usize,
    w1: usize,
    w2: usize,
}

/// A valid, readable zero-length buffer for a synthesised empty answer.
static EMPTY_RESPONSE: u8 = 0;

impl Answer {
    /// An empty response for a dropped guest→host call, in the common Borrowed
    /// shape: `word0 == usize::MAX`, zero length, and a valid (non-null,
    /// readable) zero-length pointer — the guest reads 0 bytes and has nothing
    /// to free. To be verified on-device the first time a drop sink runs.
    fn empty() -> Self {
        Self {
            w0: usize::MAX,
            w1: 0,
            w2: (&EMPTY_RESPONSE as *const u8) as usize,
        }
    }
}

static ORIG_DISPATCH: AtomicUsize = AtomicUsize::new(0);
static ORIG_CALL: AtomicUsize = AtomicUsize::new(0);

/// Addresses of the two writable vtable slots to swap.
pub struct Slots {
    pub dispatch_slot: *mut usize,
    pub call_slot: *mut usize,
}

extern "C" {
    fn _dyld_image_count() -> u32;
    fn _dyld_get_image_name(index: u32) -> *const core::ffi::c_char;
    fn _dyld_get_image_header(index: u32) -> *const c_void;
}

// Mach VM protection — the two vtables live in `__DATA_CONST`, which dyld
// remaps read-only after applying fixups. A plain `*slot = …` write faults.
// `mprotect` alone is not enough: dyld lowers the region's *max* protection to
// read-only, so we must request `VM_PROT_COPY`, which forces a private
// copy-on-write mapping we are allowed to make writable. This is a data page,
// not code, so W^X on jailed iOS does not apply.
const VM_PROT_READ: i32 = 0x1;
const VM_PROT_WRITE: i32 = 0x2;
const VM_PROT_COPY: i32 = 0x10;
const IOS_PAGE: usize = 0x4000; // 16 KiB on arm64 iOS

extern "C" {
    static mach_task_self_: u32;
    fn vm_protect(
        target_task: u32,
        address: usize,
        size: usize,
        set_maximum: i32,
        new_protection: i32,
    ) -> i32;
}

/// Make the page(s) containing `[addr, addr+len)` writable via copy-on-write.
/// Returns the mach `kern_return_t` (0 == KERN_SUCCESS).
unsafe fn unprotect(addr: usize, len: usize) -> i32 {
    let start = addr & !(IOS_PAGE - 1);
    let end = (addr + len + IOS_PAGE - 1) & !(IOS_PAGE - 1);
    vm_protect(
        mach_task_self_,
        start,
        end - start,
        0,
        VM_PROT_READ | VM_PROT_WRITE | VM_PROT_COPY,
    )
}

/// Locate the guest `dispatch` and host `call` vtable slots in the live
/// `PhoenixFatClient`, using the structural signature + decoders from
/// `moth-locate` (validated against 357.0 and 358.0). Returns the two writable
/// slot addresses.
///
/// # Safety
/// Reads dyld image tables and mapped code/data; valid while the image is
/// loaded (the process lifetime).
pub unsafe fn locate_slots() -> Result<Slots, &'static str> {
    let base = find_image("PhoenixFatClient").ok_or("PhoenixFatClient not loaded")?;
    let img = MemImage::new(base).ok_or("PhoenixFatClient segments unreadable")?;
    // Every read inside the locator is bounds-checked by `MemImage` against the
    // mapped image, so a wrong decode returns an error rather than faulting.
    let layout = moth_locate::locate_image(&img).map_err(|_| "bridge locate failed")?;
    Ok(Slots {
        dispatch_slot: (layout.guest_vtable as usize + layout.dispatch_off) as *mut usize,
        call_slot: (layout.host_vtable as usize + layout.call_off) as *mut usize,
    })
}

/// Live-memory [`moth_locate::Image`] over the mapped `PhoenixFatClient`. The
/// image is loaded at `base`; file virtual addresses map to `base + va`, so the
/// `__TEXT` vmaddr we report is `base` itself. Every read is bounds-checked to
/// the mapped image extent so a mis-decode can never fault the host process.
struct MemImage {
    base: usize,
    img_end: usize,
    text_len: usize,
    dc_start: u64,
    dc_len: u64,
}

impl MemImage {
    unsafe fn new(base: usize) -> Option<Self> {
        let text_len = text_vmsize(base)?;
        let img_end = base + image_vmsize(base).unwrap_or(text_len);
        let (dc_vmaddr, dc_vmsize) = seg_range(base, b"__DATA_CONST\0")?;
        Some(Self {
            base,
            img_end,
            text_len,
            dc_start: base as u64 + dc_vmaddr,
            dc_len: dc_vmsize,
        })
    }
}

impl moth_locate::Image for MemImage {
    fn text(&self) -> (&[u8], u64) {
        // Safe: __TEXT is mapped for the image (process) lifetime.
        let s = unsafe { core::slice::from_raw_parts(self.base as *const u8, self.text_len) };
        (s, self.base as u64)
    }
    fn read_u64(&self, va: u64) -> Option<u64> {
        let a = va as usize;
        if a >= self.base && a.checked_add(8)? <= self.img_end {
            Some(unsafe { core::ptr::read_unaligned(a as *const u64) })
        } else {
            None
        }
    }
    fn is_code(&self, va: u64) -> bool {
        let a = va as usize;
        a >= self.base && a < self.base + self.text_len
    }
    fn data_const(&self) -> Option<(u64, u64)> {
        Some((self.dc_start, self.dc_len))
    }
}

/// Read a named segment's `(vmaddr, vmsize)` from a mapped mach_header.
unsafe fn seg_range(base: usize, name: &[u8]) -> Option<(u64, u64)> {
    let hdr = base as *const u8;
    let rd32 = |off: usize| core::ptr::read_unaligned(hdr.add(off).cast::<u32>());
    let ncmds = rd32(16);
    let mut cursor = 32usize;
    for _ in 0..ncmds {
        let cmd = rd32(cursor);
        let sz = rd32(cursor + 4) as usize;
        if cmd == 0x19 {
            let nm = core::slice::from_raw_parts(hdr.add(cursor + 8), 16);
            if nm.starts_with(name) {
                let vmaddr = core::ptr::read_unaligned(hdr.add(cursor + 24).cast::<u64>());
                let vmsize = core::ptr::read_unaligned(hdr.add(cursor + 32).cast::<u64>());
                return Some((vmaddr, vmsize));
            }
        }
        cursor += sz;
    }
    None
}

/// Find a loaded image whose path contains `needle`; returns its page-aligned
/// mach_header address.
unsafe fn find_image(needle: &str) -> Option<usize> {
    for i in 0.._dyld_image_count() {
        let name = _dyld_get_image_name(i);
        if name.is_null() {
            continue;
        }
        if core::ffi::CStr::from_ptr(name)
            .to_string_lossy()
            .contains(needle)
        {
            return Some(_dyld_get_image_header(i) as usize);
        }
    }
    None
}

/// Read the `__TEXT` segment's vmsize from a mapped mach_header, to bound the
/// code scan to actually-mapped memory.
unsafe fn text_vmsize(base: usize) -> Option<usize> {
    let hdr = base as *const u8;
    let rd32 = |off: usize| core::ptr::read_unaligned(hdr.add(off).cast::<u32>());
    let ncmds = rd32(16);
    let mut cursor = 32usize;
    for _ in 0..ncmds {
        let cmd = rd32(cursor);
        let sz = rd32(cursor + 4) as usize;
        if cmd == 0x19 {
            let name = core::slice::from_raw_parts(hdr.add(cursor + 8), 16);
            if name.starts_with(b"__TEXT\0") {
                return Some(
                    core::ptr::read_unaligned(hdr.add(cursor + 32).cast::<u64>()) as usize,
                );
            }
        }
        cursor += sz;
    }
    None
}

/// Max `vmaddr + vmsize` across segments, i.e. the image's mapped extent, used
/// to bounds-check decoded addresses before dereferencing.
unsafe fn image_vmsize(base: usize) -> Option<usize> {
    let hdr = base as *const u8;
    let rd32 = |off: usize| core::ptr::read_unaligned(hdr.add(off).cast::<u32>());
    let ncmds = rd32(16);
    let mut cursor = 32usize;
    let mut end = 0usize;
    for _ in 0..ncmds {
        let cmd = rd32(cursor);
        let sz = rd32(cursor + 4) as usize;
        if cmd == 0x19 {
            let vmaddr = core::ptr::read_unaligned(hdr.add(cursor + 24).cast::<u64>()) as usize;
            let vmsize = core::ptr::read_unaligned(hdr.add(cursor + 32).cast::<u64>()) as usize;
            end = end.max(vmaddr + vmsize);
        }
        cursor += sz;
    }
    (end > 0).then_some(end)
}

/// Fault-safe, verbose diagnostic of the bridge-slot resolution: every step is
/// reported, and no out-of-bounds address is ever dereferenced. Read-only.
///
/// # Safety
/// Reads dyld tables and mapped memory of the loaded image.
pub unsafe fn locate_report() -> String {
    use core::fmt::Write;
    let mut out = String::new();
    let base = match find_image("PhoenixFatClient") {
        Some(b) => b,
        None => return "locate: PhoenixFatClient not loaded".into(),
    };
    let _ = writeln!(out, "locate: image base={base:#x}");
    let Some(img) = MemImage::new(base) else {
        out.push_str("locate: segments unreadable (no __TEXT/__DATA_CONST)");
        return out;
    };
    // Structural locate: host via the unique forwarding thunk, guest via the
    // x8 co-reference. Every read is bounds-checked inside MemImage.
    match moth_locate::locate_image(&img) {
        Ok(b) => {
            let dispatch = b.guest_vtable as usize + b.dispatch_off;
            let call = b.host_vtable as usize + b.call_off;
            let _ = writeln!(
                out,
                "locate: host_vtable={:#x} guest_vtable={:#x}",
                b.host_vtable, b.guest_vtable
            );
            let _ = writeln!(
                out,
                "locate: dispatch_slot={dispatch:#x} call_slot={call:#x}"
            );
            let _ = write!(
                out,
                "locate: dispatch_target={:#x} call_target={:#x} — OK",
                b.dispatch_target, b.call_target
            );
        }
        Err(e) => {
            let _ = write!(out, "locate: failed — {e}");
        }
    }
    out
}

/// Decide what to forward to `orig`, given the original frame bytes and the
/// chain's output. On pass-through (sinks returned the bytes unchanged) we must
/// forward the **caller's original pointer**, not a copy: Discord keeps some
/// bridge buffers past the call (async consumption), so handing it a pointer
/// into our short-lived `Vec` — freed when the trampoline returns — is a
/// use-after-free. Only when a sink actually rewrote the frame do we forward
/// our own buffer (whose contents the consumer must read synchronously; async
/// rewriting is a later concern).
#[inline]
unsafe fn forward_ptr(bytes: *const u8, len: usize, outb: &[u8]) -> (*const u8, usize) {
    let unchanged =
        outb.len() == len && (len == 0 || outb == core::slice::from_raw_parts(bytes, len));
    if unchanged {
        (bytes, len) // zero-copy: the caller's own, correctly-lived buffer
    } else {
        (outb.as_ptr(), outb.len())
    }
}

/// Trampoline installed in the guest's `dispatch` slot (host → guest). Observes
/// the frame through the sink chain, then forwards to the real dispatch and
/// returns its value verbatim.
unsafe extern "C" fn moth_dispatch(
    data: *mut c_void,
    bytes: *const u8,
    len: usize,
    out: *mut c_void,
) -> DispatchRet {
    let input = if bytes.is_null() || len == 0 {
        Vec::new()
    } else {
        core::slice::from_raw_parts(bytes, len).to_vec()
    };
    let orig: DispatchFn = core::mem::transmute(ORIG_DISPATCH.load(Ordering::SeqCst));
    // `None` (a drop-sink) does not deliver the frame to the guest; returning a
    // zero pair is inert for a delivery that produced no value.
    if let Some(outb) = super::process(Direction::HostToGuest, input) {
        let (p, l) = forward_ptr(bytes, len, &outb);
        orig(data, p, l, out)
    } else {
        DispatchRet { x0: 0, x1: 0 }
    }
}

/// Trampoline installed in the host-callbacks `call` slot (guest → host).
/// Observes the frame, forwards to the real host-call, and returns the host's
/// answer struct unchanged.
unsafe extern "C" fn moth_call(data: *mut c_void, bytes: *const u8, len: usize) -> Answer {
    let input = if bytes.is_null() || len == 0 {
        Vec::new()
    } else {
        core::slice::from_raw_parts(bytes, len).to_vec()
    };
    let orig: CallFn = core::mem::transmute(ORIG_CALL.load(Ordering::SeqCst));
    match super::process(Direction::GuestToHost, input) {
        Some(outb) => {
            let (p, l) = forward_ptr(bytes, len, &outb);
            orig(data, p, l)
        }
        // Dropped: synthesise an empty Borrowed answer. No drop-sinks run yet,
        // so this path is inert until the first drop sink ships.
        None => Answer::empty(),
    }
}

/// Locate and swap both vtable slots so frames route through the trampolines.
/// Call once, from the loader, after `PhoenixFatClient` is mapped; the sink
/// chain must already be installed so no frame is missed. Idempotent intent: on
/// any error the slots are left exactly as found.
///
/// # Safety
/// Writes raw function pointers into live vtable slots; the slot addresses and
/// ABIs must be correct for the running build (see [`locate_slots`]).
pub unsafe fn install() -> Result<(), &'static str> {
    let slots = locate_slots()?;

    // The two vtables live in `__DATA_CONST`; make their pages writable (COW)
    // before touching them, and bail without a partial swap if that is refused.
    let kr_d = unprotect(slots.dispatch_slot as usize, 8);
    let kr_c = unprotect(slots.call_slot as usize, 8);
    if kr_d != 0 || kr_c != 0 {
        return Err("vm_protect failed on a __DATA_CONST slot");
    }

    // Save the originals, then point both slots at our trampolines.
    ORIG_DISPATCH.store(*slots.dispatch_slot, Ordering::SeqCst);
    ORIG_CALL.store(*slots.call_slot, Ordering::SeqCst);
    *slots.dispatch_slot = moth_dispatch as *const () as usize;
    *slots.call_slot = moth_call as *const () as usize;

    log::info!("moth-bridge: bridge slots swapped — interception live");
    Ok(())
}
