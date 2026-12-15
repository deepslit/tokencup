/// <reference types="node" />
// `pnpm --filter @tokencup/desktop test` (node --test, no extra dependency)
import assert from "node:assert/strict";
import { test } from "node:test";
import { shortcutKeys, shortcutLabel } from "./shortcuts.ts";

test("Windows and Linux spell out Ctrl", () => {
  assert.equal(shortcutLabel("CmdOrCtrl+Shift+U", false), "Ctrl+Shift+U");
  assert.equal(shortcutLabel("CmdOrCtrl+K", false, " "), "Ctrl K");
  assert.deepEqual(shortcutKeys("CmdOrCtrl+Alt+F1", false), ["Ctrl", "Alt", "F1"]);
});

test("macOS uses the symbols in Apple's order", () => {
  assert.equal(shortcutLabel("CmdOrCtrl+K", true, " "), "⌘K");
  assert.equal(shortcutLabel("CmdOrCtrl+Shift+U", true), "⇧⌘U");
  assert.deepEqual(shortcutKeys("CmdOrCtrl+Alt+Shift+Space", true), ["⌥", "⇧", "⌘", "Space"]);
});
