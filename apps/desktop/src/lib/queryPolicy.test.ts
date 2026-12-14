/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import { missingCommand, optional, scopeKey } from "./queryPolicy.ts";

test("optional reads only hide missing commands", async () => {
  assert.equal(await optional(undefined), null);
  assert.equal(await optional(async () => { throw "Command get_series not found"; }), null);
  assert.equal(missingCommand(new Error("unknown command: get_requests")), true);
  assert.equal(missingCommand(new Error("get_quota_shares: not in this backend")), true);
  assert.equal(missingCommand("data file not found"), false);
  await assert.rejects(optional(async () => { throw new Error("database not found"); }), /database/);
  assert.deepEqual(await optional(async () => []), []);
});

test("filter keys distinguish model, project and subscription even when all devices are selected", () => {
  assert.equal(scopeKey(null), scopeKey({ devices: [] }));
  assert.deepEqual(scopeKey({ devices: ["b", "a"] }), scopeKey({ devices: ["a", "b"] }));
  const keys = [null, { devices: [], model: "a" }, { devices: [], projectId: "a" },
    { devices: [], subscription: "a" }, { devices: ["a"] }, { devices: ["a,b"] }, { devices: ["a", "b"] }];
  assert.equal(new Set(keys.map((s) => JSON.stringify(scopeKey(s)))).size, keys.length);
});
