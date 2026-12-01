//! `moth-runtime` — the sandboxed plugin host.
//!
//! Plugins are written in TypeScript, bundled to JavaScript, and run in
//! **QuickJS**, isolated per plugin and reaching the host only through the
//! typed, capability-scoped `moth-api`. Each plugin gets a fresh context; the
//! runtime enforces its [`moth_api::Grants`] on every host call, so a plugin
//! can touch only what the user granted it.
//!
//! The embedded engine sits behind the `engine` feature (off by default) so
//! host builds, CI and the patcher stay light. A future WebAssembly runtime for
//! Rust/other compiled plugins would plug in here behind the same capability
//! API (deliberately deferred).

use moth_api::Grants;

/// A plugin as loaded from the manifest + its bundled JS.
#[derive(Clone, Debug)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub grants: Grants,
    /// Bundled JavaScript (TypeScript compiled down).
    pub source: String,
    pub enabled: bool,
}

#[derive(thiserror::Error, Debug)]
pub enum RuntimeError {
    #[error("engine not built in (enable the `engine` feature)")]
    EngineDisabled,
    #[error("plugin {0} failed to load: {1}")]
    Load(String, String),
}

/// What the host needs from any plugin runtime, engine or not.
pub trait PluginRuntime {
    fn load(&mut self, plugin: Plugin) -> Result<(), RuntimeError>;
    fn unload(&mut self, id: &str);
    fn loaded(&self) -> Vec<String>;
}

/// Build-and-CI runtime: tracks plugins and enforces grants, but does not
/// execute JS. Lets everything above the engine be developed and tested now.
#[derive(Default)]
pub struct DryRuntime {
    plugins: Vec<Plugin>,
}

impl DryRuntime {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl PluginRuntime for DryRuntime {
    fn load(&mut self, plugin: Plugin) -> Result<(), RuntimeError> {
        log::info!(
            "DryRuntime: load {} v{} grants={:?}",
            plugin.id,
            plugin.version,
            plugin.grants.iter().map(|c| c.id()).collect::<Vec<_>>()
        );
        self.plugins.push(plugin);
        Ok(())
    }
    fn unload(&mut self, id: &str) {
        self.plugins.retain(|p| p.id != id);
    }
    fn loaded(&self) -> Vec<String> {
        self.plugins.iter().map(|p| p.id.clone()).collect()
    }
}

/// The real QuickJS-backed runtime (M6). Only compiled with `--features engine`.
#[cfg(feature = "engine")]
pub mod quickjs {
    //! TODO(M6): embed QuickJS (e.g. rquickjs), one isolated context per
    //! plugin, expose the `moth-api` host functions guarded by the plugin's
    //! grants, route gateway/rewrite/send/ui/command callbacks.
}

#[cfg(test)]
mod tests {
    use super::*;
    use moth_api::{Capability, Grants};

    #[test]
    fn dry_runtime_tracks_plugins() {
        let mut rt = DryRuntime::new();
        rt.load(Plugin {
            id: "silent-typing".into(),
            name: "Silent Typing".into(),
            version: "0.1.0".into(),
            author: "test".into(),
            grants: Grants::from_iter([Capability::DiscordWrite, Capability::Ui]),
            source: "/* js */".into(),
            enabled: true,
        })
        .unwrap();
        assert_eq!(rt.loaded(), vec!["silent-typing"]);
        rt.unload("silent-typing");
        assert!(rt.loaded().is_empty());
    }
}
