// Sample plugin: replace text in outgoing messages by rule.
// Demonstrates the `messages` + `settings` grants and a Verdict.
import { definePlugin, replace } from "../../src/index";

interface Rule {
  from: string;
  to: string;
}

const DEFAULT_RULES: Rule[] = [{ from: ":shrug:", to: "¯\\_(ツ)_/¯" }];

export default definePlugin({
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
