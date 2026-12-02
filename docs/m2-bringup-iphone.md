# M2 bring-up — iPhone only (no Mac, no jailbreak)

For bringing the bridge up with just an iPhone (tested target: iPhone 17 Pro Max,
iOS 27.0.1), sideloading with Feather + a distribution/developer cert, no
computer. Read `m2-bridge-bringup.md` for the general concepts; this file is the
constraints and the workflow that fit a jailed device. For the exact ordered
steps with the prebuilt dylibs, follow **`m2-ondevice-runbook.md`**.

## What a non-jailbroken iPhone allows — and forbids

There is **no public jailbreak** for A19 / iOS 27, so assume a fully jailed
device. That decides what Moth can and can't do at runtime:

| Can do (jailed) | Cannot do (jailed, no computer) |
| --- | --- |
| Load a **Feather-signed** dylib (your own code) | Modify **executable code** at runtime (W^X / code signing) |
| **Write data pointers** — the vtable-slot swap is a data write (like fishhook) | The in-memory **access-gate code patch** (it rewrites code) |
| **Read** process memory — scan the loaded image | Frida **Interceptor** inline hooks (need a one-time debugger attach) |
| Open **localhost sockets**; use the **Files app** for output | `frida-server` (needs jailbreak) |

The upshot: Moth's core interception (slot swap + running your signed
trampolines + reading frames) **is viable** jailed. Only runtime *code* patching
is out — which is why the access gate is handled statically (below), and why
discovery is done **read-only**.

## Step 1 — Build the dylib without a Mac

GitHub Actions' macOS runners are your build machine. CI builds `moth-loader`
for `aarch64-apple-ios` and uploads two artifacts (`.github/workflows/ci.yml`):

- `libmoth-dylib-<sha>` — the plain loader.
- `libmoth-recon-dylib-<sha>` — **recon** (`--features recon`): at launch, scans
  PhoenixFatClient read-only and starts the localhost log viewer.
- `libmoth-locate-dylib-<sha>` — **locate** (`--features locate`): recon + logs
  the two resolved bridge-slot addresses (still read-only, swaps nothing).
- `libmoth-bridge-dylib-<sha>` — **bridge** (`--features bridge`): recon + locate
  + the vtable swap (`install()`), tracing live frames.

Use them in that order (see `m2-ondevice-runbook.md`). The locate/bridge builds
are best-effort CI steps — the device-only glue is compiled on the macOS runner
but validated on-device.

On your phone: open the latest run on github.com → **Artifacts** → download the
artifact → the Files app unzips it to a `.dylib`.

## Step 2 — Inject and sign with Feather

Feather injects `.dylib`/`.deb` tweaks via ElleKit and signs **on-device** with
your cert. Import your Discord `.ipa`, add `libmoth.dylib` as an injected dylib,
and — importantly — turn on **"enable Files app support"** (sets
`UIFileSharingEnabled`) so the app's Documents folder becomes visible in the
Files app; that is your output channel in Step 4. Install.

## Step 3 — The access gate

The gate is two evaluator functions in `PhoenixFatClient` forced to return true.
On a jailed device you **cannot** patch that code at runtime, so:

- If Phoenix already opens for your account, **skip this** — the gate isn't
  stopping you.
- Otherwise it must be patched **before signing**: run `moth-patcher`
  (`--fatclient …`, pure Rust, runs on any machine incl. a Linux CI runner) on
  the extracted `PhoenixFatClient`, then let Feather sign the patched binary. The
  re-sign covers the patched bytes, so no runtime RWX is needed. (A CI job that
  takes your decrypted binary as an input is the no-Mac way to run it; keep that
  binary out of the repo.)

## Step 4 — Read output on-device

A jailed phone with no computer can't read os_log easily, so Moth captures into a
`RingLog` (`moth-bridge`) via `BufferSink` and exposes it one of two ways:

- **Files app** — write the ring to `Documents/moth-frames.log`; read it in Files
  (needs Step 2's Files support). Simplest.
- **localhost viewer** — the recon build runs a tiny HTTP server
  (`moth-logview`) serving the ring at **`http://127.0.0.1:8787`**; open it in
  Safari for an auto-refreshing live tail. This is wired now.
- **Files app** — alternatively, write the ring to `Documents/` and read it in
  Files (still a small addition).

## Step 5 — Discover the bridge slots (read-only)

This is the real M2 work, done **read-only** since you can't inline-hook:

- The recon build already does the first pass: at launch it scans
  `PhoenixFatClient`'s mapped `__TEXT` (reads only — allowed) and logs the
  segment map, linked dylibs, and every match of the access-gate prologue
  signature to the viewer. Open `http://127.0.0.1:8787` in Safari to read it.
  (On the real binary that prologue matches ~46 sites; the two gate evaluators
  are among them — a worked anchor for widening the scan toward the bridge.)
- Extend `moth-recon` with more `(label, pattern)` signatures to hunt the two
  guest/host vtables and dump candidate addresses + nearby bytes to the viewer.
- Frida-gadget (Script mode, `qjs` runtime, `code_signing: "required"`) can help
  *read/scan* too — `Module.enumerate..`, `Memory.scan`, reading vtable words —
  just not `Interceptor.attach`. Put its `.js` in the app's Documents (Script
  mode resolves a relative `path` there) and have it serve findings over a
  localhost socket.
- This is how `moth_bridge::ios::locate_slots` was derived, and it is now
  **implemented** — a structural `moth_sigscan::Pattern` (`moth-locate::BOX_SIG`)
  that yields exactly the two slots, validated against 357.0 and 358.0. The
  `locate` build runs it on-device and logs the addresses; you only need this
  discovery loop again if a future build stops matching (runbook "If a build
  moves"). The slot *ABIs* are still unverified — confirm them at Step 6.

## Step 6 — Intercept

With the slots known, `install()` swaps them (a **data-pointer write** — allowed)
to Moth's trampolines, which call the tested `moth_bridge::process` seam and run
the sink chain (`FrameLogger` + `BufferSink`). Launch, open your viewer, and
confirm both directions flow and the app stays fully functional. That's M2 done,
entirely on the phone.

## Safety

- If `locate_slots()` returns `Err`, `install()` must leave the originals in
  place so Discord still runs (plugins-off safe mode).
- A panicking sink already degrades to pass-through.
- Keep your cert and any decrypted binaries off the repo and out of CI logs.
