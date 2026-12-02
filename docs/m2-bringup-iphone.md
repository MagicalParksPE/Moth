# M2 bring-up — iPhone only (no Mac, no jailbreak)

For bringing the bridge up with just an iPhone (tested target: iPhone 17 Pro Max,
iOS 27.0.1), sideloading with Feather + a distribution/developer cert, no
computer. Read `m2-bridge-bringup.md` for the general concepts; this file is the
constraints and the workflow that fit a jailed device.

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

GitHub Actions' macOS runners are your build machine. CI already builds
`moth-loader` for `aarch64-apple-ios` and now **uploads `libmoth.dylib` as an
artifact** (`.github/workflows/ci.yml`). On your phone: open the latest green run
on github.com → **Artifacts** → download `libmoth-dylib-<sha>` → the Files app
unzips it. Even today's near-empty loader is worth injecting once to prove your
Feather sign/inject pipeline end-to-end before the real logic lands.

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
- **localhost viewer** — a tiny HTTP server in the loader serving the ring at
  `http://127.0.0.1:8787`, opened in Safari. Nicer for a live tail.

Both are small additions on top of the existing `RingLog`/`BufferSink` (not wired
into the loader yet — the next build step).

## Step 5 — Discover the bridge slots (read-only)

This is the real M2 work, done **read-only** since you can't inline-hook:

- Have the loader scan the loaded `PhoenixFatClient` image (reads only — allowed)
  for the two guest/host vtables and dump candidate addresses + nearby bytes to
  the RingLog/viewer.
- Frida-gadget (Script mode, `qjs` runtime, `code_signing: "required"`) can help
  *read/scan* too — `Module.enumerate..`, `Memory.scan`, reading vtable words —
  just not `Interceptor.attach`. Put its `.js` in the app's Documents (Script
  mode resolves a relative `path` there) and have it serve findings over a
  localhost socket.
- From the dumps, derive a `moth_sigscan::Pattern` that yields exactly the two
  slots, and the slot ABIs. Fill `moth_bridge::ios::locate_slots`.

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
