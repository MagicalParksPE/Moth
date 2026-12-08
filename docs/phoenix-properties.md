# Phoenix UI property keys

Phoenix UI-op batches address view properties by a numeric **key** (e.g. key
499 for visible text). The names behind those numbers live in a table inside
`PhoenixFatClient`: a contiguous array of 16-byte Swift `String` descriptors
where the **array index is the property number**. Decoding it turns Moth's
reverse-engineered key guesses into named facts and, crucially, names the
property that drives tap routing.

## How the table is read

Each entry is a Swift `String`: either a *small string* (bytes inline, last
byte's high nibble `0xE`, low nibble = length) or a *large string* (an 8-byte
flags word + an 8-byte tagged pointer into `__TEXT`). The array is found by
locating the known entry `"textTransform"` and walking back while entries still
decode as strings; from the start, entry *i* names property *i*.

This is build-specific data (keys shift between builds), so the durable plan is
a **runtime reader** in `moth-locate` (same `Image` abstraction as the bridge
locator) that resolves a property **by name** — `property_key("accessibilityId")`
— rather than hard-coding a number. Until that lands, the keys below are pinned
from the current build (decoded offline from `PhoenixFatClient`), matching how
the rest of the codebase pins keys.

## Keys Moth uses (current build)

| Key | Name                  | Use in Moth |
|-----|-----------------------|-------------|
| 9   | `accessibilityId`     | **Tap routing.** The host reflects this into a view's `accessibilityIdentifier`; the UIKit observer reads it. Moth tags a row by setting this to a `moth.*` id. |
| 11  | `accessibilityLabel`  | Finds the tappable *row* node (the row carries the label; its inner node carries the text). |
| 90  | `background`          | Theme recolor (i64 ARGB). |
| 147 | `direction`           | Layout (`row`/`column`). |
| 414 | `role`                | Role (`button`, …). |
| 499 | `text`                | Visible text; relabeled to show "Moth". |
| 542 | `uri`                 | Image source. |
| 553 | `width`               | Layout size (also seen in host→guest measurement events). |
| 235 | `height`              | Layout size. |
| 373 | `presentation`        | `pageSheet` / `modal`. |
| 376 | `pressFeedback`       | Row press feedback. |

Keys 1–17 are the `accessibility*` family (`accessibilityActions`,
`accessibilityLabel`, `accessibilityId`, …), which is why key 9 reads as a
view's identifier on-device.

## Confirmed on-device

Recon confirmed the host sets these identifiers itself (they don't appear
verbatim on the wire), and that key 9 feeds `accessibilityIdentifier`: Discord's
own rows read as `settings.row.account`, `settings.appearance.theme:N`,
`Account Standing`, `Back`, etc. — and `IdentifierStamp` tags a chosen row by
rewriting key 9.
