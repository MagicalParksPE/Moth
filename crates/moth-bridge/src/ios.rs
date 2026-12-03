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

/// Host-call answer, 24-byte struct returned via x8 (confirmed on 358.0 by
/// dumping the raw sret words on-device): word0 is a flag/capacity sentinel
/// (observed `0xffff_ffff_ffff_ffff`), word1 the byte length, word2 the data
/// pointer. We never own or free this; it is the host's buffer, carried
/// through unchanged.
#[repr(C)]
pub struct Answer {
    pub flag: usize,
    pub len: usize,
    pub ptr: *mut u8,
}

static ORIG_DISPATCH: AtomicUsize = AtomicUsize::new(0);
static ORIG_CALL: AtomicUsize = AtomicUsize::new(0);

// DIAGNOSTIC (M3, temporary): capture the host-call answer struct for the first
// calls so the two observed `Answer` variants can be decoded, which is needed
// to synthesise a safe answer for a *dropped* guest→host call. Remove once the
// variants are understood.
static ANSWER_PROBES: AtomicUsize = AtomicUsize::new(0);

/// Log the input opcode and the returned answer words (flag/len/ptr) for the
/// first ~32 host calls, to `Documents/moth-answer.txt` (synchronous append).
unsafe fn answer_probe(bytes: *const u8, len: usize, a: &Answer) {
    if ANSWER_PROBES.fetch_add(1, Ordering::SeqCst) >= 32 {
        return;
    }
    // Guest→host frames are `01 00 <op:u16> …`; read the opcode if present.
    let op = if !bytes.is_null() && len >= 4 {
        u16::from_le_bytes([*bytes.add(2), *bytes.add(3)])
    } else {
        0
    };
    if let Ok(home) = std::env::var("HOME") {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(format!("{home}/Documents/moth-answer.txt"))
        {
            let _ = writeln!(
                f,
                "answer op={op:#06x} inlen={len} flag={:#x} len={} ptr={:p}",
                a.flag, a.len, a.ptr
            );
        }
    }
}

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
    let text_len = text_vmsize(base).ok_or("no __TEXT in PhoenixFatClient")?;
    let text = core::slice::from_raw_parts(base as *const u8, text_len);

    let pat =
        moth_sigscan::Pattern::parse(moth_locate::BOX_SIG).map_err(|_| "bad box signature")?;
    let m = match pat.find_all(text).as_slice() {
        [one] => *one,
        [] => return Err("bridge box signature not found"),
        _ => return Err("bridge box signature not unique"),
    };

    // On the mapped image the adrp PC is base-relative, so passing the runtime
    // PC yields the mapped vtable address directly (adrp is PC-relative; the
    // image base is page-aligned).
    let host_at = m + moth_locate::HOST_ADRP_AT;
    let guest_at = m + moth_locate::GUEST_ADRP_AT;
    let host_vtable = moth_locate::decode_adrp_add(text, host_at, (base + host_at) as u64)
        .ok_or("host vtable adrp/add")? as usize;
    let guest_vtable = moth_locate::decode_adrp_add(text, guest_at, (base + guest_at) as u64)
        .ok_or("guest vtable adrp/add")? as usize;

    // Bounds-check before any dereference: a wrong decode must never fault the
    // host process. The vtables live in a mapped data segment within the image.
    let img_end = base + image_vmsize(base).unwrap_or(text_len);
    if guest_vtable < base
        || guest_vtable + 0x18 > img_end
        || host_vtable < base
        || host_vtable + 0x18 > img_end
    {
        return Err("decoded vtable address out of image bounds");
    }

    // Light shape check (Rust vtable size/align sentinels) before swapping.
    if *((guest_vtable + 0x08) as *const u64) != 0x18
        || *((guest_vtable + 0x10) as *const u64) != 0x08
    {
        return Err("guest vtable shape check failed");
    }

    Ok(Slots {
        dispatch_slot: (guest_vtable + moth_locate::DISPATCH_OFF) as *mut usize,
        call_slot: (host_vtable + moth_locate::CALL_OFF) as *mut usize,
    })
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
    let Some(text_len) = text_vmsize(base) else {
        out.push_str("locate: no __TEXT segment");
        return out;
    };
    let img_end = base + image_vmsize(base).unwrap_or(text_len);
    let text = core::slice::from_raw_parts(base as *const u8, text_len);
    let pat = match moth_sigscan::Pattern::parse(moth_locate::BOX_SIG) {
        Ok(p) => p,
        Err(_) => {
            out.push_str("locate: bad box signature");
            return out;
        }
    };
    let hits = pat.find_all(text);
    let _ = writeln!(out, "locate: box-sig hits={}", hits.len());
    if hits.len() != 1 {
        out.push_str("locate: need exactly one hit — aborting (no decode)");
        return out;
    }
    let m = hits[0];
    let host_at = m + moth_locate::HOST_ADRP_AT;
    let guest_at = m + moth_locate::GUEST_ADRP_AT;
    let _ = writeln!(out, "locate: match @ __TEXT+{m:#x}");
    let host_vt = moth_locate::decode_adrp_add(text, host_at, (base + host_at) as u64);
    let guest_vt = moth_locate::decode_adrp_add(text, guest_at, (base + guest_at) as u64);
    let (Some(host_vt), Some(guest_vt)) = (host_vt, guest_vt) else {
        out.push_str("locate: adrp/add decode failed");
        return out;
    };
    let (host_vt, guest_vt) = (host_vt as usize, guest_vt as usize);
    let dispatch = guest_vt + moth_locate::DISPATCH_OFF;
    let call = host_vt + moth_locate::CALL_OFF;
    let _ = writeln!(
        out,
        "locate: host_vtable={host_vt:#x} guest_vtable={guest_vt:#x}"
    );
    let _ = writeln!(
        out,
        "locate: dispatch_slot={dispatch:#x} call_slot={call:#x} delta={:#x} (want 0x2860)",
        dispatch.wrapping_sub(call)
    );
    let in_img = |a: usize| a >= base && a + 0x18 <= img_end;
    if !in_img(guest_vt) || !in_img(host_vt) {
        let _ = writeln!(
            out,
            "locate: vtable out of image bounds [{base:#x},{img_end:#x}) — not dereferencing"
        );
        return out;
    }
    let size = *((guest_vt + 0x08) as *const u64);
    let align = *((guest_vt + 0x10) as *const u64);
    let _ = write!(
        out,
        "locate: guest shape size={size:#x} align={align:#x} -> {}",
        if size == 0x18 && align == 0x08 {
            "OK, slots look valid"
        } else {
            "SHAPE MISMATCH"
        }
    );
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
            let a = orig(data, p, l);
            answer_probe(bytes, len, &a);
            a
        }
        // Dropping a guest→host call needs a synthesised answer the host
        // tolerates, which is unverified; no drop-sinks run yet, so this path is
        // inert. Revisit before shipping a sink that drops on this direction.
        None => Answer {
            flag: usize::MAX,
            len: 0,
            ptr: core::ptr::null_mut(),
        },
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
