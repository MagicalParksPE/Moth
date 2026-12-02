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

/// iOS launch hook (manual symbol). Prefer the auto-run [`moth_ctor`] below;
/// this stays for anything that wants to trigger `boot()` explicitly.
#[cfg(target_os = "ios")]
#[no_mangle]
pub extern "C" fn moth_loader_main() {
    boot();
}

/// Auto-run constructor. dyld runs this the moment Discord loads the injected
/// dylib — this is what actually starts Moth. The real work runs on a spawned
/// thread after a short delay: calling dyld image APIs or binding a socket from
/// *inside* a dyld initializer can deadlock on dyld's own lock, and the delay
/// lets app startup settle and `PhoenixFatClient` finish loading. (A `bridge`
/// build's vtable swap therefore lands shortly after launch, not at t=0.)
#[cfg(target_os = "ios")]
#[ctor::ctor]
fn moth_ctor() {
    // Breadcrumb, written synchronously before anything else (plain file I/O —
    // no dyld calls, no socket, safe in an initializer). It proves the dylib
    // loaded and the ctor ran, independent of the viewer and the full boot path:
    // if Documents/moth-ctor.txt appears but moth.log doesn't, the problem is
    // downstream; if neither appears, injection isn't loading us at all.
    if let Ok(home) = std::env::var("HOME") {
        let _ = std::fs::write(
            format!("{home}/Documents/moth-ctor.txt"),
            b"moth ctor ran\n",
        );
    }
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(500));
        boot();
    });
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
        // PhoenixFatClient isn't a direct load of the main binary — it's pulled
        // in indirectly and may appear a little after launch. Poll for it (~5s)
        // rather than checking once; only NotLoaded is retried.
        let mut outcome = Err(ReconErr::NotLoaded);
        for _ in 0..20 {
            outcome = unsafe { phoenix_text_slice() };
            if !matches!(outcome, Err(ReconErr::NotLoaded)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        match outcome {
            Ok(slice) => {
                let report = moth_recon::analyze(slice);
                for line in report.render() {
                    log.push(line);
                }
            }
            Err(e) => {
                log.push(format!("recon: {e}"));
                unsafe { dump_images(&log) };
            }
        }

        // Bridge bring-up, staged (see docs/m2-ondevice-runbook.md). Done before
        // the viewer starts so a swap is installed as early as possible.
        bringup_bridge(&log);

        match moth_logview::serve(log.clone(), "127.0.0.1:8787") {
            Ok(v) => log.push(format!("viewer: open http://{} in Safari", v.addr)),
            Err(e) => log.push(format!("viewer: failed to start: {e}")),
        }

        // Second output channel: mirror the log to the app's Documents folder so
        // it's readable in the Files app even if the localhost viewer can't be
        // reached (needs Feather's "Files app support"). Refreshes ~1 Hz.
        if let Ok(home) = std::env::var("HOME") {
            let path = format!("{home}/Documents/moth.log");
            let log2 = log.clone();
            std::thread::spawn(move || loop {
                let _ = std::fs::write(&path, log2.snapshot().join("\n"));
                std::thread::sleep(std::time::Duration::from_millis(1000));
            });
            log.push("files: mirroring log to Documents/moth.log".to_string());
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
    enum ReconErr {
        NotLoaded,
        Parse,
        NoText,
    }

    impl core::fmt::Display for ReconErr {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match self {
                ReconErr::NotLoaded => write!(f, "PhoenixFatClient not loaded (after ~5s)"),
                ReconErr::Parse => write!(f, "PhoenixFatClient header parse failed"),
                ReconErr::NoText => write!(f, "PhoenixFatClient has no __TEXT segment"),
            }
        }
    }

    unsafe fn phoenix_text_slice() -> Result<&'static [u8], ReconErr> {
        let hdr = find_image("PhoenixFatClient").ok_or(ReconErr::NotLoaded)?;
        // sizeofcmds lives at offset 20 of mach_header_64.
        let sizeofcmds = core::ptr::read_unaligned(hdr.add(20).cast::<u32>()) as usize;
        let header_region = core::slice::from_raw_parts(hdr, 32 + sizeofcmds);
        let macho = moth_macho::parse(header_region).map_err(|_| ReconErr::Parse)?;
        let text = macho
            .segments
            .iter()
            .find(|s| s.name == "__TEXT")
            .ok_or(ReconErr::NoText)?;
        Ok(core::slice::from_raw_parts(hdr, text.vmsize as usize))
    }

    /// Diagnostic: list the loaded images whose path hints at Discord/Phoenix, so
    /// a failed lookup shows what's actually mapped (and under what name).
    unsafe fn dump_images(log: &RingLog) {
        let count = _dyld_image_count();
        log.push(format!("recon: {count} images loaded; framework matches:"));
        let mut shown = 0;
        for i in 0..count {
            let name_ptr = _dyld_get_image_name(i);
            if name_ptr.is_null() {
                continue;
            }
            let name = CStr::from_ptr(name_ptr).to_string_lossy();
            if name.contains("Phoenix")
                || name.contains("FatClient")
                || name.contains("Discord.app/Frameworks")
            {
                log.push(format!("  [{i}] {name}"));
                shown += 1;
                if shown >= 30 {
                    break;
                }
            }
        }
        if shown == 0 {
            log.push("  (nothing matched Phoenix/FatClient/Frameworks)".to_string());
        }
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
