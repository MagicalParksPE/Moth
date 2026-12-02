//! `moth-loader` — builds as `libmoth.dylib`, weak-linked into Discord by
//! `moth-patcher`. Its constructor runs at launch and boots the Moth runtime.
//!
//! The constructor is iOS-only; on other targets this crate builds as a plain
//! library so the workspace stays green on the host (for CI, unit tests and the
//! patcher).

use moth_bridge::{BufferSink, FrameLogger, RingLog};

/// Boot sequence. Installs the bridge sinks (a shared capture buffer + the
/// frame logger). In a `recon` build on iOS it then scans the Phoenix image and
/// starts the localhost log viewer. Platform-independent and test-callable.
pub fn boot() {
    let log = RingLog::new(4000);
    moth_bridge::install_sink(Box::new(BufferSink::new(log.clone())));
    moth_bridge::install_sink(Box::new(FrameLogger::default()));
    log.push("moth-loader: boot");
    log::info!(
        "moth-loader: boot ({} sink(s))",
        moth_bridge::installed_sinks()
    );

    // In a `recon` build this scans the image and starts the viewer; a `locate`
    // build also logs the resolved bridge slots, and a `bridge` build performs
    // the vtable swap (moth_bridge::ios::install). See docs/m2-ondevice-runbook.md.
    #[cfg(all(target_os = "ios", feature = "recon"))]
    recon::start(log);
    #[cfg(not(all(target_os = "ios", feature = "recon")))]
    let _ = log; // viewer + image recon only run in an iOS `recon` build
}

/// iOS launch hook. A `ctor`-style constructor calls `boot()` as early as
/// possible — before the Phoenix guest initialises — so the bridge swap sees
/// the first frame. Wired up at M1 bring-up.
#[cfg(target_os = "ios")]
#[no_mangle]
pub extern "C" fn moth_loader_main() {
    boot();
}

/// Read-only reconnaissance + localhost viewer, wired at launch (iOS `recon`
/// build only). Reads the mapped `PhoenixFatClient __TEXT` and hands it to the
/// portable `moth_recon::analyze`; serves the capture buffer over localhost.
///
/// WIP, device-only, compiled by the macOS CI `recon` build but validated
/// on-device. See docs/m2-bringup-iphone.md.
#[cfg(all(target_os = "ios", feature = "recon"))]
mod recon {
    use core::ffi::{c_char, c_void, CStr};

    use moth_bridge::RingLog;

    extern "C" {
        fn _dyld_image_count() -> u32;
        fn _dyld_get_image_name(index: u32) -> *const c_char;
        fn _dyld_get_image_header(index: u32) -> *const c_void;
    }

    pub fn start(log: RingLog) {
        log.push("recon: scanning PhoenixFatClient __TEXT…");
        match unsafe { phoenix_text_slice() } {
            Some(slice) => {
                let report = moth_recon::analyze(slice);
                for line in report.render() {
                    log.push(line);
                }
            }
            None => log.push("recon: PhoenixFatClient not found / unparseable"),
        }

        // Bridge bring-up, staged (see docs/m2-ondevice-runbook.md). Done before
        // the viewer starts so a swap is installed as early as possible.
        bringup_bridge(&log);

        match moth_logview::serve(log.clone(), "127.0.0.1:8787") {
            Ok(v) => log.push(format!("viewer: open http://{} in Safari", v.addr)),
            Err(e) => log.push(format!("viewer: failed to start: {e}")),
        }
    }

    /// Resolve the bridge slots (and, in a `bridge` build, swap them). Read-only
    /// in a `locate` build; a no-op in a plain `recon` build. Every outcome is
    /// pushed to the viewer log, including the error path (originals untouched).
    #[allow(unused_variables)]
    fn bringup_bridge(log: &RingLog) {
        #[cfg(feature = "locate")]
        match unsafe { moth_bridge::ios::locate_slots() } {
            Ok(slots) => log.push(format!(
                "locate: dispatch_slot={:p} call_slot={:p} (compare to static analysis)",
                slots.dispatch_slot, slots.call_slot
            )),
            Err(e) => log.push(format!("locate: failed: {e} (no swap attempted)")),
        }

        #[cfg(feature = "bridge")]
        {
            log.push("bridge: installing vtable swap (install)…");
            match unsafe { moth_bridge::ios::install() } {
                Ok(()) => log.push("bridge: slots swapped — frames below are live"),
                Err(e) => log.push(format!("bridge: install failed, originals intact: {e}")),
            }
        }
    }

    /// Locate the loaded `PhoenixFatClient` and return a slice over its mapped
    /// `__TEXT` (contiguous; the gate code and load commands live here).
    ///
    /// # Safety
    /// Reads dyld image tables and forms a slice over mapped memory; valid only
    /// while the image stays loaded (it does, for the process lifetime).
    unsafe fn phoenix_text_slice() -> Option<&'static [u8]> {
        let hdr = find_image("PhoenixFatClient")?;
        // sizeofcmds lives at offset 20 of mach_header_64.
        let sizeofcmds = core::ptr::read_unaligned(hdr.add(20).cast::<u32>()) as usize;
        let header_region = core::slice::from_raw_parts(hdr, 32 + sizeofcmds);
        let macho = moth_macho::parse(header_region).ok()?;
        let text = macho.segments.iter().find(|s| s.name == "__TEXT")?;
        Some(core::slice::from_raw_parts(hdr, text.vmsize as usize))
    }

    unsafe fn find_image(needle: &str) -> Option<*const u8> {
        let count = _dyld_image_count();
        for i in 0..count {
            let name_ptr = _dyld_get_image_name(i);
            if name_ptr.is_null() {
                continue;
            }
            let name = CStr::from_ptr(name_ptr).to_string_lossy();
            if name.contains(needle) {
                return Some(_dyld_get_image_header(i).cast::<u8>());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn boot_is_callable() {
        super::boot();
    }
}
