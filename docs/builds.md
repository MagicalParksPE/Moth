# Phoenix builds

## Canonical clean base

- **358.0** — `CFBundleVersion` **125070**, `com.hammerandchisel.discord`, arm64,
  min iOS 18. `PhoenixFatClient.framework` + `hermesvm.framework` present; **no
  mod leftovers** (clean). `__TEXT` size 0x5464000; 114 load commands; 94 linked
  dylibs. Use this for diffs and on-device bring-up.

## Previously analysed

- **357.0** — `CFBundleVersion` 124398 (short version string `357.0_1.12.2`).
  Carried a leftover `UnboundResources.bundle` from a community-decrypted build;
  **superseded** by 358.0 as the base.

## Build-churn findings (why locators must be structural)

Validated by scanning both the 357.0 and 358.0 `PhoenixFatClient` binaries:

- The 357 access-gate evaluator prologue `08 9d 90 52 08 00 08 8b` gets **0
  matches on 358.0**. A signature with a baked-in immediate does **not** survive
  a build — don't rely on it cross-build. The 357 offsets (0x1bc4c94 /
  0x1bc4ce4) point at unrelated code on 358; `moth-patcher` verifies the stock
  prologue before writing, so its `KnownOffsets(124398)` **refuses safely** on
  358 rather than mis-patching.
- **Structural** location is far more durable. The guest/host "boxing" code
  shapes (where the guest publishes its vtable and wraps the host callbacks) are
  present on **both** 357 and 358, so the guest and host vtables stay locatable.
  The host→guest call site that reveals the `dispatch` slot offset shifted
  between the two builds and needs a 358-specific signature.
- Durable approach for Moth's locators: anchor on build-stable *structure*, then
  **decode immediates at runtime** (read the dispatch offset from the call
  site's `ldr` immediate; read host method/event/field numbers from Phoenix's
  Swift `[String: Int]` name tables in writable data). Re-derive per build, and
  always verify bytes before any static patch.

## Access gate vs. staff unlock (don't conflate)

- The **access gate** (whether Phoenix opens for a non-test-group account) was,
  on 357, two evaluator functions patched to return true. Its 358 location is
  **not yet known** here (no patched-358 reference to diff against), and on a
  jailed device it must be patched statically before signing anyway.
- The **staff-settings unlock** (showing the Staff page) is a *different*,
  runtime mechanism (setting a client-side `flag_override` bit during a gateway
  reducer) — not an access-gate patch. Keep the two separate in any design.
