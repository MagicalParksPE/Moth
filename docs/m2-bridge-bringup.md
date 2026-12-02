# M2 — bridge bring-up (on-device)

> No Mac? See **`m2-bringup-iphone.md`** for the iPhone-only workflow and the
> jailed-device constraints. This file covers the general concepts.

Goal: see the guest↔host frames live, then intercept them. Everything below
runs on your Mac and a device with the Moth-patched app; it cannot be done in
cloud/CI. The decision logic (`moth_bridge::process` + the sink chain) is already
tested on the host — this step only wires the real vtable slots to it.

## 0. Build the glue

```sh
cargo build -p moth-loader --release --target aarch64-apple-ios --features moth-bridge/ios-bridge
```

The `ios-bridge` feature is off by default so host CI never tries to compile this
device-only code. Expect to iterate on `crates/moth-bridge/src/ios.rs` here —
treat its ABIs and `Answer` layout as unverified until you confirm them below.

## 1. Find the two slots

The guest and host share `PhoenixFatClient` and call each other through two
function-pointer slots: a `dispatch` slot (host→guest) and a `call` slot
(guest→host). Find their addresses in the running process.

Frida is the quickest way to watch the bridge first:

```js
// frida -U -f com.hammerandchisel.discord -l bridge.js --no-pause
const base = Module.getBaseAddress('PhoenixFatClient');
// Hook candidate call sites and dump the first frames both ways to learn the
// shape (a frame beginning with 00 00 00 00 is a UI-op batch; else a host call).
// Start from the exported/registered entry points, then walk to the vtable that
// holds the dispatch/call pointers.
```

With lldb (device attached, or on a jailbroken device):

```
(lldb) image list PhoenixFatClient      # base address
(lldb) # break where the guest is constructed; inspect the two vtables;
(lldb) # the slot you want is the writable word holding the dispatch/call fn ptr
```

Record, for each slot, a **signature** (a `moth_sigscan::Pattern` over the image
that uniquely yields the vtable, so you compute the slot address at runtime) —
not a fixed offset. Offsets move every build; signatures are the resilient path
(`AGENTS.md`).

## 2. Confirm the ABIs

Before swapping anything, confirm against the disassembly:

- `DispatchFn(data, bytes, len, out)` — argument order/types, and what `out` is.
- `CallFn(data, bytes, len) -> Answer` — and the `Answer` struct layout. On
  arm64 a struct return comes back via `x8`; verify `cap`/`ptr`/`len` ordering
  and sizes. Fix `crates/moth-bridge/src/ios.rs` to match.

## 3. Fill `locate_slots` and swap

Implement `locate_slots()` to return the two writable slot addresses (via your
signatures). `install()` then saves the originals and writes the Moth
trampolines in. Call `install()` from the loader's constructor **before the
guest initialises** so you see the first frame.

## 4. Validate with the frame logger

`install()` installs `FrameLogger` by default. Launch the app and watch the log:
you should see a line per frame with direction, kind (UI-op batch vs host call)
and a hex preview. Confirm:

- both directions appear,
- UI-op batches are classified (four leading zero bytes), and
- forwarding to the saved original leaves the app fully functional (nothing
  dropped or corrupted).

That is M2 done: frames are observed and pass through cleanly. M4 is then just
installing a sink that returns `Replace`/`Drop` for a chosen frame.

## Safety / recovery

- Keep a plugins-off safe mode: if `install()` returns `Err`, log and leave the
  originals in place so the app still runs.
- A sink that panics is already isolated (the frame passes unmodified), so a bad
  experiment degrades to pass-through rather than a crash.
