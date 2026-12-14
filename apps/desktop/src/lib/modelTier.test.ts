/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import { familyOf, vendorOf } from "./modelFamily.ts";
import { modelCats } from "./palette.ts";
import { countModels, modelIdentity, requestedOnly, splitModelTier, tierCounts, tierLabels, tierName, tierShade } from "./modelTier.ts";

test("the speed of a model or a name containing fast is never service tier evidence", () => {
  for (const id of ["gpt-6-fast", "claude-fast-20260102", "custom-fast-high", "vendor/gpt-6[fast]", "gpt-6 [Fast] [Raw]"]) {
    assert.equal(splitModelTier(id).tier, null);
  }
  assert.equal(splitModelTier("gpt-6 [Fast] [Raw]").base, "gpt-6 [Fast]");
});

test("families keep every tier but Standard, requested and confirmed as one", () => {
  for (const [tier, label] of Object.entries(tierLabels)) {
    const id = `relay/anthropic/claude-opus-20260101[1m] [${label}]`;
    const parsed = splitModelTier(id);
    assert.equal(parsed.tier, tier);
    assert.equal(parsed.base, "relay/anthropic/claude-opus-20260101[1m]");
    assert.equal(requestedOnly(parsed.tier), label.endsWith("?"));
    assert.equal(vendorOf(id), "anthropic");
    assert.equal(familyOf(id), tier === "standard" ? "claude-opus" : `claude-opus [${tierName(parsed.tier!)}]`);
  }
  assert.equal(modelIdentity("gpt-6 [Fast] [Standard]"), "gpt-6 [Fast] [Raw]");
  assert.equal(familyOf("gpt-6 [Standard]"), familyOf("gpt-6"));
  assert.equal(familyOf("gpt-6 [Fast?]"), familyOf("gpt-6 [Fast]"));
  assert.notEqual(familyOf("gpt-6 [Fast?]"), familyOf("gpt-6"));
  assert.equal(modelIdentity("gpt-6 [Ultrafast?]"), "gpt-6 [Ultrafast]");
  assert.equal(familyOf("openai/gpt-6-xhigh [Fast]"), "gpt-6 [Fast]");
  assert.equal(familyOf("openai/gpt-6-high"), "gpt-6");
  assert.notEqual(familyOf("gpt-6 [Fast] [Raw]"), familyOf("gpt-6 [Fast]"));
});

test("count requests, not model rows, and a requested tier with its own", () => {
  assert.deepEqual(tierCounts([
    { model: "gpt-6 [Fast]", requests: 2 },
    { model: "gpt-6 [Fast]", requests: 14, billing: [
      { model: "gpt-6 [Fast?]", requests: 13 },
      { model: "gpt-6 [Fast]", requests: 1 },
    ] },
    { model: "gpt-6 [Standard]", requests: 8 },
    { model: "gpt-6 [Ultrafast?]", requests: 5 },
    { model: "gpt-6 [Ultrafast]", requests: 1 },
    { model: "gpt-6", requests: 35 },
  ]), { standard: 8, fast: 16, ultrafast: 6, unknown: 35, flex: 0 });
});

test("a Fast row is not one more model", () => {
  assert.equal(countModels(["gpt-6", "gpt-6 [Fast]", "gpt-6 [Ultrafast?]", "gpt-6-fast"]), 2);
});

test("a Fast series is a tint of its model's colour", () => {
  const [fast, base, other, alone, rest] = modelCats(["gpt-6 [Fast]", "gpt-6", "glm-5", "kimi-k3 [Fast]", "other"]);
  assert.equal(base, "var(--p-cat-2)");
  assert.equal(fast, tierShade(base, "gpt-6 [Fast]"));
  assert.notEqual(fast, base);
  assert.notEqual(tierShade(base, "gpt-6 [Ultrafast]"), fast);
  assert.equal(tierShade(base, "gpt-6 [Flex]"), base);
  assert.deepEqual([other, alone, rest], ["var(--p-cat-3)", "var(--p-cat-4)", "var(--p-cat-other)"]);
});
