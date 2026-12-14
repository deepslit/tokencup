/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import { pairingQueue } from "./pairingQueue.ts";

test("leaving during pairing revokes the late result before any new panel can issue another", async () => {
  const calls: string[] = [];
  let complete = () => {};
  const wait = new Promise<void>((resolve) => { complete = resolve; });
  const queue = pairingQueue(async () => {
    calls.push("start");
    await wait;
    calls.push("issued");
    return "synthetic";
  }, async () => { calls.push("withdraw"); });
  const first = queue.issue();
  await Promise.resolve();
  const close = queue.revoke();
  const next = queue.issue();
  assert.deepEqual(calls, ["start"]);
  complete();
  await Promise.all([first, close, next]);
  assert.deepEqual(calls, ["start", "issued", "withdraw", "start", "issued"]);
});

test("one failed request cannot block cleanup or later pairing", async () => {
  let retry = false;
  const queue = pairingQueue(async () => {
    if (!retry) throw new Error("synthetic failure");
    return "ok";
  }, async () => { retry = true; });
  await assert.rejects(queue.issue());
  await queue.revoke();
  assert.equal(await queue.issue(), "ok");
});
