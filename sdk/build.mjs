// Bundle each example plugin (examples/<name>/index.ts) into a ready-to-install
// plugin folder: dist/<name>/{plugin.js, manifest}.
//
// plugin.js is an IIFE that assigns the module's exports to the global
// `MothPlugin`, so the QuickJS runtime reads the default export as
// `globalThis.MothPlugin.default`. The SDK helpers (definePlugin/replace/drop)
// bundle inline, so the script has no import/module dependencies at runtime.
//
// manifest is the key=value file the host loader reads. Its grants are the
// permission surface — the host enforces them from this file, never from the
// JS — so we derive it from the plugin's declared `manifest`, by evaluating the
// built bundle and reading `MothPlugin.default.manifest`. (Evaluating only
// surfaces the static manifest object; hooks that touch the `moth` global are
// not called here.)
import { build } from "esbuild";
import { existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";

const EXAMPLES = "examples";

const entries = readdirSync(EXAMPLES, { withFileTypes: true })
  .filter((d) => d.isDirectory())
  .map((d) => ({ name: d.name, entry: `${EXAMPLES}/${d.name}/index.ts` }))
  .filter((e) => existsSync(e.entry));

if (entries.length === 0) {
  console.log("no example plugins to bundle");
  process.exit(0);
}

function manifestText(m) {
  if (!m || typeof m.id !== "string" || !Array.isArray(m.grants)) {
    throw new Error("plugin is missing a valid `manifest` ({ id, grants })");
  }
  const lines = [`id = ${m.id}`];
  if (m.name) lines.push(`name = ${m.name}`);
  if (m.version) lines.push(`version = ${m.version}`);
  if (m.author) lines.push(`author = ${m.author}`);
  if (m.description) lines.push(`description = ${m.description}`);
  lines.push(`grants = ${m.grants.join(", ")}`);
  return lines.join("\n") + "\n";
}

function readManifest(bundleCode) {
  // The IIFE declares `var MothPlugin = (…)()`; return it from an outer scope.
  // eslint-disable-next-line no-new-func
  const mod = new Function(`${bundleCode}\n;return MothPlugin;`)();
  return mod?.default?.manifest;
}

let count = 0;
for (const { name, entry } of entries) {
  const result = await build({
    entryPoints: [entry],
    bundle: true,
    format: "iife",
    globalName: "MothPlugin",
    platform: "neutral",
    target: "es2020",
    write: false,
    logLevel: "info",
  });
  const code = result.outputFiles[0].text;
  const manifest = manifestText(readManifest(code));

  const outDir = `dist/${name}`;
  mkdirSync(outDir, { recursive: true });
  writeFileSync(`${outDir}/plugin.js`, code);
  writeFileSync(`${outDir}/manifest`, manifest);
  console.log(`built dist/${name}/ (plugin.js + manifest)`);
  count += 1;
}

console.log(`built ${count} installable plugin folder(s)`);
