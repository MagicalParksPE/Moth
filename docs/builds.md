# Phoenix builds

## Canonical clean base

- **358.0** — `CFBundleVersion` **125070**, `com.hammerandchisel.discord`, arm64,
  min iOS 18. `PhoenixFatClient.framework` + `hermesvm.framework` present; **no
  mod leftovers** (clean). `__TEXT` size 0x5464000; 114 load commands; 94 linked
  dylibs. Use this for diffs and on-device bring-up.

## Current build — 358.0 / 126234 (covered)

A later **358.0** with `CFBundleVersion` **126234** (TestFlight) — a different
binary behind the same marketing string as the 125070 base. Decrypted
(`LC_ENCRYPTION_INFO_64` cryptid 0), arm64, min iOS 16.0, 114 load commands, 94
linked dylibs; `__TEXT` vmsize 0x54e8000 (was 0x5464000), `__DATA_CONST` @
0x54e8000.

Codegen moved enough that the old single-routine boxing signature (`BOX_SIG`)
no longer matches: the routine that built both bridge vtables inline was
refactored, and the boxed objects grew (host `0x18`→`0x20`, guest `0x18`→`0x28`).
`moth-locate` was re-anchored structurally (see below) and now locates all three
builds. On 126234:

| vtable | address | slot | target |
| --- | --- | --- | --- |
| host  | `0x594a808` | call `+0x18`     | `0x48bdd80` |
| guest | `0x594de68` | dispatch `+0x20` | `0x48ba32c` |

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
- **Structural** location is far more durable, but a single instruction-run
  signature is not structural enough: the `BOX_SIG` boxing routine that worked
  on 357/125070 was refactored on 126234 (no one routine builds both vtables
  anymore), so it stopped matching. `moth-locate` now anchors on two
  build-stable facts instead:
  1. **Host** via a unique forwarding thunk it points to —
     `ldr x4,[x0,#0x10]; ldr x0,[x0]; br x4` — which occurs exactly once in
     `__TEXT` on every build; the sole `__DATA_CONST` pointer to it sits at
     `host_vtable + 0x20`.
  2. **Guest** via co-reference: the bridge-install routine loads the host
     vtable into `x1` and the guest vtable into `x8`, so the `adrp x8; add x8`
     near a host-vtable reference points at the guest. Confirmed by the Rust
     trait-object shape (align `0x8`, code `drop`, code `dispatch@0x20`); the
     *size* sentinel is not checked because it grows between builds.
  Validated against 357.0/124398, 358.0/125070 and 358.0/126234. The same
  algorithm runs on the file image (patcher/tests) and the live mapped image
  on-device, behind a small address-translation adapter.
- Always verify bytes before any static patch.

## Access gate vs. staff unlock (don't conflate)

- The **access gate** (whether Phoenix opens for a non-test-group account) was,
  on 357, two evaluator functions patched to return true. Its 358 location is
  **not yet known** here (no patched-358 reference to diff against), and on a
  jailed device it must be patched statically before signing anyway.
- The **staff-settings unlock** (showing the Staff page) is a *different*,
  runtime mechanism (setting a client-side `flag_override` bit during a gateway
  reducer) — not an access-gate patch. Keep the two separate in any design.
