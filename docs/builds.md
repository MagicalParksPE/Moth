# Phoenix builds

## Canonical clean base

- **358.0** — `CFBundleVersion` **125070**, `com.hammerandchisel.discord`, arm64,
  min iOS 18. `PhoenixFatClient.framework` + `hermesvm.framework` present; **no
  mod leftovers** (clean). `__TEXT` size 0x5464000; 114 load commands; 94 linked
  dylibs. Use this for diffs and on-device bring-up.

## Newer build seen — 358.0 / 126234 (not yet covered)

A later **358.0** with `CFBundleVersion` **126234** (TestFlight) — a newer binary
behind the same `358.0` marketing string as the 125070 clean base. Decrypted
(`LC_ENCRYPTION_INFO_64` **cryptid 0**), arm64, min iOS **16.0**, 114 load
commands, 94 linked dylibs. Segment layout shifted vs 125070:

- `__TEXT` vmsize **0x54e8000** (was 0x5464000)
- `__DATA_CONST` @ 0x54e8000 (0x4fc000), `__DATA` @ 0x59e4000, `__RODATA` @
  0x5a94000, `__LINKEDIT` @ 0x6038000.

**Our boxing locator does not match this build as-is.** `moth-locate::locate`
reports *boxing signature matched 0 times* on 126234 (vs exactly once on 357.0
and 358.0/125070). The routine is **not gone**: the distinctive structural core
of `BOX_SIG` —

```
00 03 80 52  ?? ?? ?? ??  e0 01 00 b4  e0 83 c0 3c  00 00 80 3d  e8 0f 40 f9  08 08 00 f9
```

— is still present (**4 candidate sites**: 0xe42ff8, 0xee2164, 0x1dee5fc,
0x1df9778), but the bytes `BOX_SIG` anchors on *around* that core (its head and
tail) changed, so the full pattern no longer resolves. Covering 126234 means
re-anchoring the signature for this build (disassemble the candidate sites, find
the one that publishes the vtable, rebuild the pattern around the new
surroundings) — exactly the "re-derive per build" discipline below. Not yet
done; on-device bring-up (M2–M6) runs on the **125070** base, which still
locates cleanly, so this does not block current work.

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
