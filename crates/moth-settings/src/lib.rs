//! `moth-settings` — the in-client Moth surface: toggle plugins, per-plugin
//! settings and permission display, install from URL/file, and a log/console.
//!
//! It is itself drawn with `moth-ui` (UI-op batches), so it looks native. This
//! is the highest-leverage early feature because it is also the plugin/theme
//! manager. Built at M5 once UI-op encoding is in place; the data model is
//! sketched here.

/// A row in the plugin manager.
#[derive(Clone, Debug)]
pub struct PluginEntry {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Capability ids to show on the consent/permission screen.
    pub granted: Vec<String>,
}

/// TODO(M5): render these as native settings pages via `moth-ui`, wire toggles
/// back to `moth-runtime`, and show the permission list from `moth-api`.
#[derive(Default)]
pub struct Settings {
    pub plugins: Vec<PluginEntry>,
}
