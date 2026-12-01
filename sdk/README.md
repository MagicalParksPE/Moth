# @moth/plugin-sdk

Types and helpers for writing **Moth** plugins in TypeScript. Plugins are
bundled to JavaScript and run in Moth's sandboxed QuickJS runtime, reaching the
host only through the capability-scoped global `moth` (see `moth.d.ts`).

## A plugin

A plugin is a folder with a manifest and an entry module:

```
my-plugin/
  moth.plugin.json   # id, name, version, author, description, grants, entry
  index.ts           # default-exports definePlugin({...})
```

`moth.plugin.json`:

```json
{
  "id": "text-replace",
  "name": "Text Replace",
  "version": "0.1.0",
  "author": "you",
  "description": "Replace text in messages you send, by rule.",
  "grants": ["messages", "settings"],
  "entry": "index.ts"
}
```

`index.ts`:

```ts
import { definePlugin, replace } from "@moth/plugin-sdk";

export default definePlugin({
  onLoad() {
    moth.log.info("hello from my-plugin");
  },
  onSend(message) {
    if (message.content.includes(":shrug:")) {
      return replace(message.content.replaceAll(":shrug:", "¯\\_(ツ)_/¯"));
    }
  },
});
```

## Capabilities

Declare in `grants` only what you use; the host enforces it and shows the user
what each plugin can reach. Namespaces on `moth` and their required grant:

| Namespace | Grant | |
| --- | --- | --- |
| `log`, `storage`, `settings` | — | always available |
| `ui` | `ui` | mount nodes, toasts |
| `commands` | `commands` | slash commands |
| `appearance` | `appearance` | colours/fonts |
| `gateway` | `gateway` | realtime events |
| `messages` | `messages` | change/block sends |
| `http` | `http` | non-Discord HTTP |
| `discord` | `discord-read` / `discord-write` | your authed session |

## Working set

```sh
npm install
npm run typecheck     # tsc --noEmit over the SDK + examples
npm run build         # esbuild each examples/<name> -> dist/<name>/index.js
```

See `examples/text-replace` for a complete, buildable plugin. The final on-disk
module format the runtime loads is pinned at M6; `build.mjs` is the one place to
change it.
