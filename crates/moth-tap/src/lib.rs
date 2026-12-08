//! `moth-tap` — the clean-room core of Moth's native-settings interactivity:
//! a map from a tapped view's **identifier** to a Moth action.
//!
//! ## Why identifiers
//!
//! On-device recon (see `docs/settings-ui.md`) established that a tap never
//! names the tapped node on the Phoenix wire — the host does hit-testing and
//! press handling itself and only sends the guest layout geometry and
//! high-level results. So a row Moth injects cannot be recognised by watching
//! the wire for its id.
//!
//! The mechanism that works is below Phoenix, at the UIKit layer: tag an
//! injected (or relabelled) view with a namespaced **`accessibilityIdentifier`**
//! such as `moth.toggle.plugins`, observe taps with our own gesture recogniser,
//! read the hit view's identifier, and dispatch it ourselves. The device glue
//! (`moth-bridge`'s `uikit` module) owns the Objective-C side; this crate owns
//! the pure, host-testable decision: *given an identifier string, is it ours,
//! and what should it do?*
//!
//! Keeping that logic here means it is exercised by ordinary `cargo test` with
//! no device, and the Objective-C layer stays a thin reader/dispatcher.

use std::collections::HashMap;
use std::sync::Arc;

/// Every Moth-owned identifier begins with this. Anything without it belongs to
/// Discord (or another mod) and Moth leaves it alone.
pub const PREFIX: &str = "moth.";

/// What a Moth identifier asks for. The structural kinds (`OpenSettings`,
/// `TogglePlugins`) have fixed identifiers; the parameterised kinds carry the
/// part after their own prefix (a theme id, a catalog plugin id, or an opaque
/// row key) so one handler can serve many rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TapTarget {
    /// `moth.open` — open the Moth settings sheet.
    OpenSettings,
    /// `moth.toggle.plugins` — flip the master plugins on/off switch.
    TogglePlugins,
    /// `moth.theme.<id>` — select the theme `<id>`.
    Theme(String),
    /// `moth.install.<id>` — install catalog plugin `<id>`.
    Install(String),
    /// `moth.row.<key>` — a generic Moth row keyed by `<key>`.
    Row(String),
    /// A `moth.*` identifier we don't recognise (forward-compat: a newer row a
    /// future build tagged). Kept rather than dropped so the device layer can
    /// log it.
    Unknown(String),
}

/// Identifiers for the fixed kinds, so the device layer and callers agree on
/// the exact strings without hand-spelling them.
pub const ID_OPEN_SETTINGS: &str = "moth.open";
pub const ID_TOGGLE_PLUGINS: &str = "moth.toggle.plugins";

const THEME_PREFIX: &str = "moth.theme.";
const INSTALL_PREFIX: &str = "moth.install.";
const ROW_PREFIX: &str = "moth.row.";

/// Is this identifier Moth's? Cheap prefix test the device layer runs on every
/// view it walks during a tap.
#[must_use]
pub fn is_moth(identifier: &str) -> bool {
    identifier.starts_with(PREFIX)
}

/// Classify a Moth identifier into the action it denotes. Returns `None` for a
/// non-Moth identifier so a caller can `filter_map` a whole view chain.
#[must_use]
pub fn classify(identifier: &str) -> Option<TapTarget> {
    if !is_moth(identifier) {
        return None;
    }
    Some(match identifier {
        ID_OPEN_SETTINGS => TapTarget::OpenSettings,
        ID_TOGGLE_PLUGINS => TapTarget::TogglePlugins,
        _ => {
            if let Some(id) = identifier.strip_prefix(THEME_PREFIX) {
                TapTarget::Theme(id.to_owned())
            } else if let Some(id) = identifier.strip_prefix(INSTALL_PREFIX) {
                TapTarget::Install(id.to_owned())
            } else if let Some(key) = identifier.strip_prefix(ROW_PREFIX) {
                TapTarget::Row(key.to_owned())
            } else {
                TapTarget::Unknown(identifier.to_owned())
            }
        }
    })
}

/// Outcome of offering an identifier to a [`Registry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// The identifier was Moth's and a handler ran.
    Fired,
    /// The identifier was Moth's but nothing is registered for it.
    NoHandler,
    /// The identifier is not Moth's; the caller should keep walking the chain.
    NotMoth,
}

type Handler = Arc<dyn Fn() + Send + Sync>;

/// A live map from exact Moth identifier to a handler closure. Dynamic rows
/// (a theme per installed theme, an install button per catalog entry) register
/// their own identifier; fixed rows register [`ID_OPEN_SETTINGS`] etc.
///
/// The device layer holds one of these and calls [`Registry::press`] from the
/// gesture handler; the rest of Moth registers closures that run the real
/// action (open the sheet, flip the toggle, install a plugin).
#[derive(Default, Clone)]
pub struct Registry {
    handlers: HashMap<String, Handler>,
}

impl Registry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }

    /// Register (or replace) the handler for one exact identifier. The
    /// identifier must be Moth's; a non-Moth identifier is rejected (returns
    /// `false`) so a stray registration can't make Moth act on Discord's own
    /// views.
    pub fn register(
        &mut self,
        identifier: impl Into<String>,
        handler: impl Fn() + Send + Sync + 'static,
    ) -> bool {
        let identifier = identifier.into();
        if !is_moth(&identifier) {
            return false;
        }
        self.handlers.insert(identifier, Arc::new(handler));
        true
    }

    /// Drop the handler for an identifier, if any.
    pub fn unregister(&mut self, identifier: &str) {
        self.handlers.remove(identifier);
    }

    /// Is a handler registered for this exact identifier?
    #[must_use]
    pub fn is_registered(&self, identifier: &str) -> bool {
        self.handlers.contains_key(identifier)
    }

    /// Offer a tapped view's identifier to the registry. Runs the handler iff
    /// the identifier is Moth's and registered; the [`Pressed`] result tells
    /// the caller whether to stop walking the view chain (`Fired`/`NoHandler`:
    /// it was ours) or keep going (`NotMoth`).
    #[must_use]
    pub fn press(&self, identifier: &str) -> Pressed {
        if !is_moth(identifier) {
            return Pressed::NotMoth;
        }
        match self.handlers.get(identifier) {
            Some(handler) => {
                handler();
                Pressed::Fired
            }
            None => Pressed::NoHandler,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn is_moth_only_matches_prefix() {
        assert!(is_moth("moth.open"));
        assert!(is_moth("moth.theme.midnight"));
        assert!(!is_moth("discord.settings.row"));
        assert!(!is_moth("moth")); // no dot — not the namespace
        assert!(!is_moth(""));
    }

    #[test]
    fn classify_fixed_and_parameterised_kinds() {
        assert_eq!(classify("moth.open"), Some(TapTarget::OpenSettings));
        assert_eq!(
            classify("moth.toggle.plugins"),
            Some(TapTarget::TogglePlugins)
        );
        assert_eq!(
            classify("moth.theme.midnight"),
            Some(TapTarget::Theme("midnight".to_owned()))
        );
        assert_eq!(
            classify("moth.install.text-replace"),
            Some(TapTarget::Install("text-replace".to_owned()))
        );
        assert_eq!(
            classify("moth.row.about"),
            Some(TapTarget::Row("about".to_owned()))
        );
    }

    #[test]
    fn classify_unknown_moth_id_is_kept_not_dropped() {
        assert_eq!(
            classify("moth.future.gadget"),
            Some(TapTarget::Unknown("moth.future.gadget".to_owned()))
        );
        // A non-Moth id classifies to None so a chain walk can filter_map.
        assert_eq!(classify("com.discord.row"), None);
    }

    #[test]
    fn empty_parameter_still_classifies() {
        // `moth.theme.` with no id is a Theme("") — malformed, but ours; the
        // device layer logs it rather than mistaking it for Discord's.
        assert_eq!(
            classify("moth.theme."),
            Some(TapTarget::Theme(String::new()))
        );
    }

    #[test]
    fn register_rejects_non_moth_identifier() {
        let mut reg = Registry::new();
        assert!(!reg.register("discord.row", || {}));
        assert!(reg.register("moth.open", || {}));
        assert!(reg.is_registered("moth.open"));
        assert!(!reg.is_registered("discord.row"));
    }

    #[test]
    fn press_fires_registered_handler_once() {
        static HITS: AtomicUsize = AtomicUsize::new(0);
        let mut reg = Registry::new();
        reg.register("moth.toggle.plugins", || {
            HITS.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(reg.press("moth.toggle.plugins"), Pressed::Fired);
        assert_eq!(HITS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn press_distinguishes_no_handler_from_not_moth() {
        let reg = Registry::new();
        assert_eq!(reg.press("moth.open"), Pressed::NoHandler);
        assert_eq!(reg.press("com.discord.whatever"), Pressed::NotMoth);
    }

    #[test]
    fn unregister_removes_handler() {
        let mut reg = Registry::new();
        reg.register("moth.open", || {});
        assert!(reg.is_registered("moth.open"));
        reg.unregister("moth.open");
        assert!(!reg.is_registered("moth.open"));
        assert_eq!(reg.press("moth.open"), Pressed::NoHandler);
    }
}
