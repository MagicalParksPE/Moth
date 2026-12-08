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

## What a tap looks like

UI-op batches that *build* the view tree travel guest→host. User input travels
the other way: **host→guest** (`Direction::HostToGuest`), as a host-call frame
with a 20-byte header and no channel opcode. No existing sink watches that
direction — every probe so far is guest→host (UI batches, or REST `0x2b`).

The make-or-break question for an injected interactive row:

> Does a tap event name the node that was hit?

If it carries the tapped node's id, we can inject a row with a known id, watch
host→guest for that id, and run our action (toggle / open catalog / pick theme)
on a match — the same watch-and-react shape that drove the toggle hijack, with
no JS handler. If it does not, we fall back to repurposing an existing
navigable row's handler (relabel it "Moth", then replace its detail screen).

## The two recon probes (this step)

Both are observe-only and host-tested.

- **`ViewEventProbe`** (`moth-bridge`) — logs *small* host→guest frames (a
  gesture event is a few bytes; bulk gateway data is large, and is filtered out
  by a payload-size gate) as hex + printable ASCII, plus every little-endian
  `u32` in a plausible node-id range, scanned at each byte offset (the host
  header's 12 "reserved" bytes are a candidate home for the id). Budget-bounded.

- **`UiProbe`** — now logs each `NodeList` with the id of the node that
  immediately precedes it (`owner=#<id>`). `NodeList` carries no owner on the
  wire; attachment is positional, so this tests the "children attach to the
  previous node" hypothesis and names the container a Moth row would splice
  into.

## Reading an on-device capture

1. Open **Settings** (so `UiProbe` logs the settings tree: the scroll/list
   container, its `owner=#…` child list, and a row template) — then tap a few
   known rows and watch the `view-event` lines.
2. In the `view-event` lines, cross-reference the candidate ids against the
   node ids `UiProbe` logged for the rows you tapped. A match on the tapped
   row's id is the green light for id-based injection; a stable id that is
   *not* a tree node (e.g. a gesture-recogniser handle) steers us to the
   repurpose-existing-row fallback.
3. From the settings container's `owner=#…` id and its child-id list, we learn
   where to splice a Moth row and in what order.

The design of the injected section (id-based vs. repurpose) is decided by what
this capture shows.
