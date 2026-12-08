# Moth roadmap

Ordering front-loads the two things that de-risk everything: a reliable
injection, and a reliable read of the bridge. Nothing above the bridge is built
until frames are observed on-device.

| Milestone | Goal | Exit criteria | Status |
| --- | --- | --- | --- |
| M0 | Tooling & clean base | Discord launches from a re-signed IPA you built; workspace + CI green | scaffold done |
| M1 | Injection | Loader's constructor runs inside Discord on-device | patcher core done + tested; on-device pending |
| M2 | See the bridge | UI-op batches + host calls decoded live both ways | locator wired (recon/locate/bridge CI dylibs + staged runbook); on-device swap pending |
| M3 | Host map | Resolve events/methods by name on the running build | `moth-host` table ready; discovery pending |
| M4 | First real effect | A visible, reversible change driven through a sink | `moth-bridge` sink chain ready |
| M5 | Native settings UI | Moth settings render as native UI, no JS injection | tint + read-only surface + live toggle (hijack) done; native section in recon — see `settings-ui.md` |
| M6 | Plugin runtime + API | A sandboxed plugin toggled in settings changes behaviour; grants enforced | done — QuickJS runtime applies rewrites on-device |
| M7 | Themes, catalog, delivery | Patch, install, add plugin/theme, recover from a bad build | delivery (IPA), disk plugins, SDK, themes, catalog backend done |

Cross-cutting from day one: **resilience** (signature scanning, startup
number-discovery, a plugins-off safe mode, a clear "newer build than Moth
supports" message) and **plugin API design** (the typed interface + manifest,
validated by the first first-party plugins at M6).

## Verify on-device before relying on it

- Exact bridge frame wire format (decode live at M2).
- The 3-byte `main.jsbundle` patch's role (the two 7-byte `PhoenixFatClient`
  sites are confirmed to be the access gate).
- Signature-scan stability per build (offsets change; `moth-sigscan` locator is
  the resilient path — the current gate locator uses per-build verified offsets).
- Swift name-table presence/parse for host-number discovery.
- Sideload re-sign accepts the patched bundle; weak dylib loads on a jailed device.
- Network/gateway interception reachable via bridge frames (corroborated by two
  Phoenix-native mods).
