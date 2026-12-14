/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import { accountIds, isViewHidden, isViewPinned, keyHarnesses, splitKey, viewLabel, viewOf, withHidden, withLabel, withPinned } from "./accountKeys.ts";

// a Kimi Code login merged with the same account's key configured for Claude Code
const merged = { snapshot: { harness: "kimi", accountKey: "login-1" }, aliases: ["claude:key-9"] };
const single = { snapshot: { harness: "codex", accountKey: "acct" } };

test("accountIds: own key first, then aliases; splitKey keeps ':' inside the account key", () => {
  assert.deepEqual(accountIds(merged), ["kimi:login-1", "claude:key-9"]);
  assert.deepEqual(accountIds(single), ["codex:acct"]);
  assert.deepEqual(splitKey("claude:a:b"), { harness: "claude", accountKey: "a:b" });
  assert.deepEqual(keyHarnesses(merged), ["kimi", "claude"]);
});

test("a merged view is hidden only when every key is hidden", () => {
  assert.equal(isViewHidden(merged, ["claude:key-9"]), false);
  assert.equal(isViewHidden(merged, ["kimi:login-1"]), false);
  assert.equal(isViewHidden(merged, ["kimi:login-1", "claude:key-9"]), true);
  assert.equal(isViewHidden(single, ["codex:acct"]), true);
  assert.equal(isViewHidden(single, undefined), false);
});

test("hiding a merged view hides all its keys; unhiding unhides all of them", () => {
  const hidden = withHidden(["other:x", "claude:key-9"], merged, true);
  assert.deepEqual(hidden, ["other:x", "claude:key-9", "kimi:login-1"]);
  assert.equal(isViewHidden(merged, hidden), true);
  assert.deepEqual(withHidden(hidden, merged, false), ["other:x"]);
});

test("a pin on any key applies; unpinning clears every key, pinning adds the own key once", () => {
  assert.equal(isViewPinned(merged, ["claude:key-9"]), true);
  assert.equal(isViewPinned(merged, []), false);
  assert.deepEqual(withPinned(["claude:key-9"], merged, false), []);
  assert.deepEqual(withPinned([], merged, true), ["kimi:login-1"]);
  assert.deepEqual(withPinned(["claude:key-9"], merged, true), ["claude:key-9"]);
});

test("a label on any key names the view; renaming puts it on the own key and drops the aliases' labels", () => {
  assert.equal(viewLabel(merged, { "claude:key-9": "Work Kimi" }), "Work Kimi");
  assert.equal(viewLabel(merged, { "kimi:login-1": "Mine", "claude:key-9": "Work" }), "Mine");
  assert.equal(viewLabel(merged, { "kimi:login-1": "  " }), undefined);
  assert.deepEqual(withLabel({ "claude:key-9": "Work", "x:y": "Z" }, merged, " Kimi "), { "x:y": "Z", "kimi:login-1": "Kimi" });
  assert.deepEqual(withLabel({ "claude:key-9": "Work" }, merged, "Kimi Code", "Kimi Code"), {});
});

test("viewOf finds the view by its own key or an alias", () => {
  assert.equal(viewOf([single, merged], "claude:key-9"), merged);
  assert.equal(viewOf([single, merged], "kimi:login-1"), merged);
  assert.equal(viewOf([single, merged], "nope:1"), undefined);
  assert.equal(viewOf(undefined, "codex:acct"), undefined);
});
