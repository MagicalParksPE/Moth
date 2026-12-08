"use strict";
var MothPlugin = (() => {
  var __defProp = Object.defineProperty;
  var __getOwnPropDesc = Object.getOwnPropertyDescriptor;
  var __getOwnPropNames = Object.getOwnPropertyNames;
  var __hasOwnProp = Object.prototype.hasOwnProperty;
  var __export = (target, all) => {
    for (var name in all)
      __defProp(target, name, { get: all[name], enumerable: true });
  };
  var __copyProps = (to, from, except, desc) => {
    if (from && typeof from === "object" || typeof from === "function") {
      for (let key of __getOwnPropNames(from))
        if (!__hasOwnProp.call(to, key) && key !== except)
          __defProp(to, key, { get: () => from[key], enumerable: !(desc = __getOwnPropDesc(from, key)) || desc.enumerable });
    }
    return to;
  };
  var __toCommonJS = (mod) => __copyProps(__defProp({}, "__esModule", { value: true }), mod);

  // examples/text-replace/index.ts
  var index_exports = {};
  __export(index_exports, {
    default: () => index_default
  });

  // src/index.ts
  function definePlugin(def) {
    return def;
  }
  function replace(content) {
    return { replace: content };
  }

  // examples/text-replace/index.ts
  var DEFAULT_RULES = [
    { from: ":shrug:", to: "\xAF\\_(\u30C4)_/\xAF" },
    { from: "brb", to: "be right back" }
  ];
  var index_default = definePlugin({
    manifest: {
      id: "text-replace",
      name: "Text Replace",
      version: "0.1.0",
      author: "moth",
      description: "Rewrite outgoing message text by rule (e.g. brb \u2192 be right back)",
      grants: ["messages"]
    },
    onLoad() {
      moth.log.info("text-replace: loaded");
    },
    onSend(message) {
      const rules = moth.settings.get("rules") ?? DEFAULT_RULES;
      let content = message.content;
      for (const rule of rules) {
        content = content.split(rule.from).join(rule.to);
      }
      if (content !== message.content) {
        return replace(content);
      }
    }
  });
  return __toCommonJS(index_exports);
})();
