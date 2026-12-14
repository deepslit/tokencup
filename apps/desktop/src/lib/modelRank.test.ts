import { test } from "node:test";
import assert from "node:assert/strict";
import { bestCache, pricedPerM, rankCompare } from "./modelRank.ts";

test("pricedPerM: unpriced and free models have no price", () => {
  assert.equal(pricedPerM({ costUsd: 12, costPerMOutput: 15 }), 15);
  assert.equal(pricedPerM({ costUsd: 0, costPerMOutput: 0 }), null); // codex-auto-review at $0.00
  assert.equal(pricedPerM({ costUsd: 0, costPerMOutput: null }), null);
  assert.equal(pricedPerM({ costUsd: 3, costPerMOutput: null }), null);
});

test("rankCompare: missing values last in both directions", () => {
  const vals = [3, null, 1, 2, null];
  const cheapFirst = [...vals].sort((a, b) => rankCompare(a == null ? null : -a, b == null ? null : -b, true));
  assert.deepEqual(cheapFirst, [1, 2, 3, null, null]);
  const dearFirst = [...vals].sort((a, b) => rankCompare(a == null ? null : -a, b == null ? null : -b, false));
  assert.deepEqual(dearFirst, [3, 2, 1, null, null]);
});

test("bestCache: highest rate among those that have one", () => {
  const rows = [
    { k: "a", cacheHitRate: 0.4 },
    { k: "b", cacheHitRate: null },
    { k: "c", cacheHitRate: 0.93 },
    { k: "d", cacheHitRate: 0 },
  ];
  assert.equal(bestCache(rows, (x) => x)?.k, "c");
  assert.equal(bestCache([{ cacheHitRate: 0 }, { cacheHitRate: null }], (x) => x), null);
  assert.equal(bestCache([], (x: { cacheHitRate: number }) => x), null);
});
