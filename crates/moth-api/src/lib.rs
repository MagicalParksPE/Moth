//! `moth-api` — the capability-scoped surface Moth exposes to plugins.
//!
//! Independent design. A plugin declares the [`Capability`]s it needs; the
//! runtime (`moth-runtime`) grants exactly those and the settings UI shows the
//! user what each plugin can reach. A plugin can only call host functionality
//! covered by a capability it was granted — no implicit, all-or-nothing access
//! to Moth's internals.
//!
//! This crate defines the *shape* of the boundary (capabilities, grant sets,
//! handler hook points). The concrete host implementations live behind it in
//! `moth-bridge` / `moth-host` and are filled per milestone.

use std::collections::BTreeSet;

/// A unit of access a plugin can be granted. Every variant maps to a slice of
/// the host API; absence of the capability means those calls are unavailable.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Capability {
    /// Observe gateway dispatch events (after Discord handles them).
    Gateway,
    /// Read-only query over the client's local cache.
    Stores,
    /// Rewrite inbound message content/props before render.
    Rewrite,
    /// Modify or block outbound messages.
    Messages,
    /// Read via Discord's authenticated session.
    DiscordRead,
    /// Write via Discord's authenticated session (acts with the token).
    DiscordWrite,
    /// Arbitrary outbound HTTP to non-Discord hosts.
    Http,
    /// Mount UI into host slots, add actions/sections, show toasts.
    Ui,
    /// Read/write the plugin's own key-value storage.
    Storage,
    /// Register and handle slash commands.
    Commands,
    /// Apply colour/font/appearance changes.
    Appearance,
}

impl Capability {
    /// Stable identifier used in manifests and the settings UI.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Gateway => "gateway",
            Self::Stores => "stores",
            Self::Rewrite => "rewrite",
            Self::Messages => "messages",
            Self::DiscordRead => "discord-read",
            Self::DiscordWrite => "discord-write",
            Self::Http => "http",
            Self::Ui => "ui",
            Self::Storage => "storage",
            Self::Commands => "commands",
            Self::Appearance => "appearance",
        }
    }

    /// Parse a capability from its stable [`id`](Self::id) (as it appears in a
    /// plugin manifest). The inverse of `id`; unknown ids return `None`.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "gateway" => Self::Gateway,
            "stores" => Self::Stores,
            "rewrite" => Self::Rewrite,
            "messages" => Self::Messages,
            "discord-read" => Self::DiscordRead,
            "discord-write" => Self::DiscordWrite,
            "http" => Self::Http,
            "ui" => Self::Ui,
            "storage" => Self::Storage,
            "commands" => Self::Commands,
            "appearance" => Self::Appearance,
            _ => return None,
        })
    }

    /// Human sentence for the consent screen.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Gateway => "See realtime events (messages, presence, typing).",
            Self::Stores => "Read your local Discord cache.",
            Self::Rewrite => "Change how incoming messages look.",
            Self::Messages => "Change or block messages you send.",
            Self::DiscordRead => "Read data through your Discord account.",
            Self::DiscordWrite => "Act through your Discord account.",
            Self::Http => "Talk to servers outside Discord.",
            Self::Ui => "Add buttons, sections and toasts.",
            Self::Storage => "Store its own settings and data.",
            Self::Commands => "Add slash commands.",
            Self::Appearance => "Change colours and fonts.",
        }
    }
}

/// The capabilities a plugin has been granted.
#[derive(Clone, Default, Debug)]
pub struct Grants(BTreeSet<Capability>);

impl Grants {
    #[must_use]
    pub fn new() -> Self {
        Self(BTreeSet::new())
    }

    pub fn grant(&mut self, c: Capability) {
        self.0.insert(c);
    }

    #[must_use]
    pub fn has(&self, c: Capability) -> bool {
        self.0.contains(&c)
    }

    pub fn iter(&self) -> impl Iterator<Item = Capability> + '_ {
        self.0.iter().copied()
    }

    /// Enforcement point: `Ok` if granted, else [`ApiError::Denied`].
    pub fn require(&self, c: Capability) -> Result<(), ApiError> {
        if self.has(c) {
            Ok(())
        } else {
            Err(ApiError::Denied(c))
        }
    }
}

impl FromIterator<Capability> for Grants {
    fn from_iter<I: IntoIterator<Item = Capability>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

#[derive(thiserror::Error, Debug)]
pub enum ApiError {
    #[error("capability not granted: {}", .0.id())]
    Denied(Capability),
    #[error("not available on this Phoenix build: {0}")]
    NotInThisBuild(String),
    #[error("host call failed: {0}")]
    Host(String),
}

/// Verdict a plugin returns when it inspects a mutable item (a message being
/// rendered, a message being sent). Keep = unchanged; Replace = new content.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Keep,
    Replace(String),
    Drop,
}

/// Hook points a plugin may implement. The runtime dispatches to these only
/// for capabilities the plugin holds.
pub trait PluginHooks {
    fn on_load(&mut self) {}
    fn on_unload(&mut self) {}
    /// Requires [`Capability::Rewrite`].
    fn rewrite_inbound(&mut self, _content: &str) -> Verdict {
        Verdict::Keep
    }
    /// Requires [`Capability::Messages`].
    fn on_send(&mut self, _content: &str) -> Verdict {
        Verdict::Keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_enforce() {
        let g = Grants::from_iter([Capability::Gateway, Capability::Ui]);
        assert!(g.require(Capability::Gateway).is_ok());
        assert!(matches!(
            g.require(Capability::DiscordWrite),
            Err(ApiError::Denied(Capability::DiscordWrite))
        ));
    }

    #[test]
    fn capability_ids_are_stable() {
        assert_eq!(Capability::DiscordWrite.id(), "discord-write");
    }

    #[test]
    fn from_id_round_trips_every_capability() {
        for c in [
            Capability::Gateway,
            Capability::Stores,
            Capability::Rewrite,
            Capability::Messages,
            Capability::DiscordRead,
            Capability::DiscordWrite,
            Capability::Http,
            Capability::Ui,
            Capability::Storage,
            Capability::Commands,
            Capability::Appearance,
        ] {
            assert_eq!(Capability::from_id(c.id()), Some(c));
        }
        assert_eq!(Capability::from_id("nope"), None);
    }
}
