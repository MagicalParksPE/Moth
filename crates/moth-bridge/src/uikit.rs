//! `uikit` — the Objective-C / UIKit layer behind Moth's native-settings
//! interactivity. **Device-only** (behind the `uikit` feature; pulls `objc2`),
//! never built in host CI.
//!
//! On-device recon established that a tap is not delivered over the Phoenix
//! wire with the node it hit (see `docs/settings-ui.md`): the host does
//! hit-testing and press handling in its own layer. So Moth catches taps where
//! they actually resolve — in UIKit. This module installs a non-cancelling
//! `UITapGestureRecognizer` on the key window; when it fires it hit-tests the
//! touch, walks the view hierarchy, and reads each view's
//! `accessibilityIdentifier`. A `moth.*` identifier (see [`moth_tap`]) is a
//! view Moth tagged; everything else is Discord's and is left untouched.
//!
//! This first step is **recon + de-risk**: it proves the gesture install is
//! safe on-device and logs the identifier chain of whatever is tapped, which
//! reveals Discord's own settings-row identifier scheme (so a relabel anchor
//! and the identifier property key can be chosen). Dispatch of a matched
//! identifier to a Moth action (via [`moth_tap::Registry`]) is the next step;
//! here a match is only logged.
//!
//! The recogniser is installed with `cancelsTouchesInView = NO` and a delegate
//! that allows simultaneous recognition, so it observes without stealing taps
//! from Discord's own controls.

use core::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, Bool, NSObject};
use objc2::{class, define_class, msg_send, sel, ClassType};
use objc2_core_foundation::CGPoint;

use crate::RingLog;

/// Max superviews to walk up from the hit view looking for a tagged ancestor.
const CHAIN_DEPTH: usize = 8;
/// Re-attempt the install this many times while the key window doesn't exist
/// yet (the window is created after the dylib loads).
const MAX_ATTEMPTS: usize = 100;
/// Delay between install attempts, in milliseconds.
const RETRY_MS: u64 = 150;

static TAP_LOG: OnceLock<RingLog> = OnceLock::new();
/// The identifier→action registry. Built and fully populated by the caller
/// before install; read-only afterwards, pressed from the (main-thread) tap
/// handler. Absent until `install_tap_recon` provides one (recon-only mode).
static REGISTRY: OnceLock<moth_tap::Registry> = OnceLock::new();
/// Our shared observer, leaked (+1) and kept forever: a gesture recogniser does
/// not retain its target or delegate, so Moth must keep it alive. Stored as a
/// raw pointer bits value; only ever touched on the main thread.
static OBSERVER: AtomicUsize = AtomicUsize::new(0);
static ATTACHED: AtomicBool = AtomicBool::new(false);
static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "MothTapObserver"]
    struct TapObserver;

    impl TapObserver {
        /// Target action for the tap recogniser.
        #[unsafe(method(mothHandleTap:))]
        fn moth_handle_tap(&self, recognizer: *mut AnyObject) {
            on_tap(recognizer);
        }

        /// `UIGestureRecognizerDelegate`: recognise alongside Discord's own
        /// recognisers so we never consume a tap meant for a real control.
        #[unsafe(method(gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:))]
        fn should_recognize_simultaneously(
            &self,
            _recognizer: *mut AnyObject,
            _other: *mut AnyObject,
        ) -> Bool {
            Bool::YES
        }
    }
);

/// Install the tap observer with an action `registry`. Safe to call from any
/// thread at load time: the actual UIKit work is scheduled onto the main
/// queue, and retried until the key window exists. Call once, early (e.g. from
/// loader boot), with the registry already populated.
pub fn install_tap_recon(log: RingLog, registry: moth_tap::Registry) {
    let _ = TAP_LOG.set(log);
    let _ = REGISTRY.set(registry);
    schedule(0);
}

fn log_line(line: impl Into<String>) {
    if let Some(log) = TAP_LOG.get() {
        log.push(line.into());
    }
}

/// Our shared observer pointer, created lazily on first use (main thread).
fn observer() -> *mut AnyObject {
    let existing = OBSERVER.load(Ordering::Acquire);
    if existing != 0 {
        return existing as *mut AnyObject;
    }
    let obj: Retained<TapObserver> = unsafe { msg_send![TapObserver::class(), new] };
    let raw = Retained::into_raw(obj) as usize; // leak: lives for the app
    match OBSERVER.compare_exchange(0, raw, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => raw as *mut AnyObject,
        Err(winner) => {
            // Another thread won; release our extra and use theirs.
            unsafe {
                drop(Retained::from_raw(raw as *mut TapObserver));
            }
            winner as *mut AnyObject
        }
    }
}

/// Find the key window (or the first window as a fallback). `UIApplication.windows`
/// is deprecated but still present and adequate for attaching an observer.
unsafe fn key_window() -> *mut AnyObject {
    let app: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
    if app.is_null() {
        return core::ptr::null_mut();
    }
    let windows: *mut AnyObject = msg_send![app, windows];
    if windows.is_null() {
        return core::ptr::null_mut();
    }
    let count: usize = msg_send![windows, count];
    let mut first: *mut AnyObject = core::ptr::null_mut();
    for i in 0..count {
        let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
        if i == 0 {
            first = w;
        }
        let is_key: Bool = msg_send![w, isKeyWindow];
        if is_key.as_bool() {
            return w;
        }
    }
    first
}

/// Attach the recogniser to the key window; retry on the main queue until the
/// window exists. Runs on the main thread (scheduled via `dispatch_after_f`).
fn attach_or_retry() {
    if ATTACHED.load(Ordering::Acquire) {
        return;
    }
    let attempts = ATTEMPTS.fetch_add(1, Ordering::AcqRel);
    let window = unsafe { key_window() };
    if window.is_null() {
        if attempts + 1 < MAX_ATTEMPTS {
            schedule(RETRY_MS);
        } else {
            log_line("uikit: gave up — no key window");
        }
        return;
    }

    let obs = observer();
    unsafe {
        let recognizer: Retained<AnyObject> = msg_send![class!(UITapGestureRecognizer), new];
        let _: () = msg_send![&*recognizer, addTarget: obs, action: sel!(mothHandleTap:)];
        let _: () = msg_send![&*recognizer, setCancelsTouchesInView: Bool::NO];
        let _: () = msg_send![&*recognizer, setDelaysTouchesBegan: Bool::NO];
        let _: () = msg_send![&*recognizer, setDelaysTouchesEnded: Bool::NO];
        let _: () = msg_send![&*recognizer, setDelegate: obs];
        // The window retains the recogniser, so dropping our `Retained` after
        // this is fine.
        let _: () = msg_send![window, addGestureRecognizer: &*recognizer];
    }
    ATTACHED.store(true, Ordering::Release);
    log_line("uikit: tap observer attached to key window");
}

/// Handle one tap: hit-test, then walk up the view hierarchy reading each
/// view's `accessibilityIdentifier`, logging the chain and any `moth.*` match.
fn on_tap(recognizer: *mut AnyObject) {
    if recognizer.is_null() {
        return;
    }
    autoreleasepool(|_| unsafe {
        let view: *mut AnyObject = msg_send![recognizer, view];
        if view.is_null() {
            return;
        }
        let point: CGPoint = msg_send![recognizer, locationInView: view];
        let event: *mut AnyObject = core::ptr::null_mut();
        let hit: *mut AnyObject = msg_send![view, hitTest: point, withEvent: event];
        let mut current = if hit.is_null() { view } else { hit };

        let mut chain: Vec<String> = Vec::new();
        let mut matched: Option<String> = None;
        for _ in 0..CHAIN_DEPTH {
            if current.is_null() {
                break;
            }
            let identifier = identifier_of(current);
            let class = class_name(current);
            if matched.is_none() && moth_tap::is_moth(&identifier) {
                matched = Some(identifier.clone());
            }
            chain.push(if identifier.is_empty() {
                class
            } else {
                format!("{class}#{identifier}")
            });
            let superview: *mut AnyObject = msg_send![current, superview];
            current = superview;
        }

        // Dispatch a Moth-tagged tap to its action; a non-Moth tap is only
        // logged (recon). The registry is read-only post-install, so a shared
        // reference is safe from the main-thread handler.
        let outcome = match (matched.as_deref(), REGISTRY.get()) {
            (Some(id), Some(registry)) => match registry.press(id) {
                moth_tap::Pressed::Fired => "fired",
                moth_tap::Pressed::NoHandler => "no-handler",
                moth_tap::Pressed::NotMoth => "not-moth",
            },
            (Some(_), None) => "no-registry",
            (None, _) => "-",
        };
        let matched = matched.as_deref().unwrap_or("-");
        log_line(format!(
            "uikit tap: moth={matched} action={outcome} chain=[{}]",
            chain.join(" < ")
        ));
    });
}

/// Read a view's `accessibilityIdentifier` as a Rust string (empty if unset or
/// the view doesn't answer the selector).
unsafe fn identifier_of(view: *mut AnyObject) -> String {
    let responds: Bool = msg_send![view, respondsToSelector: sel!(accessibilityIdentifier)];
    if !responds.as_bool() {
        return String::new();
    }
    let identifier: *mut AnyObject = msg_send![view, accessibilityIdentifier];
    if identifier.is_null() {
        return String::new();
    }
    let utf8: *const c_char = msg_send![identifier, UTF8String];
    if utf8.is_null() {
        return String::new();
    }
    CStr::from_ptr(utf8).to_string_lossy().into_owned()
}

/// The runtime class name of an object (for recon context).
unsafe fn class_name(obj: *mut AnyObject) -> String {
    let name = object_getClassName(obj);
    if name.is_null() {
        return String::new();
    }
    CStr::from_ptr(name).to_string_lossy().into_owned()
}

unsafe extern "C" {
    fn object_getClassName(obj: *mut AnyObject) -> *const c_char;
}

// --- libdispatch: run `attach_or_retry` on the main queue after a delay ---

#[allow(non_upper_case_globals)]
unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_after_f(
        when: u64,
        queue: *mut c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn dispatch_time(when: u64, delta: i64) -> u64;
}

fn main_queue() -> *mut c_void {
    core::ptr::addr_of!(_dispatch_main_q) as *mut c_void
}

extern "C" fn attach_trampoline(_context: *mut c_void) {
    attach_or_retry();
}

/// Schedule `attach_or_retry` on the main queue after `delay_ms`.
fn schedule(delay_ms: u64) {
    unsafe {
        let when = dispatch_time(0, delay_ms.saturating_mul(1_000_000) as i64);
        dispatch_after_f(when, main_queue(), core::ptr::null_mut(), attach_trampoline);
    }
}
