// Sample plugin: replace text in outgoing messages by rule.
// Demonstrates the `messages` + `settings` grants and a Verdict.
import { definePlugin, replace } from "../../src/index";

interface Rule {
  from: string;
  to: string;
}

// Note: standard emoji shortcodes like :shrug: are expanded to the emoji by
// Discord's client *before* a message leaves the app, so a rule keyed on one
// never matches on the wire. `brb` is plain text the client doesn't transform,
// so it's the rule that actually fires on-device.
const DEFAULT_RULES: Rule[] = [
  { from: ":shrug:", to: "¯\\_(ツ)_/¯" },
  { from: "brb", to: "be right back" },
];

export default definePlugin({
  manifest: {
    id: "text-replace",
    name: "Text Replace",
    version: "0.1.0",
    author: "moth",
    description: "Rewrite outgoing message text by rule (e.g. brb → be right back)",
    grants: ["messages"],
  },

  onLoad() {
    moth.log.info("text-replace: loaded");
  },

  onSend(message) {
    const rules = moth.settings.get<Rule[]>("rules") ?? DEFAULT_RULES;
    let content = message.content;
    for (const rule of rules) {
      content = content.split(rule.from).join(rule.to);
    }
    if (content !== message.content) {
      return replace(content);
    }
    // otherwise return nothing -> keep unchanged
  },
});
