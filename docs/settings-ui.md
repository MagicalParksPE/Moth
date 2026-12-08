# Native Moth settings section — recon & plan

Moth's backends (plugin toggle, theme selection, plugin catalog) work, but each
is headless: driven today by hijacking an existing Settings toggle, by disk
layout, and by boot-time logging. The last big feature is a **native Moth
settings section** — our own rows and sub-screen, drawn into Discord's Settings
with no JavaScript injection, the way the reference mods present theirs.

The hard part is not drawing. `moth-ui` already encodes faithful UI-op batches
(`CreateNode`/`SetNode`/`NodeList`), and `SettingsLabelSink` proves we can
mutate a real row's text on the wire. The hard part is **interactivity**: a row
we inject has no host-side (JavaScript) tap handler, so a tap on it normally
does nothing. We need to know how a tap is reported before we can react to one.

## Recon verdict: a tap does not name the node on the wire

UI-op batches that *build* the view tree travel guest→host; user input travels
the other way, **host→guest** (`Direction::HostToGuest`). The `ViewEventProbe`
recon captured that inbound channel. The make-or-break question was:

> Does a tap event name the node that was hit?

**Answer: no.** Across a full capture, no inbound event referenced a settings
row's node id (checked against the labelled rows `UiProbe` logged). What the
host→guest channel actually carries is **layout measurements** (events keyed by
the `width`/`height` props, the host reporting measured sizes), **gesture
geometry** (coordinate/scalar streams with no node attached), and **system +
gateway data** (`READY`, permissions, audio). Press resolution and hit-testing
happen entirely in the host's own (JS/Hermes) layer; the guest never hears
"row N was tapped." So an injected row cannot be recognised by watching the
wire for its id — that signal does not exist.

## The mechanism that works: UIKit, keyed on identifiers

Studying how a Phoenix-native mod does it on iOS (for the *approach* only —
Moth is clean-room and copies no third-party code) shows the press is caught
*below* Phoenix, in Objective-C:

1. **Tag the view.** An injected or relabelled view is given a namespaced
   `accessibilityIdentifier`, e.g. `moth.toggle.plugins`.
2. **Observe taps in UIKit.** A `UITapGestureRecognizer` on the key window
   (non-cancelling, delegate allows simultaneous recognition, so it never
   steals a tap) fires on every touch. Its handler hit-tests the point, walks
   up the view hierarchy reading each view's `accessibilityIdentifier`, and on
   a `moth.*` match dispatches that identifier to a Moth action.

The identifier string is the glue between "the view Moth drew via the wire" and
"the tap Moth caught via UIKit." No node-press event is needed.

## Architecture

- **`moth-tap`** (pure Rust, host-tested) — the clean-room core: the `moth.*`
  identifier scheme, a `classify()` into a `TapTarget`, and a `Registry`
  mapping an exact identifier to a handler closure, with a `press()` that fires
  it. All the decision logic lives here, exercised with no device.
- **`moth-bridge::uikit`** (device-only, `uikit` feature, pulls `objc2`) — the
  thin Objective-C layer: defines the gesture observer class, installs the
  recogniser on the key window (retried on the main queue until the window
  exists), reads the hit view's identifier chain, and (later) routes a match
  through the `Registry`.

## Status & plan

- **Step 1 (this change) — foundation + UIKit-layer recon.** The `moth-tap`
  registry lands host-tested; `uikit` installs the observer and *logs* the
  identifier chain of whatever is tapped (`uikit tap: moth=… chain=[…]`). This
  de-risks the gesture install on-device and reveals Discord's own settings-row
  identifier scheme — so we can pick a relabel anchor and confirm the property
  key that carries `accessibilityIdentifier` over the wire.
  - *On-device:* run the `libmoth-plugins-uikit.dylib` artifact, open Settings,
    tap a few rows, and read the `uikit tap:` lines.
- **Step 2 (this change) — tag + route.** On-device recon confirmed Discord
  tags its rows with clean `accessibilityIdentifier`s (`settings.row.account`,
  `settings.appearance.theme:N`, …) but sets them host-side — they don't appear
  verbatim on the wire. The wire *does* carry node string-ids on **key 9**
  (`main-app`, `main-screen`), the strong candidate for the property the host
  reflects into `accessibilityIdentifier`.
  - **Key 9 = `accessibilityId` is confirmed** by decoding the build's
    property-name table (see `phoenix-properties.md`) — key 9 is literally
    named `accessibilityId`, the source the host reflects into
    `accessibilityIdentifier`.
  - `IdentifierStamp` (a wire sink) rewrites **key 9** on the tappable *row*
    node — found by its `accessibilityLabel` (key 11) — to `moth.open`. (The
    first attempt tagged the inner value node by its `text`, key 499, which the
    row's own id shadows during the observer's hit-walk; tagging the row fixes
    it.) `SettingsLabelSink` still relabels the row's visible text to "Moth".
  - The `moth-tap::Registry` is wired into the observer: a `moth.*` match calls
    `press()` and logs the outcome (`action=fired`); `moth.open` runs a
    provisional action (flip the plugin switch) so a routed tap has a visible
    effect.
  - *On-device:* run `libmoth-plugins-uikit.dylib`, open Settings, tap the
    relabelled "Moth" (Account Standing) row. Expect `uikit tap:
    moth=moth.open action=fired …`.
- **Step 3+ — the section.** Present a Moth sheet / sub-screen whose rows are
  tagged `moth.*` and wired to the plugin toggle, theme picker, and catalog
  install.
