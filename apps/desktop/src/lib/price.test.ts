import assert from "node:assert/strict";
import { test } from "node:test";
import { addSums, budgetStatus, costKind, mixOfRows, mixOfSum, parsePrice, validPriceModel } from "./price.ts";

test("budgets distinguish a zero cap from an empty field and never divide by zero", () => {
  for (const n of [null, undefined, -1, Infinity, NaN]) assert.equal(budgetStatus(8, n, "listed"), null);
  assert.equal(budgetStatus(0, 0, "none"), null);
  assert.deepEqual(budgetStatus(0, 0, "listed"), { limit: 0, over: false, ratio: null });
  assert.deepEqual(budgetStatus(0.01, 0, "estimated"), { limit: 0, over: true, ratio: null });
  assert.deepEqual(budgetStatus(8, 8, "listed"), { limit: 8, over: false, ratio: 1 });
  assert.deepEqual(budgetStatus(10, 8, "partial"), { limit: 8, over: true, ratio: 1.25 });
  assert.equal(budgetStatus(30, Number.MIN_VALUE, "listed")?.ratio, null);
});

test("an older backend's rows stay as they were", () => {
  assert.equal(costKind(mixOfSum(0, {})), "listed");
  assert.equal(costKind(mixOfRows([{ costUsd: 0, requests: 3 }])), "listed");
});

test("a sum without any price is none, with some it is partial", () => {
  assert.equal(costKind(mixOfSum(0, { unpricedRequests: 4 })), "none");
  assert.equal(costKind(mixOfSum(2, { unpricedRequests: 4 })), "partial");
  assert.equal(costKind(mixOfSum(2, { estimatedCostUsd: 1 })), "partial");
  assert.equal(costKind(mixOfSum(2, { estimatedCostUsd: 2 })), "estimated");
});

test("a family adds its variants and names the price only when there is one", () => {
  const est = (priceFrom: string) => ({ costUsd: 1, requests: 5, priceSource: "estimated" as const, priceFrom });
  const a = mixOfRows([est("gpt-6.2-astra"), est("gpt-6.2-astra")]);
  assert.deepEqual([costKind(a), a.from], ["estimated", "gpt-6.2-astra"]);
  assert.equal(mixOfRows([est("a-1"), est("b-1")]).from, null);
  const b = mixOfRows([{ costUsd: 3, requests: 2, priceSource: "manual" }, { costUsd: 0, requests: 7, priceSource: "none" }]);
  assert.deepEqual([costKind(b), b.unpriced, b.estimatedUsd], ["partial", 7, 0]);
});

test("addSums keeps what isn't from a real price", () => {
  const day = addSums([{ costUsd: 1 }, { costUsd: 2, estimatedCostUsd: 2 }, { costUsd: 0, unpricedRequests: 3 }]);
  assert.deepEqual(day, { costUsd: 3, estimatedCostUsd: 2, unpricedRequests: 3 });
  assert.equal(costKind(mixOfSum(day.costUsd, day)), "partial");
  assert.equal(addSums([]).costUsd, 0);
});

test("parsePrice", () => {
  assert.equal(parsePrice(" 2.5 "), 2.5);
  assert.equal(parsePrice("0"), 0);
  assert.equal(parsePrice(""), null);
  for (const bad of ["-1", "abc", "1e3", "1,5", "$", "9".repeat(310)]) assert.equal(parsePrice(bad), undefined);
});

test("manual price model IDs match the store's UTF-8 limit and control filter", () => {
  assert.equal(validPriceModel("gpt-demo [Fast]"), true);
  assert.equal(validPriceModel("a".repeat(512)), true);
  for (const id of [" ", "a\tb", "model\u0085id", "模型".repeat(86), "a".repeat(513)]) assert.equal(validPriceModel(id), false);
});

test("merged model costs count each historical billing part once", () => {
  const mix = mixOfRows([{ requests: 7, costUsd: 12, billing: [
    { requests: 3, costUsd: 10, priceSource: "manual", estimatedCostUsd: 0 },
    { requests: 4, costUsd: 2, priceSource: "estimated", estimatedCostUsd: 2, unpricedRequests: 1, priceFrom: "base" },
  ] }]);
  assert.deepEqual(mix, { costUsd: 12, estimatedUsd: 2, unpriced: 1, from: "base" });
});
