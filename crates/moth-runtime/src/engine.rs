// Each plugin runs in its own QuickJS runtime and context, so plugins are
// heap-isolated from each other and from the host. The only way a plugin
// reaches the host is the `moth` global object — and the runtime injects into
// it only the bindings the plugin was granted. A capability the user did not
// grant is simply absent, so calling it is a plain JS error and the plugin
// fails to load; there is no ambient, all-or-nothing access. This is the
// capability enforcement from moth_api realised at the JS boundary.

use crate::{Plugin, PluginRuntime, RuntimeError};
use moth_api::{Capability, Grants, Verdict};
use rquickjs::{CatchResultExt, Context, Function, Object, Runtime};

/// A plugin that is loaded and live in its own JS context.
struct Loaded {
    id: String,
    // The runtime must outlive the context; kept alive here, dropped on unload.
    _rt: Runtime,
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
        let grants = plugin.grants.clone();
        let source = plugin.source.clone();

        ctx.with(|ctx| -> Result<(), String> {
            let moth = Object::new(ctx.clone()).map_err(|e| e.to_string())?;

            // Always available: structured logging to the host.
            let pid = id.clone();
            let logf = Function::new(ctx.clone(), move |msg: String| {
                log::info!("[plugin {pid}] {msg}");
            })
            .map_err(|e| e.to_string())?;
            moth.set("log", logf).map_err(|e| e.to_string())?;

            // Grant-gated: `moth.toast` exists only with the Ui capability.
            // (Stub host effect for now; wired to the real UI slot later.)
            if grants.has(Capability::Ui) {
                let pid = id.clone();
                let toast = Function::new(ctx.clone(), move |msg: String| {
                    log::info!("[plugin {pid}] TOAST: {msg}");
                })
                .map_err(|e| e.to_string())?;
                moth.set("toast", toast).map_err(|e| e.to_string())?;
            }

            // Expose the granted capability ids so a plugin can feature-detect.
            let caps: Vec<String> = grants.iter().map(|c| c.id().to_owned()).collect();
            moth.set("grants", caps).map_err(|e| e.to_string())?;

            ctx.globals().set("moth", moth).map_err(|e| e.to_string())?;

            // Run the plugin. `.catch` turns a JS exception into a readable
            // message instead of an opaque "exception" error.
            ctx.eval::<(), _>(source.as_bytes())
                .catch(&ctx)
                .map_err(|e| e.to_string())?;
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

impl JsRuntime {
    /// Dispatch `content` to a plugin's JS hook function (a global named `hook`,
    /// e.g. `onInbound`) and turn its return value into a [`Verdict`]:
    /// a string → `Replace`, `false` → `Drop`, anything else (incl. a missing
    /// hook, an exception, or no change) → `Keep`. The hook is only invoked if
    /// the plugin holds `cap`; otherwise the frame is left untouched. A hook
    /// that throws is logged and treated as `Keep`, so a buggy plugin can never
    /// block or corrupt traffic.
    #[must_use]
    pub fn dispatch(&self, id: &str, hook: &str, cap: Capability, content: &str) -> Verdict {
        let Some(p) = self.loaded.iter().find(|p| p.id == id) else {
            return Verdict::Keep;
        };
        if !p.grants.has(cap) {
            return Verdict::Keep;
        }
        p.ctx.with(|ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>(hook) else {
                return Verdict::Keep; // plugin didn't define this hook
            };
            let ret = func
                .call::<_, rquickjs::Value>((content.to_string(),))
                .catch(&ctx);
            let val = match ret {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("[plugin {id}] {hook} threw: {e}");
                    return Verdict::Keep;
                }
            };
            if let Some(s) = val.as_string() {
                return s.to_string().map_or(Verdict::Keep, Verdict::Replace);
            }
            if val.as_bool() == Some(false) {
                return Verdict::Drop;
            }
            Verdict::Keep
        })
    }

    /// Inbound-message hook (`onInbound`), gated by [`Capability::Rewrite`].
    #[must_use]
    pub fn rewrite_inbound(&self, id: &str, content: &str) -> Verdict {
        self.dispatch(id, "onInbound", Capability::Rewrite, content)
    }

    /// Outbound-message hook (`onSend`), gated by [`Capability::Messages`].
    #[must_use]
    pub fn on_send(&self, id: &str, content: &str) -> Verdict {
        self.dispatch(id, "onSend", Capability::Messages, content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moth_api::Grants;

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

    #[test]
    fn runs_js_and_logs() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "hello",
            r#"moth.log("hi from " + "js"); let x = 2 + 2;"#,
            Grants::new(),
        ))
        .expect("loads and runs");
        assert_eq!(rt.loaded(), vec!["hello".to_string()]);
    }

    #[test]
    fn granted_capability_binding_is_present() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "with-ui",
            r#"if (typeof moth.toast !== "function") throw new Error("no toast");
               moth.toast("hello");"#,
            Grants::from_iter([Capability::Ui]),
        ))
        .expect("Ui granted → toast present");
    }

    #[test]
    fn ungranted_capability_binding_is_absent() {
        let mut rt = JsRuntime::new();
        let err = rt
            .load(plugin(
                "no-ui",
                r#"moth.toast("should not work");"#,
                Grants::new(),
            ))
            .expect_err("no Ui grant → toast absent → load fails");
        let RuntimeError::Load(id, msg) = err else {
            panic!("expected Load error");
        };
        assert_eq!(id, "no-ui");
        assert!(
            msg.contains("toast") || msg.to_lowercase().contains("not a function"),
            "error names the missing binding: {msg}"
        );
    }

    #[test]
    fn syntax_error_is_reported() {
        let mut rt = JsRuntime::new();
        assert!(rt
            .load(plugin("bad", "this is not valid ;; js %%%", Grants::new()))
            .is_err());
    }

    #[test]
    fn plugins_are_isolated() {
        // A global set by one plugin must not leak into another.
        let mut rt = JsRuntime::new();
        rt.load(plugin("a", "globalThis.secret = 42;", Grants::new()))
            .unwrap();
        rt.load(plugin(
            "b",
            r#"if (typeof globalThis.secret !== "undefined") throw new Error("leaked");"#,
            Grants::new(),
        ))
        .expect("b has a fresh global scope");
        assert_eq!(rt.loaded().len(), 2);
    }

    #[test]
    fn inbound_hook_rewrites_content() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "upper",
            "function onInbound(c) { return c.toUpperCase(); }",
            Grants::from_iter([Capability::Rewrite]),
        ))
        .unwrap();
        assert_eq!(
            rt.rewrite_inbound("upper", "hello"),
            Verdict::Replace("HELLO".into())
        );
    }

    #[test]
    fn hook_returning_false_drops() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "blocker",
            r#"function onInbound(c) { return c.includes("spam") ? false : undefined; }"#,
            Grants::from_iter([Capability::Rewrite]),
        ))
        .unwrap();
        assert_eq!(rt.rewrite_inbound("blocker", "buy spam now"), Verdict::Drop);
        assert_eq!(rt.rewrite_inbound("blocker", "hi there"), Verdict::Keep);
    }

    #[test]
    fn hook_not_called_without_capability() {
        // Plugin defines onInbound but lacks Rewrite → never dispatched.
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "ungranted",
            "function onInbound(c) { return c.toUpperCase(); }",
            Grants::new(),
        ))
        .unwrap();
        assert_eq!(rt.rewrite_inbound("ungranted", "hello"), Verdict::Keep);
    }

    #[test]
    fn missing_hook_and_thrown_hook_keep() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "nohook",
            "moth.log('no hooks here');",
            Grants::from_iter([Capability::Rewrite]),
        ))
        .unwrap();
        assert_eq!(rt.rewrite_inbound("nohook", "x"), Verdict::Keep);

        rt.load(plugin(
            "thrower",
            "function onInbound(c) { throw new Error('boom'); }",
            Grants::from_iter([Capability::Rewrite]),
        ))
        .unwrap();
        assert_eq!(rt.rewrite_inbound("thrower", "x"), Verdict::Keep);
    }

    #[test]
    fn on_send_uses_messages_capability() {
        let mut rt = JsRuntime::new();
        rt.load(plugin(
            "sender",
            r#"function onSend(c) { return c.replace(/badword/g, "****"); }"#,
            Grants::from_iter([Capability::Messages]),
        ))
        .unwrap();
        assert_eq!(
            rt.on_send("sender", "a badword here"),
            Verdict::Replace("a **** here".into())
        );
    }

    #[test]
    fn unload_removes_plugin() {
        let mut rt = JsRuntime::new();
        rt.load(plugin("x", "moth.log('x');", Grants::new()))
            .unwrap();
        rt.unload("x");
        assert!(rt.loaded().is_empty());
    }
}
