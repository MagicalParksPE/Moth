# Moth architecture (summary)

The authoritative design doc lives in Claude Docs; this is the in-repo summary.

## Phoenix, verified

- Main `Discord` executable (~30 MB): launcher/shell. References `libdiscore`
  (Rust core) and `dlopen`s `PhoenixFatClient` at runtime. Statically links RN
  New Architecture C++ (Fabric/TurboModules/JSI) + Hermes.
- `PhoenixFatClient.framework` (~98 MB): the client framework — Rust + Hermes +
  `react_common` FFI. dlopen'd at launch.
- `main.jsbundle` (~47 MB): **Hermes bytecode (v98)** — the RN renderer, not the
  app logic.
- Guest (Rust on iOS / WASM on Android) ⇄ Host (native + RN/Hermes renderer),
  over a serialized typed bridge: two vtable slots in `PhoenixFatClient`
  (`dispatch` host→guest, `call` guest→host). A frame beginning with four zero
  bytes is a UI-op batch; otherwise a host call.

## Moth, by layer

```
moth-loader   libmoth.dylib; weak-linked by moth-patcher; constructor boots core
moth-sigscan  locate vtable slots / gate sites by signature (not fixed offsets)
moth-bridge   swap the two slots; run every frame through the sink chain
moth-host     discover per-build call/event/field/module numbers at startup
moth-api      capability-scoped plugin surface (grants + hook points)
moth-runtime  QuickJS host for TypeScript plugins; enforces grants; isolated
moth-ui       emit UI-op batches to draw native settings/plugin UI
moth-themes   colour/font token overrides applied via a bridge sink
moth-settings in-client plugin/theme manager (drawn with moth-ui)
moth-wire     shared typed frame envelopes
```

## Decisions (locked 2026-12-01)

- Core language: **Rust**.
- Plugin runtime: **QuickJS**; plugin language **TypeScript → JavaScript**.
- Plugin API: **independently designed, typed, capability-scoped**; plugins
  isolated with explicit grants, no direct access to Moth internals.
- C++ ruled out. A **WebAssembly** runtime (Rust/other compiled plugins) is
  deferred as a later expansion behind the same capability API.

## The access gate

Phoenix is gated to Discord's test group by two evaluator functions in
`PhoenixFatClient`. Forcing each to return `true` (`mov w0,#1; ret`) opens it.
Moth prefers to apply this **in memory at launch** (no static binary edit) so
jailed and jailbroken installs share one path; the patcher also supports a
static edit for build bring-up. Locate the two sites by signature per build; the
current locator uses offsets verified against build 124398.
