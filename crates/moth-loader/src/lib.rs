//! `moth-loader` — builds as `libmoth.dylib`, weak-linked into Discord by
//! `moth-patcher`. Its constructor runs at launch and boots the Moth runtime.
//!
//! The constructor is iOS-only; on other targets this crate builds as a plain
//! library so the workspace stays green on the host (for CI, unit tests and the
//! patcher).

use moth_bridge::{BufferSink, FrameLogger, RingLog};

#[cfg(feature = "plugins")]
mod plugins;
#[cfg(feature = "bridge")]
mod themes;

/// Boot sequence. Installs the bridge sinks (a shared capture buffer + the
/// frame logger). In a `recon` build on iOS it then scans the Phoenix image and
/// starts the localhost log viewer. Platform-independent and test-callable.
/// Visible settings-row value Moth relabels to show its status (read-only M5
/// surface). Pinned from an on-device UI probe (the Account Standing row's
/// value); retune from the probe's `ui: set … 499=…` lines if it drifts.
#[cfg(feature = "bridge")]
const SETTINGS_ANCHOR: &str = "All good";

/// The identifier Moth stamps (key 9 = `accessibilityId`) onto the anchor row,
/// and registers an action for, so a tap on the relabelled "Moth" row routes to
/// that action.
#[cfg(feature = "bridge")]
const MOTH_OPEN_ID: &str = "moth.open";

/// Substring of the anchor row's `accessibilityLabel` (key 11) used to find the
/// tappable row to tag. The Account Standing row's label is "Account Standing,
/// All good"; matching the title part is robust to the value suffix.
#[cfg(feature = "bridge")]
const SETTINGS_ANCHOR_LABEL: &str = "Account Standing";

/// Build identity, stamped at compile time by build.rs (git short SHA, or
/// "unknown"). Logged at launch so a captured log reveals exactly which dylib
/// is running — the definitive check that an on-device build matches the repo.
const MOTH_BUILD: &str = env!("MOTH_BUILD");

pub fn boot() {
    let log = RingLog::new(4000);
    log.push(format!("moth: build {MOTH_BUILD}"));
    moth_bridge::install_sink(Box::new(BufferSink::new(log.clone())));
    moth_bridge::install_sink(Box::new(FrameLogger::default()));
    // First matching sink (M3): tap the store/settings channel (opcode 0x34)
    // so its calls are logged by method token. Only a `bridge` build swaps the
    // slots and sees frames, so the taps are inert elsewhere.
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::MethodTap::new(log.clone(), 0x34)));
    // Gap-finder: capture the full hex of any host-call payload that only
    // decodes partially, so the next unproven TLV tag surfaces on any channel.
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::RawTap::truncated_only(
        log.clone(),
        512,
    )));
    // First action sink (M4, step 1): round-trip the heartbeat channel (0x39)
    // through decode→encode→Replace. Byte-exact, so behaviour is unchanged; it
    // proves the rewrite path is live before any real edit/drop ships.
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::RoundtripRewrite::new(
        log.clone(),
        0x39,
    )));
    // First behaviour-changing sink (M4, step 2): drop the /science analytics
    // POST on the REST channel (0x2b). Fire-and-forget telemetry, so the empty
    // synthesised answer is low-risk; tightly scoped by the URL needle.
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::DropMatch::new(
        log.clone(),
        0x2b,
        "v9/science",
        "analytics",
    )));
    // M5 capture: full hex of the first UI-op batches, to extend the view-op
    // vocabulary decoded in moth-ui.
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::BatchTap::new(log.clone(), 256, 80)));
    // M5 UI recon: decode the guest→host view tree and log node kinds, visible
    // text, and child lists — so the settings page's mount container and a safe
    // text-node template can be read from an on-device capture (open Settings).
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::UiProbe::new(log.clone(), 600)));
    // Native-settings recon (step 1): taps and other view events arrive
    // host→guest with no opcode — a direction no other sink watches. Log small
    // inbound frames (not bulk gateway data) as hex + ASCII + candidate node
    // ids, so we can learn whether a tap names the node that was hit. If it
    // does, an injected Moth row can be recognised by its id and acted on with
    // no JS handler. (Tap a few known Settings rows to capture the shape.)
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::ViewEventProbe::new(
        log.clone(),
        40,
        160,
        96,
    )));
    // M5 proof: round-trip UI-op batches through decode→encode→Replace. Byte-
    // exact, so the UI is unchanged; confirms the batch encoder is faithful on
    // live view traffic before Moth emits its own UI.
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::BatchRoundtrip::new(log.clone())));
    // M5 toggle recon: a toggle tap persists via a REST PATCH to
    // /users/@me/settings-proto/<n> (op 0x2b) with a tiny proto-delta body. Log
    // that body so the field a native toggle flips can be pinned from an
    // on-device capture (toggle one switch off->on->off in Settings).
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::SettingsPatchProbe::new(
        log.clone(),
        64,
    )));
    // M5 native toggle: a relabeled Settings toggle drives the plugin
    // kill-switch. When its settings-proto PATCH body matches TOGGLE_ON/OFF_SIG
    // (pinned from a SettingsPatchProbe capture), flip the switch by
    // creating/removing moth-plugins-off.txt. Inert until the signatures are
    // pinned, so it never acts on a guessed or unrelated setting.
    #[cfg(feature = "bridge")]
    moth_bridge::install_sink(Box::new(moth_bridge::PluginToggleSink::new(
        log.clone(),
        TOGGLE_ON_SIG.to_vec(),
        TOGGLE_OFF_SIG.to_vec(),
        Box::new(set_plugins_enabled),
    )));
    // M7 themes: apply colour remaps from any theme on disk
    // (Documents/moth/themes/<id>/colors). If a theme is present it supersedes
    // the M5 demo tint; otherwise the tint runs as the first-Moth-change proof.
    #[cfg(feature = "bridge")]
    {
        let themed = themes::load_themes_from(&themes_dir());
        for note in &themed.notes {
            log.push(format!("themes: {note}"));
        }
        if themed.remaps.is_empty() {
            log.push("themes: none on disk — using the demo tint");
            moth_bridge::install_sink(Box::new(moth_bridge::TintSink::new(log.clone())));
        } else {
            log.push(format!("themes: {} remap(s) active", themed.remaps.len()));
            moth_bridge::install_sink(Box::new(moth_bridge::ThemeSink::new(
                log.clone(),
                &themed.remaps,
            )));
        }
    }
    // M5 settings page (read-only first): relabel one existing settings row to a
    // live Moth status line, reusing the same node-modify path as the tint. The
    // anchor is a visible row value pinned from an on-device UI probe; retune it
    // from the probe's `ui: set … 499=…` lines if the row moves. No taps yet.
    #[cfg(feature = "bridge")]
    {
        // Tag the anchor *row* (matched by its accessibilityLabel) with key 9 =
        // accessibilityId so the UIKit observer recognises a tap on it. The row
        // carries the label; its inner value node carries the visible text the
        // relabel below rewrites.
        moth_bridge::install_sink(Box::new(moth_bridge::IdentifierStamp::new(
            log.clone(),
            SETTINGS_ANCHOR_LABEL.to_owned(),
            MOTH_OPEN_ID.to_owned(),
        )));
        #[cfg(feature = "plugins")]
        let state = if plugins_enabled() { "on" } else { "off" };
        #[cfg(not(feature = "plugins"))]
        let state = "on";
        moth_bridge::install_sink(Box::new(moth_bridge::SettingsLabelSink::new(
            log.clone(),
            SETTINGS_ANCHOR.to_owned(),
            format!("{SETTINGS_ANCHOR} · Moth: plugins {state}"),
        )));
    }
    // M6/M7: run plugins against live traffic, if enabled. Plugins are loaded
    // from disk (Documents/moth/plugins/<id>/) so they can be added without a
    // rebuild; if none are present, the built-in sample runs as a default. The
    // whole set is gated by `moth-plugins-off.txt` (the user's manual switch
    // until the settings toggle lands). Each plugin runs on its own QuickJS
    // thread.
    #[cfg(feature = "plugins")]
    if plugins_enabled() {
        let report = plugins::load_plugins_from(&plugins_dir());
        for note in &report.errors {
            log.push(format!("plugins: {note}"));
        }
        let to_run = if report.loaded.is_empty() {
            log.push("plugins: none on disk — running the built-in sample");
            vec![sample_plugin()]
        } else {
            log.push(format!("plugins: loaded {} from disk", report.loaded.len()));
            report.loaded
        };
        for p in to_run {
            log.push(format!("plugins: starting {} ({})", p.id, p.version));
            moth_bridge::install_sink(Box::new(moth_bridge::PluginSink::new(log.clone(), p)));
        }
        // Report what the catalog offers vs. what's installed (the native
        // settings UI will drive install from here; this is read-only).
        let catalog = moth_catalog::list(&catalog_dir(), &plugins_dir());
        if catalog.is_empty() {
            log.push("catalog: none (Documents/moth/catalog/ empty)");
        } else {
            for e in &catalog {
                log.push(format!(
                    "catalog: {} v{} [{}] grants={} — {}",
                    e.id,
                    e.version,
                    if e.installed {
                        "installed"
                    } else {
                        "available"
                    },
                    e.grants.join("+"),
                    e.name
                ));
            }
        }
    } else {
        log.push("plugins: disabled (moth-plugins-off.txt present)");
    }
    // Authoritative end-of-boot banner in the captured log: if this line is
    // absent, boot didn't finish; if the sink count or build is wrong, the
    // running dylib isn't the one just built.
    let banner = format!(
        "moth-loader: boot complete — build {MOTH_BUILD}, {} sink(s)",
        moth_bridge::installed_sinks()
    );
    log.push(banner.clone());
    log::info!("{banner}");

    // Native-settings interactivity (device-only): install the UIKit tap
    // observer. It reads a tapped view's accessibilityIdentifier and, once rows
    // are tagged, routes a `moth.*` id to a Moth action; this step logs the
    // identifier chain to reveal Discord's settings-row scheme.
    #[cfg(all(target_os = "ios", feature = "uikit"))]
    {
        let mut registry = moth_tap::Registry::new();
        let action_log = log.clone();
        registry.register(MOTH_OPEN_ID, move || {
            action_log.push("moth action: open settings — tap routed end-to-end".to_owned());
            // Provisional proof: flip the master plugin switch so the routed
            // tap has a visible effect. The dedicated Moth sheet is step 3.
            #[cfg(feature = "plugins")]
            set_plugins_enabled(!plugins_enabled());
        });
        moth_bridge::uikit::install_tap_recon(log.clone(), registry);
    }

    // In a `recon` build this scans the image and starts the viewer; a `locate`
    // build also logs the resolved bridge slots, and a `bridge` build performs
    // the vtable swap (moth_bridge::ios::install). See docs/m2-ondevice-runbook.md.
    #[cfg(all(target_os = "ios", feature = "recon"))]
    recon::start(log);
    #[cfg(not(all(target_os = "ios", feature = "recon")))]
    let _ = log; // viewer + image recon only run in an iOS `recon` build
}

/// The bundled sample plugin (text-replace), granted `messages` so its `onSend`
/// runs. The bundle is produced by `sdk/build.mjs` (esbuild IIFE).
#[cfg(feature = "plugins")]
fn sample_plugin() -> moth_runtime::Plugin {
    moth_runtime::Plugin {
        id: "text-replace".into(),
        name: "Text Replace".into(),
        version: "0.1.0".into(),
        author: "moth".into(),
        grants: moth_api::Grants::from_iter([moth_api::Capability::Messages]),
        source: include_str!("plugins/text-replace.js").into(),
        enabled: true,
    }
}

/// Plugins are enabled unless the user has placed `moth-plugins-off.txt` in the
/// app's Documents directory. A stand-in for the settings toggle until M5's UI.
#[cfg(feature = "plugins")]
fn plugins_enabled() -> bool {
    match std::env::var("HOME") {
        Ok(home) => {
            !std::path::Path::new(&format!("{home}/Documents/moth-plugins-off.txt")).exists()
        }
        Err(_) => true,
    }
}

/// Where user plugins live: `Documents/moth/plugins/`. Empty/absent is fine —
/// the built-in sample runs as a default.
#[cfg(feature = "plugins")]
fn plugins_dir() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    std::path::PathBuf::from(format!("{home}/Documents/moth/plugins"))
}

/// Where user themes live: `Documents/moth/themes/`. Empty/absent falls back to
/// the demo tint.
#[cfg(feature = "bridge")]
fn themes_dir() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    std::path::PathBuf::from(format!("{home}/Documents/moth/themes"))
}

/// Where the installable plugin catalog lives: `Documents/moth/catalog/`.
#[cfg(feature = "plugins")]
fn catalog_dir() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    std::path::PathBuf::from(format!("{home}/Documents/moth/catalog"))
}

/// Proto-delta body signatures of the relabeled toggle's ON and OFF settings
/// writes, to be pinned from a `SettingsPatchProbe` capture
/// (`settings-patch: body …`). Empty keeps the toggle inert — it then never
/// acts on a guessed or unrelated setting.
#[cfg(feature = "bridge")]
const TOGGLE_ON_SIG: &[u8] = b"\"WgQaAggB\"";
#[cfg(feature = "bridge")]
const TOGGLE_OFF_SIG: &[u8] = b"\"WgIaAA==\"";

/// Flip the plugin kill-switch to match `enabled`: enabling removes
/// `moth-plugins-off.txt`, disabling writes it. Mirrors [`plugins_enabled`].
/// Takes effect on the next launch (plugins are wired at boot).
#[cfg(feature = "bridge")]
fn set_plugins_enabled(enabled: bool) {
    let Ok(home) = std::env::var("HOME") else {
        return;
    };
    let path = format!("{home}/Documents/moth-plugins-off.txt");
    if enabled {
        let _ = std::fs::remove_file(&path);
    } else {
        let _ = std::fs::write(&path, b"off");
    }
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
    // Select the Phoenix engine as early as possible — synchronously here in the
    // constructor, before `main` and before Discord's launcher reads the
    // preference. (Writing it later, after the launcher has chosen and recorded
    // `legacy`, is overwritten — that was the bug.) Pure preference write.
    unsafe { phoenix_launch::enable() };
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(500));
        boot();
    });
}

/// Force Discord's launcher to boot Phoenix: set `launch_client = "phoenix"` in
/// the `discord_fat_client` defaults suite and reset `unhealthy_phoenix_launches`
/// to 0 (so the health-fallback doesn't drop back to React Native). This mirrors
/// the engine-selection the reference mod performs. Written through NSUserDefaults
/// (objc). Self-contained so the constructor can call it in every iOS build.
#[cfg(target_os = "ios")]
mod phoenix_launch {
    use core::ffi::{c_char, c_void};

    type Id = *const c_void;
    type Sel = *const c_void;
    type CFStringRef = *const c_void;
    const KCF_UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            s: *const c_char,
            enc: u32,
        ) -> CFStringRef;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "objc", kind = "dylib")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }

    unsafe fn cfstr(s: &str) -> CFStringRef {
        match std::ffi::CString::new(s) {
            Ok(c) => CFStringCreateWithCString(core::ptr::null(), c.as_ptr(), KCF_UTF8),
            Err(_) => core::ptr::null(),
        }
    }

    unsafe fn sel(s: &str) -> Sel {
        std::ffi::CString::new(s)
            .map(|c| sel_registerName(c.as_ptr()))
            .unwrap_or(core::ptr::null())
    }

    pub unsafe fn enable() {
        let msg_a: unsafe extern "C" fn(Id, Sel) -> Id =
            core::mem::transmute(objc_msgSend as *const ());
        let msg_b: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            core::mem::transmute(objc_msgSend as *const ());
        let msg_obj: unsafe extern "C" fn(Id, Sel, Id, Id) =
            core::mem::transmute(objc_msgSend as *const ());
        let msg_int: unsafe extern "C" fn(Id, Sel, i64, Id) =
            core::mem::transmute(objc_msgSend as *const ());

        let clsname = match std::ffi::CString::new("NSUserDefaults") {
            Ok(c) => c,
            Err(_) => return,
        };
        let cls = objc_getClass(clsname.as_ptr());
        if cls.is_null() {
            return;
        }
        let suite = cfstr("discord_fat_client");
        let client_key = cfstr("launch_client");
        let phoenix = cfstr("phoenix");
        let unhealthy_key = cfstr("unhealthy_phoenix_launches");
        if suite.is_null() || client_key.is_null() || phoenix.is_null() || unhealthy_key.is_null() {
            return;
        }
        let alloc = msg_a(cls, sel("alloc"));
        let defaults = msg_b(alloc, sel("initWithSuiteName:"), suite as Id);
        if !defaults.is_null() {
            msg_obj(
                defaults,
                sel("setObject:forKey:"),
                phoenix as Id,
                client_key as Id,
            );
            msg_int(defaults, sel("setInteger:forKey:"), 0, unhealthy_key as Id);
        }
        CFRelease(suite);
        CFRelease(client_key);
        CFRelease(phoenix);
        CFRelease(unhealthy_key);
    }
}

/// Read-only reconnaissance + localhost viewer, wired at launch (iOS `recon`
/// build only). Reads the mapped `PhoenixFatClient __TEXT` and hands it to the
/// portable `moth_recon::analyze`; serves the capture buffer over localhost.
///
/// WIP, device-only, compiled by the macOS CI `recon` build but validated
/// on-device. See docs/m2-bringup-iphone.md.
#[cfg(all(target_os = "ios", feature = "recon"))]
mod recon {
    use core::ffi::{c_char, c_int, c_void, CStr};

    use moth_bridge::RingLog;

    extern "C" {
        fn _dyld_image_count() -> u32;
        fn _dyld_get_image_name(index: u32) -> *const c_char;
        fn _dyld_get_image_header(index: u32) -> *const c_void;
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    const RTLD_NOW: c_int = 2;

    // --- CoreFoundation (CFPreferences) FFI, for reading the Phoenix launch
    // preference. Opaque CF types are modelled as thin pointers. ---
    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFArrayRef = *const c_void;
    const KCF_UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    #[allow(non_upper_case_globals)]
    extern "C" {
        static kCFPreferencesCurrentApplication: CFStringRef;
        static kCFPreferencesCurrentUser: CFStringRef;
        static kCFPreferencesAnyUser: CFStringRef;
        static kCFPreferencesAnyHost: CFStringRef;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFStringGetCString(s: CFStringRef, buf: *mut c_char, size: isize, encoding: u32) -> u8;
        fn CFCopyDescription(cf: CFTypeRef) -> CFStringRef;
        fn CFRelease(cf: CFTypeRef);
        fn CFArrayGetCount(arr: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(arr: CFArrayRef, idx: isize) -> *const c_void;
        fn CFPreferencesCopyKeyList(
            app: CFStringRef,
            user: CFStringRef,
            host: CFStringRef,
        ) -> CFArrayRef;
        fn CFPreferencesCopyValue(
            key: CFStringRef,
            app: CFStringRef,
            user: CFStringRef,
            host: CFStringRef,
        ) -> CFTypeRef;
    }

    unsafe fn cfstr(s: &str) -> CFStringRef {
        match std::ffi::CString::new(s) {
            Ok(c) => CFStringCreateWithCString(core::ptr::null(), c.as_ptr(), KCF_UTF8),
            Err(_) => core::ptr::null(),
        }
    }

    // --- Objective-C runtime, to write the preference through NSUserDefaults so
    // it lands in Discord's live defaults cache (CFPreferences writes can be
    // clobbered by the app's cached NSUserDefaults). CFString is toll-free
    // bridged to NSString, so CFStringRef doubles as an id. ---
    type Id = *const c_void;
    type Sel = *const c_void;

    #[link(name = "objc", kind = "dylib")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }

    unsafe fn sel(name: &str) -> Sel {
        std::ffi::CString::new(name)
            .map(|c| sel_registerName(c.as_ptr()))
            .unwrap_or(core::ptr::null())
    }

    /// `[[NSUserDefaults alloc] initWithSuiteName:suite] setObject:value
    /// forKey:key]`. Writes into the shared defaults cache. Best-effort.
    unsafe fn ns_set_suite_string(suite: &str, key: &str, value: &str) -> bool {
        let msg_a: unsafe extern "C" fn(Id, Sel) -> Id =
            core::mem::transmute(objc_msgSend as *const ());
        let msg_b: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            core::mem::transmute(objc_msgSend as *const ());
        let msg_c: unsafe extern "C" fn(Id, Sel, Id, Id) =
            core::mem::transmute(objc_msgSend as *const ());

        let cls_name = match std::ffi::CString::new("NSUserDefaults") {
            Ok(c) => c,
            Err(_) => return false,
        };
        let cls = objc_getClass(cls_name.as_ptr());
        if cls.is_null() {
            return false;
        }
        let (suite_s, key_s, val_s) = (cfstr(suite), cfstr(key), cfstr(value));
        if suite_s.is_null() || key_s.is_null() || val_s.is_null() {
            return false;
        }
        let alloc = msg_a(cls, sel("alloc"));
        let defaults = msg_b(alloc, sel("initWithSuiteName:"), suite_s as Id);
        let ok = if defaults.is_null() {
            false
        } else {
            msg_c(defaults, sel("setObject:forKey:"), val_s as Id, key_s as Id);
            true
        };
        // NSUserDefaults copies the key/value; our CFString refs can be released.
        CFRelease(suite_s);
        CFRelease(key_s);
        CFRelease(val_s);
        ok
    }

    unsafe fn cfstring_to_rust(s: CFStringRef) -> Option<String> {
        if s.is_null() {
            return None;
        }
        let mut buf = [0i8; 2048];
        if CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as isize, KCF_UTF8) != 0 {
            Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
        } else {
            None
        }
    }

    /// Dump the launch-related keys of one preferences domain to the log. This
    /// is how we learn the exact `phoenixLaunchClient` key and its current value
    /// without guessing — the auto-enable step then writes it back.
    unsafe fn dump_defaults_domain(log: &RingLog, app: CFStringRef, label: &str) {
        if app.is_null() {
            return;
        }
        let (mut user, mut host) = (kCFPreferencesCurrentUser, kCFPreferencesAnyHost);
        let mut keys = CFPreferencesCopyKeyList(app, user, host);
        if keys.is_null() {
            user = kCFPreferencesAnyUser;
            host = kCFPreferencesAnyHost;
            keys = CFPreferencesCopyKeyList(app, user, host);
        }
        if keys.is_null() {
            log.push(format!("defaults[{label}]: none readable"));
            return;
        }
        let n = CFArrayGetCount(keys);
        log.push(format!(
            "defaults[{label}]: {n} keys; launch/phoenix matches:"
        ));
        let mut shown = 0;
        let mut all_names: Vec<String> = Vec::new();
        for i in 0..n {
            let k = CFArrayGetValueAtIndex(keys, i) as CFStringRef;
            let name = match cfstring_to_rust(k) {
                Some(s) => s,
                None => continue,
            };
            all_names.push(name.clone());
            let low = name.to_lowercase();
            if low.contains("phoenix")
                || low.contains("launch")
                || low.contains("client")
                || low.contains("healthy")
            {
                let val = CFPreferencesCopyValue(k, app, user, host);
                let desc = if val.is_null() {
                    "<nil>".to_string()
                } else {
                    let d = CFCopyDescription(val);
                    let s = cfstring_to_rust(d).unwrap_or_else(|| "<undescribable>".to_string());
                    if !d.is_null() {
                        CFRelease(d);
                    }
                    CFRelease(val);
                    s
                };
                log.push(format!("  {name} = {desc}"));
                shown += 1;
                if shown >= 40 {
                    break;
                }
            }
        }
        if shown == 0 {
            log.push(format!("  (no launch/phoenix keys in [{label}])"));
        }
        // Safety net: list every key name so we can spot an unexpectedly-named
        // control knob without another round-trip.
        log.push(format!("  all[{label}] keys: {}", all_names.join(", ")));
        CFRelease(keys);
    }

    /// Read the Phoenix launch preference from both the app-group suite and the
    /// app's own domain, and log what we find. Pure read — sets nothing.
    unsafe fn dump_phoenix_defaults(log: &RingLog) {
        log.push("defaults: reading Phoenix launch preference…".to_string());
        for suite_name in ["discord_fat_client", "group.com.hammerandchisel.discord"] {
            if let Ok(id) = std::ffi::CString::new(suite_name) {
                let suite = CFStringCreateWithCString(core::ptr::null(), id.as_ptr(), KCF_UTF8);
                dump_defaults_domain(log, suite, suite_name);
                if !suite.is_null() {
                    CFRelease(suite);
                }
            }
        }
        dump_defaults_domain(log, kCFPreferencesCurrentApplication, "app");
    }

    /// Re-assert the engine preference late (the constructor sets it before
    /// `main`; this re-arms it after boot in case the launcher rewrote it).
    /// `launch_client = "phoenix"` in the `discord_fat_client` suite.
    unsafe fn enable_phoenix_launch(log: &RingLog) {
        let app = cfstr("discord_fat_client");
        let key = cfstr("launch_client");
        if app.is_null() || key.is_null() {
            log.push("enable: CFString allocation failed".to_string());
            return;
        }
        let user = kCFPreferencesCurrentUser;
        let host = kCFPreferencesAnyHost;
        let prev = CFPreferencesCopyValue(key, app, user, host);
        let prev_s = if prev.is_null() {
            "<nil>".to_string()
        } else {
            let d = CFCopyDescription(prev);
            let s = cfstring_to_rust(d).unwrap_or_else(|| "<?>".to_string());
            if !d.is_null() {
                CFRelease(d);
            }
            CFRelease(prev);
            s
        };
        CFRelease(app);
        CFRelease(key);

        let ok = ns_set_suite_string("discord_fat_client", "launch_client", "phoenix");
        log.push(format!(
            "enable: discord_fat_client/launch_client {prev_s} -> \"phoenix\" (ok={ok})"
        ));
    }

    pub fn start(log: RingLog) {
        // Bring up the output channels first so the log is live immediately,
        // then wait for PhoenixFatClient (it loads indirectly, after the core
        // initialises — often only once the app is past the splash/login).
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

        // Phoenix launch enablement: log the current launch preference, then
        // auto-enable Phoenix (write it back). Takes effect on the next launch.
        unsafe {
            dump_phoenix_defaults(&log);
            enable_phoenix_launch(&log);
        }

        wait_for_phoenix_then_recon(&log);
    }

    /// Wait (up to ~120s, with heartbeats) for `PhoenixFatClient` to load, then
    /// scan its `__TEXT` and run the bridge bring-up. The framework is pulled in
    /// indirectly, so interacting with the app (logging in, opening a channel)
    /// is what triggers it; this keeps the output live while waiting.
    fn wait_for_phoenix_then_recon(log: &RingLog) {
        log.push("recon: waiting for PhoenixFatClient to load…");
        const STEP_MS: u32 = 500;
        const MAX_MS: u32 = 20_000;
        let mut waited = 0u32;
        let mut slice = loop {
            match unsafe { phoenix_text_slice() } {
                Ok(s) => break Some(s),
                Err(ReconErr::NotLoaded) => {
                    if waited >= MAX_MS {
                        break None;
                    }
                    if waited > 0 && waited % 10_000 == 0 {
                        log.push(format!(
                            "recon: still waiting for PhoenixFatClient ({}s) — try using the app…",
                            waited / 1000
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(STEP_MS as u64));
                    waited += STEP_MS;
                }
                Err(e) => {
                    log.push(format!("recon: {e}"));
                    break None;
                }
            }
        };

        // Not auto-loaded: Discord dlopen's PhoenixFatClient on demand and falls
        // back to React Native if it fails ("Phoenix didn't load; launching
        // React Native" lives in the main binary). Force the dlopen ourselves to
        // surface the exact reason via dlerror() — bad signature, policy, or a
        // missing dependency — then re-check.
        if slice.is_none() {
            if unsafe { try_force_load_phoenix(log) } {
                slice = unsafe { phoenix_text_slice() }.ok();
            }
        }

        match slice {
            Some(s) => {
                log.push("recon: PhoenixFatClient mapped — scanning __TEXT");
                let report = moth_recon::analyze(s);
                for line in report.render() {
                    log.push(line);
                }
                // Bridge bring-up (locate/swap) now that the framework is mapped.
                bringup_bridge(log);
            }
            None => {
                log.push("recon: PhoenixFatClient unavailable (RN-fallback?)");
                unsafe { dump_images(log) };
            }
        }
    }

    /// Discord loads PhoenixFatClient lazily and silently drops to React Native
    /// if it fails. Force the load ourselves so `dlerror()` reveals *why* — the
    /// single most useful fact for a non-loading guest. Returns true if it maps.
    unsafe fn try_force_load_phoenix(log: &RingLog) -> bool {
        let exe_ptr = _dyld_get_image_name(0);
        if exe_ptr.is_null() {
            log.push("dlopen: main image path unavailable".to_string());
            return false;
        }
        let exe = CStr::from_ptr(exe_ptr).to_string_lossy();
        let dir = match exe.rfind('/') {
            Some(i) => &exe[..i],
            None => return false,
        };
        let path = format!("{dir}/Frameworks/PhoenixFatClient.framework/PhoenixFatClient");
        log.push(format!("dlopen: forcing load of {path}"));
        let cpath = match std::ffi::CString::new(path) {
            Ok(c) => c,
            Err(_) => return false,
        };
        // Clear any stale error, then attempt the load.
        dlerror();
        let handle = dlopen(cpath.as_ptr(), RTLD_NOW);
        if handle.is_null() {
            let e = dlerror();
            let why = if e.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(e).to_string_lossy().into_owned()
            };
            log.push(format!("dlopen: FAILED — {why}"));
            false
        } else {
            log.push("dlopen: PhoenixFatClient mapped by Moth".to_string());
            true
        }
    }

    /// Resolve the bridge slots (and, in a `bridge` build, swap them). Read-only
    /// in a `locate` build; a no-op in a plain `recon` build. Every outcome is
    /// pushed to the viewer log, including the error path (originals untouched).
    #[allow(unused_variables)]
    fn bringup_bridge(log: &RingLog) {
        #[cfg(feature = "locate")]
        {
            log.push("locate: resolving bridge slots…".to_string());
            for line in unsafe { moth_bridge::ios::locate_report() }.lines() {
                log.push(line.to_string());
            }
        }

        #[cfg(feature = "bridge")]
        {
            log.push("bridge: installing vtable swap…");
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
