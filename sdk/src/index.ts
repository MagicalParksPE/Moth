// @moth/plugin-sdk — the small authoring surface for Moth plugins.
//
// A plugin is a TypeScript module that default-exports `definePlugin({...})`.
// The capability-scoped host API is the global `moth` (see ../moth.d.ts); this
// package adds only the typed plugin shape and a couple of helpers, so the
// bundle stays tiny.

import type {
  Capability,
  GatewayPayload,
  InboundMessage,
  OutgoingMessage,
  Verdict,
} from "../moth";

/** Identity and requested capabilities. Emitted to the plugin's `manifest`
 * file at build time; the host reads grants from that file (never from this
 * code at runtime), so these are the capabilities the plugin *requests* and the
 * user approves on install. */
export interface PluginManifest {
  /** Stable id; also the install folder name. */
  id: string;
  name?: string;
  version?: string;
  author?: string;
  /** One-line summary shown in the catalog. */
  description?: string;
  /** Capabilities the plugin needs. The user sees these as the permission list. */
  grants: Capability[];
}

/** Hooks a plugin may implement. Each is only invoked if the manifest grants
 * the matching capability; declaring a hook without its grant is a no-op. */
export interface PluginDefinition {
  /** Identity + requested capabilities (emitted to the `manifest` file). */
  manifest: PluginManifest;
  /** Called once when the plugin is enabled. */
  onLoad?(): void | Promise<void>;
  /** Called when the plugin is disabled/unloaded. Tear down here. */
  onUnload?(): void;
  /** Requires `rewrite`: change how an incoming message renders. */
  rewriteInbound?(message: InboundMessage): Verdict;
  /** Requires `messages`: change or block a message you send. */
  onSend?(message: OutgoingMessage): Verdict;
}

/** Identity helper that gives you full typing and a single export the runtime
 * looks for. */
export function definePlugin(def: PluginDefinition): PluginDefinition {
  return def;
}

/** Keep a message unchanged (sugar for returning nothing). */
export const keep: Verdict = undefined;

/** Replace a message's content. */
export function replace(content: string): Verdict {
  return { replace: content };
}

/** Drop a message entirely. */
export const drop: Verdict = { drop: true };

export type { Capability, GatewayPayload, InboundMessage, OutgoingMessage, Verdict };
