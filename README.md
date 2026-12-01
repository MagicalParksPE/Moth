# Moth

A native client modification for **Discord Phoenix** on iOS.

Moth sits on the Phoenix guest↔host bridge, runs sandboxed **TypeScript (via
QuickJS)** plugins behind a typed, capability-scoped API, and themes the native
UI by rewriting the UI-op batches Discord's own renderer draws. It is an
**independent, clean-room** project.

> **Status:** pre-alpha scaffold. The injection/patch core (M1) is implemented
> and tested; everything above the bridge is milestone-staged (see
> [`docs/roadmap.md`](docs/roadmap.md)). Phoenix is a fast-moving alpha — expect
> per-build bring-up.

## How Phoenix actually works (and why Moth is built this way)

Phoenix is **not** a Rust-UI client. On iOS it is a split:

- a **Rust client core** (Discord's `libdiscore` + the `PhoenixFatClient`
  framework) — the brain: state, gateway, API, app logic; and
- a **React Native (New Architecture) + Hermes renderer** — the host that turns
  **UI-op batches** from the core into native views and sends events back.

The two talk over a **serialized, typed bridge** exposed as two vtable slots in
`PhoenixFatClient` (`dispatch` host→guest, `call` guest→host). Because *all*
events, UI and network cross this bridge, it is the one place Moth attaches.
This is why the older React-Native mods' JS-module hooking does not port here —
the logic lives in the Rust/WASM guest, not in reachable JS.

Full write-up: the design doc (kept in Claude Docs) and
[`docs/architecture.md`](docs/architecture.md).

## Workspace layout

| Crate | Role |
| --- | --- |
| `moth-wire` | Typed bridge-frame envelopes; UI-op-batch vs host-call classification. |
| `moth-macho` | Thin arm64 Mach-O reading + weak `LC_LOAD_DYLIB` injection. |
| `moth-sigscan` | Wildcard byte-pattern scanning (patch-time and runtime). |
| `moth-loader` | Builds as `libmoth.dylib`; constructor boots the runtime. |
| `moth-bridge` | vtable swap + the sink chain (Pass/Replace/Drop) — the core. |
| `moth-host` | Startup discovery of per-build host call/event/field numbers. |
| `moth-api` | Capability-scoped plugin API surface (grants + hook points). |
| `moth-runtime` | Sandboxed QuickJS plugin host; grant enforcement. |
| `moth-ui` | UI-op codec to draw native settings/plugin UI. |
| `moth-themes` | Colour/font token model applied via a bridge sink. |
| `moth-settings` | In-client settings = plugin/theme manager. |
| `tools/moth-patcher` | CLI: inject the loader + open the Phoenix access gate. |

## Building

The host tools (patcher) and all unit tests build on any platform:

```sh
cargo build
cargo test            # self-contained; needs no Discord binaries
```

The iOS pieces build on macOS for the device target:

```sh
rustup target add aarch64-apple-ios
cargo build -p moth-loader --release --target aarch64-apple-ios
```

### Patching an app (M1)

Operate on an **extracted, decrypted** `Discord.app` (never a store binary):

```sh
cargo run -p moth-patcher -- --app /path/to/Payload/Discord.app --dry-run
```

Drop `--dry-run` to write patched binaries (`.patched` suffix by default, or
`--in-place`). v0 does the two binary transforms only; copying in `libmoth.dylib`,
the plugin manifest, re-signing and re-zipping to `.ipa` are later steps the tool
prints as a checklist.

### Validating the patcher against real binaries

The byte-exact validation is gated behind env vars so the normal suite stays
self-contained:

```sh
MOTH_PHOENIX_EXEC=.../Discord \
MOTH_PHOENIX_FATCLIENT=.../PhoenixFatClient \
MOTH_SUNBIRD_FATCLIENT=.../patched/PhoenixFatClient \
  cargo test -p moth-patcher -- --ignored --nocapture
```

## Clean-room & licensing

Moth is independent. Existing projects (Sunbird, Astral, the Vendetta family)
were read **for understanding of mechanisms only**; no third-party source is
vendored here. Mechanisms and binary facts are not copyrightable; their code is.
A licence has **not** been chosen yet — see [`LICENSE.md`](LICENSE.md) before any
public release.

## Note

This modifies Discord's client and runs against Discord's Terms of Service; it
depends on decrypted IPAs. Those are your decisions — flagged here, not advice.
Keep account data, IPAs and decrypted binaries out of the repository
(see [`AGENTS.md`](AGENTS.md)).
