// Bundle each example plugin (examples/<name>/index.ts) to dist/<name>/index.js.
//
// Output is an IIFE that assigns the module's exports to the global
// `MothPlugin`, so the QuickJS runtime can read the plugin's default export as
// `globalThis.MothPlugin.default` after evaluating the (module-free) script.
// The tiny SDK helpers (definePlugin/replace/drop) bundle inline, so the script
// has no import/module dependencies at runtime.
import { build } from "esbuild";
import { existsSync, readdirSync } from "node:fs";

const EXAMPLES = "examples";

const entryPoints = readdirSync(EXAMPLES, { withFileTypes: true })
  .filter((d) => d.isDirectory())
  .map((d) => `${EXAMPLES}/${d.name}/index.ts`)
  .filter(existsSync);

if (entryPoints.length === 0) {
  console.log("no example plugins to bundle");
  process.exit(0);
}

await build({
  entryPoints,
  bundle: true,
  format: "iife",
  globalName: "MothPlugin",
  platform: "neutral",
  target: "es2020",
  outbase: EXAMPLES,
  outdir: "dist",
  logLevel: "info",
});

console.log(`bundled ${entryPoints.length} plugin(s) as IIFE (global MothPlugin)`);
