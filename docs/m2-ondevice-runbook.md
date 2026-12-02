# M2 — on-device bring-up runbook (iPhone, no Mac)

The exact, ordered steps to take Moth from *injected* to *intercepting the
guest↔host bridge*, entirely on a jailed iPhone. Tested target: iPhone 17 Pro
Max, iOS 27.0.1, Discord **358.0 / build 125070** (the clean base — see
`builds.md`), sideloaded with Feather + a Distribution cert.

This is the **runbook**. For the *why*, read `m2-bringup-iphone.md` (jailed-device
constraints) and `m2-bridge-bringup.md` (bridge concepts). Nothing here needs a
computer.

## What you'll flash — three builds, three stages

CI builds all three on its macOS runner and attaches them to each run
(github.com → the commit's CI run → **Artifacts**). Each unzips in the Files app
to a single `libmoth.dylib`. Use them in order; each is a superset of the one
before.

| Artifact | Feature | Does | Risk |
| --- | --- | --- | --- |
| `libmoth-recon-dylib-<sha>` | `recon` | scans the image, starts the viewer | read-only |
| `libmoth-locate-dylib-<sha>` | `locate` | + logs the two resolved bridge-slot addresses | read-only |
| `libmoth-bridge-dylib-<sha>` | `bridge` | + swaps the slots (`install()`) and traces live frames | **swaps pointers — can crash Discord** |

The locate/bridge builds are best-effort CI steps (device-only code, compiled on
the runner but validated here on the phone). If an artifact is missing from a
run, the reason is in that step's job log.

## Before you start (once)

1. Patch + sign the 358.0 IPA and confirm Discord launches for your account —
   that's M1. (If Phoenix opens, the access gate isn't blocking you; if it
   isn't, see `m2-bringup-iphone.md` §3.)
2. In Feather, enable **"Files app support"** on the Discord app, so its
   Documents folder is reachable and the injected dylib takes.
3. Know how to **recover**: if a build crashes Discord on launch, reinstall
   without the injected dylib (or roll back to the previous build). Only the
   `bridge` build can cause this.

## Stage A — viewer + recon (`libmoth-recon-dylib`)

Goal: prove the output channel and the read-only scan work before touching the
bridge.

1. Inject the recon `libmoth.dylib` with Feather, sign, install, launch.
2. In Safari open **`http://127.0.0.1:8787`** (the page auto-refreshes every 2s).
   Expect, in order:
   - `moth-loader: boot`
   - a `recon:` segment map for `PhoenixFatClient` — one line per segment
     (`__TEXT`, `__DATA`, …) — and a `gate-prologue:` hit count. On **358.0** the
     gate-prologue signature is **357-only**, so `0 hits` here is *correct*, not
     a failure (see `builds.md`).
   - `viewer: open http://127.0.0.1:8787 in Safari`

If the page won't load: the server lives in-process, so keep Discord
foregrounded; if it still fails, injection didn't take (recheck Files-app
support). Fix this before continuing — every later stage reads this same viewer.

## Stage B — locate the slots, read-only (`libmoth-locate-dylib`)

Goal: confirm the structural locator resolves the live image on your build
*without swapping anything*. This is the on-device check of `moth-locate`
(validated in CI against 357.0 and 358.0).

1. Swap in the locate build, re-sign, launch, reopen the viewer.
2. Find the one `locate:` line:
   - `locate: dispatch_slot=0x… call_slot=0x… (compare to static analysis)` → **pass**.
   - `locate: failed: … (no swap attempted)` → **stop**: the signature didn't
     match uniquely on this build (nothing was swapped). See "If a build moves".
3. Cross-check (optional, worth it). The slots sit at `guest_vtable + 0x20`
   (dispatch) and `host_vtable + 0x18` (call). On **358.0 / 125070** the static
   vtables are `guest=0x58866c8`, `host=0x5883e70`, so the static slot VAs are
   `0x58866e8` and `0x5883e88`. The logged addresses are slid by the runtime
   load base, but their **difference is base-independent**:

   > `dispatch_slot − call_slot` must equal **`0x2860`** on 358.0.

   If it does, the locator found the right two slots. (The recon segment dump
   shows the *static* `__TEXT` vmaddr, not the runtime base, so compare the
   delta rather than the absolute addresses.)

Still read-only here — iterate freely.

## Stage C — swap and intercept (`libmoth-bridge-dylib`)

Goal: route real frames through Moth. `install()` writes two function pointers
into the live vtables (a **data write** — allowed jailed) pointing them at
Moth's trampolines, which call the host-tested `process` seam and sink chain.

> **Risk.** The trampoline ABIs (`DispatchFn`, `CallFn`, and the `Answer` struct
> returned via `x8`) are a best guess until confirmed on-device. A wrong ABI
> usually crashes Discord at the first frame. Keep the Stage A/B builds ready to
> roll back to.

1. Swap in the bridge build, re-sign, launch, reopen the viewer.
2. Expect, in order:
   - `bridge: installing vtable swap (install)…`
   - `bridge: slots swapped — frames below are live`
     (if instead you see `install failed, originals intact: …`, locate returned
     `Err` and nothing was swapped — treat it as a Stage B failure)
   - then a stream of `GuestToHost` / `HostToGuest` lines, each with a `kind`
     and a hex preview — **those are live bridge frames**.
3. Confirm M2's exit criteria:
   - both directions appear;
   - UI-op batches (four leading zero bytes) are tagged distinctly from host
     calls;
   - Discord stays fully usable — scroll, send, navigate — with nothing dropped
     or corrupted in pass-through.

If it crashes or the UI corrupts, that's an **ABI mismatch**, not a locator
problem (Stage B already proved the addresses). Confirm
`DispatchFn`/`CallFn`/`Answer` against the disassembly per `m2-bridge-bringup.md`
§2, adjust `crates/moth-bridge/src/ios.rs`, and re-flash. A Frida **gadget** in
Script/`qjs` mode can *read/scan* to help confirm the shapes — it can't
inline-hook jailed (see `m2-bringup-iphone.md` §5).

That is **M2 done**: frames observed both ways, app intact. M4 (a first real
effect) is then only installing a sink that returns `Replace`/`Drop` for a
chosen frame — the chain already supports it.

## If a build moves (locate fails on a new Discord)

Signatures are resilient, not eternal. When `locate: failed` on a new build:

1. Pull the new `PhoenixFatClient` and re-run `moth-locate`'s `real_binaries`
   test with `MOTH_PHOENIX_FATCLIENT*` set, to see whether `BOX_SIG` still
   matches uniquely.
2. If not, diff the new build against the last good one and adjust `BOX_SIG`'s
   wildcards (immediates stay wildcarded; keep the invariant instructions).
   Re-validate against **both** the new and old build before shipping — never
   bake in an offset (`AGENTS.md`).

## Safety recap

- `recon`/`locate` builds never write to the process — use them freely.
- `install()` swaps only after a successful, unique locate; on `Err` it leaves
  the originals in place (plugins-off safe mode).
- A panicking sink degrades to pass-through, not a crash.
- Recovery from a bad `bridge` build = remove the injected dylib / reinstall the
  recon build. Keep your cert and any decrypted binaries off the repo.
