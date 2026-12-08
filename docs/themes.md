# Installing themes

Moth loads colour themes from the app's Documents directory at launch:

```text
Documents/moth/themes/<id>/colors     `from = to` ARGB colour remaps (required)
Documents/moth/themes/<id>/manifest   (optional) name/author metadata
```

A theme works by **remapping colour values** in Phoenix's UI as they cross the
bridge: wherever a listed colour appears, Moth rewrites it to your value. Only
colours you list are touched, so a theme is opt-in and reversible (remove the
folder to revert). If no theme is present, Moth applies its demo tint instead.

Mobile Phoenix has no stylesheet, so this is value substitution rather than
semantic theming — you remap the specific colours you want changed. (Mapping
friendly tokens like `BACKGROUND_PRIMARY` to the right prop is a later step,
once the on-device colour-prop table is mapped.)

## colors

`from = to` lines; blank lines and `#` comments are ignored. Each side is hex
ARGB (`#` optional): 6 digits are treated as opaque (`0xff` alpha), 8 digits
carry their own alpha.

```text
# Discord blurple -> Moth violet
ff5865f2 = ff8a2be2
# a lighter surface (RGB, opaque)
2b2d31 = 1b1b1f
```

All theme folders found are merged; one active theme is the usual case.
