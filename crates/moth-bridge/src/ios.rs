//! iOS vtable-swap glue — WIP, device-only (`--features ios-bridge` on macOS).
//!
//! This is the thin, `unsafe` marshalling layer. All decisions happen in
//! [`super::process`]; the trampolines here only convert raw C pointers to/from
//! byte slices and forward to the saved originals. The two hard parts are
//! intentionally left for on-device bring-up because they cannot be guessed
//! safely: (1) the exact slot ABIs, and (2) locating the two slots. Follow
//! `docs/m2-bridge-bringup.md` to confirm both with lldb/Frida, then fill
//! [`locate_slots`] and double-check the signatures below.

use core::ffi::c_void;
use core::sync::atomic::{AtomicUsize, Ordering};

use moth_wire::Direction;

/// Host → guest delivery. **Confirm this ABI on-device before trusting it.**
type DispatchFn =
    unsafe extern "C" fn(data: *mut c_void, bytes: *const u8, len: usize, out: *mut c_void);

/// Guest → host call. Returns the host's answer buffer. **Confirm ABI + the
/// `Answer` layout (arm64 returns this struct via x8) on-device.** The live
/// trampoline currently probes the return via a wider landing buffer (see
/// [`moth_call`]); this alias documents the intended final shape.
#[allow(dead_code)]
type CallFn = unsafe extern "C" fn(data: *mut c_void, bytes: *const u8, len: usize) -> Answer;

/// Host-call answer. Field layout is a best guess from the reference mods;
/// verify against the running binary.
#[repr(C)]
pub struct Answer {
    pub cap: usize,
    pub ptr: *mut u8,
    pub len: usize,
}

static ORIG_DISPATCH: AtomicUsize = AtomicUsize::new(0);
static ORIG_CALL: AtomicUsize = AtomicUsize::new(0);

// First few calls through each trampoline leave a disk breadcrumb so a
// first-frame ABI fault is pinpointed; steady-state frames are not traced.
static DISPATCH_HITS: AtomicUsize = AtomicUsize::new(0);
static CALL_HITS: AtomicUsize = AtomicUsize::new(0);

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

/// Append one crash-resilient breadcrumb to `Documents/moth-bridge.txt`. Each
/// call opens, writes and closes the file, so the line is on disk before the
/// next statement runs — unlike the 1 Hz viewer mirror, this survives a fault
/// on the very next instruction. Used to pinpoint exactly where the swap dies.
pub(crate) fn trace(step: &str) {
    if let Ok(home) = std::env::var("HOME") {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(format!("{home}/Documents/moth-bridge.txt"))
        {
            let _ = writeln!(f, "{step}");
        }
    }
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

/// Trampoline installed in the guest's `dispatch` slot (host → guest).
unsafe extern "C" fn moth_dispatch(
    data: *mut c_void,
    bytes: *const u8,
    len: usize,
    out: *mut c_void,
) {
    let n = DISPATCH_HITS.fetch_add(1, Ordering::SeqCst);
    if n < 3 {
        trace(&format!(
            "moth_dispatch#{n} enter data={data:p} bytes={bytes:p} len={len} out={out:p}"
        ));
    }
    let input = if bytes.is_null() || len == 0 {
        Vec::new()
    } else {
        core::slice::from_raw_parts(bytes, len).to_vec()
    };
    let orig: DispatchFn = core::mem::transmute(ORIG_DISPATCH.load(Ordering::SeqCst));
    match super::process(Direction::HostToGuest, input) {
        // Forward (possibly rewritten) bytes to the real guest dispatch.
        Some(outb) => {
            if n < 3 {
                trace(&format!(
                    "moth_dispatch#{n} calling orig len={}",
                    outb.len()
                ));
            }
            orig(data, outb.as_ptr(), outb.len(), out);
            if n < 3 {
                trace(&format!("moth_dispatch#{n} orig returned"));
            }
        }
        // Dropped: do not deliver the frame to the guest.
        None => {}
    }
}

/// Trampoline installed in the host-callbacks `call` slot (guest → host).
unsafe extern "C" fn moth_call(data: *mut c_void, bytes: *const u8, len: usize) -> Answer {
    let n = CALL_HITS.fetch_add(1, Ordering::SeqCst);
    if n < 3 {
        trace(&format!(
            "moth_call#{n} enter data={data:p} bytes={bytes:p} len={len}"
        ));
    }
    let input = if bytes.is_null() || len == 0 {
        Vec::new()
    } else {
        core::slice::from_raw_parts(bytes, len).to_vec()
    };
    // Probe landing: give `orig` a 64-byte sret buffer so that if the real
    // answer struct is wider than our 24-byte `Answer` guess, it cannot smash
    // our stack. We dump the raw words to learn the true field layout, then
    // return the first 24 bytes outward (same width the caller set up for us).
    #[repr(C)]
    struct Land([u64; 8]);
    type CallProbe = unsafe extern "C" fn(*mut c_void, *const u8, usize) -> Land;

    let orig: CallProbe = core::mem::transmute(ORIG_CALL.load(Ordering::SeqCst));
    match super::process(Direction::GuestToHost, input) {
        Some(outb) => {
            if n < 3 {
                trace(&format!("moth_call#{n} calling orig len={}", outb.len()));
            }
            let land = orig(data, outb.as_ptr(), outb.len());
            if n < 3 {
                let w = &land.0;
                trace(&format!(
                    "moth_call#{n} orig returned words=[{:#x} {:#x} {:#x} {:#x} {:#x} {:#x}]",
                    w[0], w[1], w[2], w[3], w[4], w[5]
                ));
            }
            Answer {
                cap: land.0[0] as usize,
                ptr: land.0[1] as *mut u8,
                len: land.0[2] as usize,
            }
        }
        // Dropped: return an empty answer. TODO(M2): confirm the host tolerates
        // a zero answer here, or synthesise a valid empty response.
        None => Answer {
            cap: 0,
            ptr: core::ptr::null_mut(),
            len: 0,
        },
    }
}

/// Swap both slots and install the default frame logger. Call once, as early as
/// possible (before the guest initialises), from the loader's constructor.
///
/// # Safety
/// Writes raw function pointers into live vtable slots; the slot addresses and
/// ABIs must be correct for the running build (see [`locate_slots`]).
pub unsafe fn install() -> Result<(), &'static str> {
    trace("install: begin");
    let slots = locate_slots()?;
    trace(&format!(
        "install: slots dispatch={:p} call={:p}",
        slots.dispatch_slot, slots.call_slot
    ));

    // Dispatch slot: make the __DATA_CONST page writable, then swap.
    let kr = unprotect(slots.dispatch_slot as usize, 8);
    trace(&format!("install: unprotect dispatch kr={kr}"));
    if kr != 0 {
        return Err("vm_protect failed on dispatch slot (__DATA_CONST)");
    }
    ORIG_DISPATCH.store(*slots.dispatch_slot, Ordering::SeqCst);
    trace("install: saved orig dispatch");
    *slots.dispatch_slot = moth_dispatch as *const () as usize;
    trace("install: wrote dispatch slot");

    // Call slot: same dance.
    let kr = unprotect(slots.call_slot as usize, 8);
    trace(&format!("install: unprotect call kr={kr}"));
    if kr != 0 {
        // Roll the dispatch swap back so the guest is left untouched.
        *slots.dispatch_slot = ORIG_DISPATCH.load(Ordering::SeqCst);
        return Err("vm_protect failed on call slot (__DATA_CONST)");
    }
    ORIG_CALL.store(*slots.call_slot, Ordering::SeqCst);
    trace("install: saved orig call");
    *slots.call_slot = moth_call as *const () as usize;
    trace("install: wrote call slot — swap complete");

    super::install_sink(Box::new(super::FrameLogger::default()));
    log::info!("moth-bridge: slots swapped, frame logger installed");

    // Liveness heartbeat: synchronous breadcrumbs independent of the 250 ms
    // viewer mirror, so moth-bridge.txt alone shows whether the process keeps
    // running past the first frames (if it dies mid-frame, heartbeats stop).
    std::thread::spawn(|| {
        for t in 1..=20 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            trace(&format!("alive t={t}s"));
        }
    });
    Ok(())
}
