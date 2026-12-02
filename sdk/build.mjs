// Bundle each example plugin (examples/<name>/index.ts) to dist/<name>/index.js.
// Pins one place the final QuickJS module format will be decided (M6); for now
// ESM is a reasonable default and proves the TS -> JS pipeline.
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
  format: "esm",
  platform: "neutral",
  target: "es2020",
  outbase: EXAMPLES,
  outdir: "dist",
  logLevel: "info",
});

console.log(`bundled ${entryPoints.length} plugin(s)`);
