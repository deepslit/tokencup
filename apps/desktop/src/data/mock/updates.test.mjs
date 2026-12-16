import assert from "node:assert/strict";
import { test } from "node:test";

async function mock(mode) {
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key) => key === "tokencup.mock.update" ? mode : null,
  } });
  return (await import("./updates.ts?" + mode)).mockUpdates;
}

test("skipped releases are still found manually and never download on check", async () => {
  const source = await mock("available");
  const { version, notes } = await source.getUpdateStatus();
  assert.ok(notes.en && notes["zh-CN"]);
  const events = [];
  const stop = await source.onUpdateChanged((s) => events.push(s.state));
  await assert.rejects(source.installUpdate({ version: "0.0.1" }));
  await source.skipUpdate({ version });
  const checked = await source.checkForUpdate();
  assert.equal(checked.version, version);
  assert.equal(checked.skipped, true);
  assert.deepEqual(events, ["available", "checking", "available"]);
  stop();
});

test("portable and unkeyed mock builds cannot install", async () => {
  for (const mode of ["portable", "unavailable"]) {
    const source = await mock(mode);
    const status = await source.getUpdateStatus();
    assert.equal(status.canInstall, false);
    await assert.rejects(source.installUpdate({ version: status.version }));
    if (mode === "unavailable") await assert.rejects(source.checkForUpdate());
  }
});

test("a stale offer is refused and the next check finds the newer release", async () => {
  const source = await mock("stale");
  const { version } = await source.getUpdateStatus();
  await assert.rejects(source.installUpdate({ version }), /invalid/);
  const checked = await source.checkForUpdate();
  assert.notEqual(checked.version, version);
  assert.equal(checked.state, "available");
  assert.ok(checked.notes.en && checked.notes["zh-CN"]);
});
