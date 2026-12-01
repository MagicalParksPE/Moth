//! `moth-loader` — builds as `libmoth.dylib`, weak-linked into Discord by
//! `moth-patcher`. Its constructor runs at launch and boots the Moth runtime.
//!
//! The constructor is iOS-only; on other targets this crate builds as an empty
//! library so the workspace stays green on the host (for CI, unit tests and the
//! patcher).

/// Entry point for the runtime boot sequence. Kept platform-independent and
/// testable; the iOS constructor just calls it.
pub fn boot() {
    log::info!("moth-loader: boot (M1 skeleton)");
    // Placeholder wiring to show the boot sequence's shape. Filled in at M1/M2:
    //   - install the bridge sink chain (moth-bridge)
    //   - discover host numbers (moth-host) once the guest side is up
    //   - start the plugin runtime (moth-runtime) and load the manifest
    let _chain = moth_bridge::SinkChain::new();
    let _host = moth_host::HostTable::new();
}

/// iOS launch hook. A `ctor`-style constructor calls `boot()` as early as
/// possible — before the Phoenix guest initialises — so the bridge swap sees
/// the first frame. Wired up at M1 bring-up.
#[cfg(target_os = "ios")]
#[no_mangle]
pub extern "C" fn moth_loader_main() {
    boot();
}

#[cfg(test)]
mod tests {
    #[test]
    fn boot_is_callable() {
        super::boot();
    }
}
