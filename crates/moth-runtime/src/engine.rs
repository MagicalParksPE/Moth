// Each plugin runs in its own QuickJS runtime and context, so plugins are
// heap-isolated from each other and from the host.
//
// Loading: the runtime injects host primitives (e.g. `__moth_log`), evaluates a
// JS bootstrap that builds the capability-scoped `moth` global on top of them
// (matching `sdk/moth.d.ts`), then evaluates the plugin bundle — an IIFE that
// assigns its exports to `MothPlugin`, so `MothPlugin.default` is the
// `definePlugin({...})` object. `onLoad` runs once here.
//
// Dispatch: a hook (`onSend`, `rewriteInbound`) is invoked only if the plugin
// holds the gating capability; its return value maps to a `moth_api::Verdict`
// (`{replace}` -> Replace, `{drop:true}` -> Drop, anything else -> Keep). A
// hook that throws is logged and treated as Keep, so a buggy or hostile plugin
// can never block or corrupt traffic.

use crate::{Plugin, PluginRuntime, RuntimeError};
use moth_api::{Capability, Grants, Verdict};
use rquickjs::{CatchResultExt, Context, Function, Object, Runtime, Value};

/// JS run first in every plugin context: builds the `moth` global from the host
/// primitives. Storage and settings are per-plugin in-memory maps for now.
const BOOTSTRAP: &str = r#"
globalThis.moth = (() => {
  const kv = (m) => ({
    get: (k) => (m.has(k) ? m.get(k) : undefined),
    set: (k, v) => { m.set(k, v); },
    remove: (k) => { m.delete(k); },
  });
  return {
    log: {
      info: (m) => __moth_log(0, String(m)),
      warn: (m) => __moth_log(1, String(m)),
      error: (m) => __moth_log(2, String(m)),
    },
    storage: kv(new Map()),
    settings: kv(new Map()),
  };
})();
"#;

/// A plugin that is loaded and live in its own JS context.
struct Loaded {
    id: String,
    _rt: Runtime, // must outlive the context; dropped on unload
    ctx: Context,
    grants: Grants,
}

/// QuickJS-backed [`PluginRuntime`]. One isolated runtime+context per plugin.
#[derive(Default)]
pub struct JsRuntime {
    loaded: Vec<Loaded>,
}

impl JsRuntime {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl PluginRuntime for JsRuntime {
    fn load(&mut self, plugin: Plugin) -> Result<(), RuntimeError> {
        let fail = |e: String| RuntimeError::Load(plugin.id.clone(), e);

        let rt = Runtime::new().map_err(|e| fail(e.to_string()))?;
        let ctx = Context::full(&rt).map_err(|e| fail(e.to_string()))?;

        let id = plugin.id.clone();
        let source = plugin.source.clone();

        ctx.with(|ctx| -> Result<(), String> {
            // Host primitive: structured logging. (More primitives, e.g. UI,
            // are added here and gated by capability as they gain real effects.)
            let pid = id.clone();
            let logf = Function::new(ctx.clone(), move |level: i32, msg: String| match level {
                0 => log::info!("[plugin {pid}] {msg}"),
                1 => log::warn!("[plugin {pid}] {msg}"),
                _ => log::error!("[plugin {pid}] {msg}"),
            })
            .map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__moth_log", logf)
                .map_err(|e| e.to_string())?;

            ctx.eval::<(), _>(BOOTSTRAP.as_bytes())
                .catch(&ctx)
                .map_err(|e| e.to_string())?;

            // The plugin bundle (IIFE) assigns its exports to `MothPlugin`.
            ctx.eval::<(), _>(source.as_bytes())
                .catch(&ctx)
                .map_err(|e| e.to_string())?;

            // Require a definition; run its optional `onLoad`.
            let def = plugin_def(&ctx).map_err(|_| {
                "plugin did not export a definition (MothPlugin.default)".to_string()
            })?;
            if let Ok(on_load) = def.get::<_, Function>("onLoad") {
                on_load
                    .call::<_, Value>(())
                    .catch(&ctx)
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        })
        .map_err(fail)?;

        self.loaded.push(Loaded {
            id: plugin.id,
            _rt: rt,
            ctx,
            grants: plugin.grants,
        });
        Ok(())
    }

    fn unload(&mut self, id: &str) {
        self.loaded.retain(|p| p.id != id);
    }

    fn loaded(&self) -> Vec<String> {
        self.loaded.iter().map(|p| p.id.clone()).collect()
    }
}

/// Fetch the plugin's exported definition object (`MothPlugin.default`).
fn plugin_def<'js>(ctx: &rquickjs::Ctx<'js>) -> Result<Object<'js>, rquickjs::Error> {
    ctx.globals()
        .get::<_, Object>("MothPlugin")?
        .get::<_, Object>("default")
}

impl JsRuntime {
    /// Invoke a plugin hook (`hook`, a method on the exported definition) with a
    /// message `{channelId, content}` and map its return to a [`Verdict`]. The
    /// hook runs only if the plugin holds `cap`; a missing hook, an exception,
    /// or a return that isn't a verdict all yield [`Verdict::Keep`].
    #[must_use]
    pub fn dispatch(&self, id: &str, hook: &str, cap: Capability, content: &str) -> Verdict {
        let Some(p) = self.loaded.iter().find(|p| p.id == id) else {
            return Verdict::Keep;
        };
        if !p.grants.has(cap) {
            return Verdict::Keep;
        }
        p.ctx.with(|ctx| {
            let Ok(def) = plugin_def(&ctx) else {
                return Verdict::Keep;
            };
            let Ok(func) = def.get::<_, Function>(hook) else {
                return Verdict::Keep; // hook not implemented
            };
            let Ok(msg) = Object::new(ctx.clone()) else {
                return Verdict::Keep;
            };
            let _ = msg.set("content", content);
            let _ = msg.set("channelId", "");
            match func.call::<_, Value>((msg,)).catch(&ctx) {
                Ok(v) => interpret_verdict(&v),
                Err(e) => {
                    log::warn!("[plugin {id}] {hook} threw: {e}");
                    Verdict::Keep
                }
            }
        })
    }

    /// Inbound-render hook (`rewriteInbound`), gated by [`Capability::Rewrite`].
    #[must_use]
    pub fn rewrite_inbound(&self, id: &str, content: &str) -> Verdict {
        self.dispatch(id, "rewriteInbound", Capability::Rewrite, content)
    }

    /// Outbound-message hook (`onSend`), gated by [`Capability::Messages`].
    #[must_use]
    pub fn on_send(&self, id: &str, content: &str) -> Verdict {
        self.dispatch(id, "onSend", Capability::Messages, content)
    }
}

/// Map a hook's JS return value to a [`Verdict`]: `{replace: "..."}` → Replace,
/// `{drop: true}` → Drop, anything else (incl. `undefined`) → Keep.
fn interpret_verdict(v: &Value) -> Verdict {
    let Some(obj) = v.as_object() else {
        return Verdict::Keep;
    };
    if let Ok(s) = obj.get::<_, String>("replace") {
        return Verdict::Replace(s);
    }
    if matches!(obj.get::<_, bool>("drop"), Ok(true)) {
        return Verdict::Drop;
    }
    Verdict::Keep
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(id: &str, source: &str, grants: Grants) -> Plugin {
        Plugin {
            id: id.into(),
            name: id.into(),
            version: "1.0.0".into(),
            author: "test".into(),
            grants,
            source: source.into(),
            enabled: true,
        }
    }

    /// Minimal inline plugin in the bundle's shape (assigns `MothPlugin`).
    fn inline(body: &str) -> String {
        format!("var MothPlugin = {{ default: {body} }};")
    }

    #[test]
    fn loads_and_runs_onload() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "hello",
            &inline(r#"{ onLoad() { moth.log.info("hi"); } }"#),
            Grants::new(),
        ))
        .expect("loads");
        assert_eq!(rt.loaded(), vec!["hello".to_string()]);
    }

    #[test]
    fn rejects_bundle_without_definition() {
        let mut rt = JsRuntime::new();
        assert!(rt
            .load(plugin("empty", "var x = 1;", Grants::new()))
            .is_err());
    }

    #[test]
    fn onsend_replace_and_drop_and_keep() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "rules",
            &inline(
                r#"{ onSend(m) {
                     if (m.content.includes("secret")) return { drop: true };
                     if (m.content.includes("x")) return { replace: m.content.replace("x","y") };
                   } }"#,
            ),
            Grants::from_iter([Capability::Messages]),
        ))
        .unwrap();
        assert_eq!(rt.on_send("rules", "axe"), Verdict::Replace("aye".into()));
        assert_eq!(rt.on_send("rules", "secret stuff"), Verdict::Drop);
        assert_eq!(rt.on_send("rules", "hello"), Verdict::Keep);
    }

    #[test]
    fn hook_not_called_without_capability() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "ungranted",
            &inline(r#"{ onSend(m) { return { replace: "HACKED" }; } }"#),
            Grants::new(),
        ))
        .unwrap();
        assert_eq!(rt.on_send("ungranted", "hi"), Verdict::Keep);
    }

    #[test]
    fn throwing_hook_keeps() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "boom",
            &inline(r#"{ onSend(m) { throw new Error("boom"); } }"#),
            Grants::from_iter([Capability::Messages]),
        ))
        .unwrap();
        assert_eq!(rt.on_send("boom", "hi"), Verdict::Keep);
    }

    #[test]
    fn plugins_are_isolated() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "a",
            &inline(r#"{ onLoad() { globalThis.leaked = 1; } }"#),
            Grants::new(),
        ))
        .unwrap();
        rt.load(plugin(
            "b",
            &inline(
                r#"{ onLoad() { if (typeof globalThis.leaked !== "undefined") throw new Error("leak"); } }"#,
            ),
            Grants::new(),
        ))
        .expect("b has a fresh global");
    }

    /// The real sample plugin, bundled by `sdk/build.mjs` (esbuild IIFE).
    #[test]
    fn runs_the_real_text_replace_sample() {
        let bundle = include_str!("../tests/fixtures/text-replace.js");
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "text-replace",
            bundle,
            Grants::from_iter([Capability::Messages]),
        ))
        .expect("the bundled sample loads and onLoad runs");
        assert_eq!(
            rt.on_send("text-replace", "well :shrug: ok"),
            Verdict::Replace("well ¯\\_(ツ)_/¯ ok".into())
        );
        // The wire-surviving rule: `brb` is plain text Discord doesn't expand,
        // so this is the rule that actually fires on-device.
        assert_eq!(
            rt.on_send("text-replace", "brb lunch"),
            Verdict::Replace("be right back lunch".into())
        );
        assert_eq!(rt.on_send("text-replace", "nothing here"), Verdict::Keep);
    }

    #[test]
    fn unload_removes_plugin() {
        let mut rt = JsRuntime::new();
        rt.load(plugin("x", &inline("{ }"), Grants::new())).unwrap();
        rt.unload("x");
        assert!(rt.loaded().is_empty());
    }
}
