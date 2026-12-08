# Installing plugins

Moth loads plugins from the app's Documents directory at launch, so a plugin
can be added without rebuilding the dylib:

```text
Documents/
  moth-plugins-off.txt        (optional) kill switch — if present, no plugins run
  moth/
    plugins/
      <id>/
        manifest              key = value metadata (see below)
        plugin.js             the plugin bundle (esbuild IIFE, globalName MothPlugin)
```

If `Documents/moth/plugins/` is absent or empty, Moth runs its built-in sample
plugin as a default. Each plugin runs on its own sandboxed QuickJS thread.

## manifest

A simple `key = value` file (blank lines and `#` comments ignored):

```text
id = text-replace
name = Text Replace
version = 1.2.3
author = you
grants = messages, rewrite
```

- `id` — stable identifier; defaults to the folder name if omitted.
- `name`, `version`, `author` — display metadata (sensible defaults if omitted).
- `grants` — comma-separated capability ids the plugin is allowed to use.

### Grants are declared here, never by the plugin's code

The capabilities a plugin may use come **only** from this manifest — the
JavaScript cannot widen its own grants. The runtime enforces each grant at the
API boundary, so a plugin with `grants = messages` can change outbound messages
but cannot, say, make network requests (`http`) or read your Discord session
(`discord-read`). Unknown grant ids are ignored with a log note. Capability ids
are the stable strings from `moth-api` (`gateway`, `stores`, `rewrite`,
`messages`, `discord-read`, `discord-write`, `http`, `ui`, `storage`,
`commands`, `appearance`).

Only install plugins whose `grants` you are comfortable with — treat the
manifest as the permission prompt.

## Authoring

Write the plugin in TypeScript against the SDK (`sdk/`), declaring its identity
and requested capabilities in `definePlugin({ manifest: { id, grants, … }, … })`.
`sdk/build.mjs` bundles each example into a ready-to-install folder
`dist/<id>/{plugin.js, manifest}` — the `manifest` is generated from the
declared `manifest.grants`, so the folder drops straight into
`Documents/moth/plugins/`.

## Catalog

The catalog is a directory of *available* plugins, laid out exactly like the
install directory so SDK output drops straight in:

```text
Documents/moth/catalog/<id>/manifest    (adds an optional `description` line)
Documents/moth/catalog/<id>/plugin.js
```

Installing an entry copies its folder from `catalog/` into `plugins/<id>/`
(`moth-catalog::install`). At launch Moth logs each catalog entry and whether
it's `installed` or `available`. Browsing and the install action will be driven
by Moth's native settings section; `moth-catalog` is the data + install layer it
calls. The catalog has no network dependency — a catalog is just a directory
(shipped with the app, synced, or later populated from a remote index).

