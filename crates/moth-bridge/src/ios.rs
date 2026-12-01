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
/// `Answer` layout (arm64 returns this struct via x8) on-device.**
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

/// Addresses of the two writable vtable slots to swap.
pub struct Slots {
    pub dispatch_slot: *mut usize,
    pub call_slot: *mut usize,
}

/// TODO(M2, on-device): locate the guest `dispatch` slot and the host `call`
/// slot. Derive a `moth_sigscan::Pattern` for each over the loaded
/// `PhoenixFatClient` image (not a fixed offset), or read them from a known
/// struct. Returns the two writable slot addresses. See the bring-up guide.
pub fn locate_slots() -> Result<Slots, &'static str> {
    Err("bridge slots not yet located on-device; see docs/m2-bridge-bringup.md")
}

/// Trampoline installed in the guest's `dispatch` slot (host → guest).
unsafe extern "C" fn moth_dispatch(
    data: *mut c_void,
    bytes: *const u8,
    len: usize,
    out: *mut c_void,
) {
    let input = if bytes.is_null() || len == 0 {
        Vec::new()
    } else {
        core::slice::from_raw_parts(bytes, len).to_vec()
    };
    let orig: DispatchFn = core::mem::transmute(ORIG_DISPATCH.load(Ordering::SeqCst));
    match super::process(Direction::HostToGuest, input) {
        // Forward (possibly rewritten) bytes to the real guest dispatch.
        Some(outb) => orig(data, outb.as_ptr(), outb.len(), out),
        // Dropped: do not deliver the frame to the guest.
        None => {}
    }
}

/// Trampoline installed in the host-callbacks `call` slot (guest → host).
unsafe extern "C" fn moth_call(data: *mut c_void, bytes: *const u8, len: usize) -> Answer {
    let input = if bytes.is_null() || len == 0 {
        Vec::new()
    } else {
        core::slice::from_raw_parts(bytes, len).to_vec()
    };
    let orig: CallFn = core::mem::transmute(ORIG_CALL.load(Ordering::SeqCst));
    match super::process(Direction::GuestToHost, input) {
        Some(outb) => orig(data, outb.as_ptr(), outb.len()),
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
    let slots = locate_slots()?;
    ORIG_DISPATCH.store(*slots.dispatch_slot, Ordering::SeqCst);
    *slots.dispatch_slot = moth_dispatch as usize;
    ORIG_CALL.store(*slots.call_slot, Ordering::SeqCst);
    *slots.call_slot = moth_call as usize;

    super::install_sink(Box::new(super::FrameLogger::default()));
    log::info!("moth-bridge: slots swapped, frame logger installed");
    Ok(())
}
