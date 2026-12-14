/// <reference types="node" />
import type { AppSettings } from "@tokencup/contract";
import assert from "node:assert/strict";
import { test } from "node:test";
import { createSettingsWriter, replaySettings } from "./settingsWriter.ts";

const settings = () => ({
  theme: "light", language: "zh-CN", budgetDailyUsd: 9, pinnedAccounts: ["a"],
  widget: { enabled: false, opacity: 1 }, accountLabels: { a: "Home" },
  subscriptions: [{ id: "a", label: "Original", monthlyUsd: 20, billingDay: 2 }],
}) as unknown as AppSettings;

function fixture() {
  const env = {
    disk: settings(), snapshot: settings(), screen: settings(),
    writing: 0, peak: 0, calls: 0, fails: false, before: async () => {},
  };
  const writer = createSettingsWriter({
    read: async () => env.disk,
    write: async (s, base) => {
      env.calls++;
      env.peak = Math.max(env.peak, ++env.writing);
      await env.before();
      env.writing--;
      if (env.fails) throw new Error("offline");
      if (env.disk !== base) throw new Error("settings_conflict");
      env.disk = s;
      writer.receive(s);
      return s;
    },
    committed: (value) => { env.snapshot = value; },
    render: (value) => { env.screen = value; },
  });
  writer.receive(env.disk);
  return { writer, env };
}

test("a slow write never erases a newer preview, and edits coalesce", async () => {
  const { writer, env } = fixture();
  let release!: () => void;
  const barrier = new Promise<void>((resolve) => { release = resolve; });
  env.before = () => barrier;
  const a = writer.save({ language: "en" });
  await Promise.resolve();
  const b = writer.save({ theme: "dark" });
  const c = writer.save({ language: "zh-CN" });
  assert.equal(env.screen.theme, "dark");
  assert.equal(env.snapshot.theme, "light");
  assert.equal(writer.getStatus().saving, true);
  release();
  assert.deepEqual(await Promise.all([a, b, c]), [true, true, true]);
  assert.equal(env.calls, 2);
  assert.equal(env.peak, 1);
  assert.equal(env.disk.language, "zh-CN");
  assert.equal(env.disk.theme, "dark");
  assert.deepEqual(env.screen, env.snapshot);
  assert.deepEqual(writer.getStatus(), { saving: false, failed: false });
});

test("concurrent tray, subscription and price edits merge after a rejected stale write", async () => {
  const { writer, env } = fixture();
  const old = env.disk;
  const [plan] = old.subscriptions;
  env.disk = {
    ...old, widget: { ...old.widget, enabled: true },
    subscriptions: [{ ...plan, billingDay: 12 }, { ...plan, id: "auto" }],
  };
  const widget = writer.save({ widget: { ...old.widget, opacity: 0.45 } }, old);
  const price = writer.save({ subscriptions: [{ ...plan, monthlyUsd: 8.95 }] }, old);
  await Promise.all([widget, price]);
  assert.equal(env.calls, 2);
  assert.deepEqual(env.disk.widget, { enabled: true, opacity: 0.45 });
  assert.equal(env.disk.subscriptions.length, 2);
  assert.equal(env.disk.subscriptions[0].billingDay, 12);
  assert.equal(env.disk.subscriptions[0].monthlyUsd, 8.95);
});

test("a failed save rolls back and explicit retry keeps independent changes", async () => {
  const { writer, env } = fixture();
  env.fails = true;
  assert.equal(await writer.save({ budgetDailyUsd: 29 }), false);
  assert.equal(env.screen.budgetDailyUsd, 9);
  assert.equal(env.snapshot.budgetDailyUsd, 9);
  assert.equal(writer.getStatus().failed, true);
  env.fails = false;
  await writer.save({ theme: "dark" });
  assert.equal(env.disk.budgetDailyUsd, 9);
  writer.retry();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(env.disk.budgetDailyUsd, 29);
  assert.equal(env.disk.theme, "dark");
  assert.equal(writer.getStatus().failed, false);
});

test("later success supersedes an older failed draft of the same preference", async () => {
  const { writer, env } = fixture();
  env.fails = true;
  await writer.save({ budgetDailyUsd: 10 });
  env.fails = false;
  await writer.save({ budgetDailyUsd: 21 });
  writer.retry();
  assert.equal(env.disk.budgetDailyUsd, 21);
  assert.equal(writer.getStatus().failed, false);
});

test("saving the price after a failed rename keeps just the rename available for retry", async () => {
  const { writer, env } = fixture();
  const [plan] = env.disk.subscriptions;
  env.fails = true;
  await writer.save({ subscriptions: [{ ...plan, label: "Work", monthlyUsd: 10 }] });
  env.fails = false;
  await writer.save({ subscriptions: [{ ...plan, monthlyUsd: 31 }] });
  assert.equal(writer.getStatus().failed, true);
  assert.equal(env.disk.subscriptions[0].label, "Original");
  // A tray or another window can update the same plan before the retry.
  env.disk = { ...env.disk, subscriptions: [{ ...plan, monthlyUsd: 33, billingDay: 7 }] };
  writer.receive(env.disk);
  writer.retry();
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(env.disk.subscriptions, [{ ...plan, label: "Work", monthlyUsd: 33, billingDay: 7 }]);
  assert.equal(writer.getStatus().failed, false);
});

test("a successful edit of one widget control does not dismiss another control's error", async () => {
  const { writer, env } = fixture();
  env.fails = true;
  const failed = writer.save({ widget: { ...env.disk.widget, opacity: 0.4 } });
  await Promise.resolve();
  const enabled = writer.save({ widget: { ...env.screen.widget, enabled: true } });
  assert.equal(await failed, false);
  env.fails = false;
  assert.equal(await enabled, true);
  assert.equal(writer.getStatus().failed, true);
  assert.deepEqual(env.disk.widget, { enabled: true, opacity: 1 });
  writer.retry();
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(env.disk.widget, { enabled: true, opacity: 0.4 });
});

test("a new edit to a plan cancels an older failed removal including its dismissal", async () => {
  const { writer, env } = fixture();
  const [plan] = env.disk.subscriptions;
  env.fails = true;
  await writer.save({ subscriptions: [], dismissedPlans: [plan.id] });
  env.fails = false;
  await writer.save({ subscriptions: [{ ...plan, label: "Kept" }] });
  writer.retry();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(writer.getStatus().failed, false);
  assert.equal(env.disk.subscriptions[0].label, "Kept");
  assert.equal(env.disk.dismissedPlans?.includes(plan.id) ?? false, false);
});

test("an edit on a different plan keeps a failed removal and its dismissal together", async () => {
  const { writer, env } = fixture();
  const [first] = env.disk.subscriptions;
  const second = { ...first, id: "b" };
  env.disk = { ...env.disk, subscriptions: [first, second], dismissedPlans: ["c"] };
  writer.receive(env.disk);
  env.fails = true;
  await writer.save({ subscriptions: [second], dismissedPlans: ["c", first.id] });
  env.fails = false;
  const changed = { ...second, label: "Updated" };
  await writer.save({ subscriptions: [first, changed] });
  assert.equal(writer.getStatus().failed, true);
  writer.retry();
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(env.disk.subscriptions, [changed]);
  assert.deepEqual(env.disk.dismissedPlans, ["c", first.id]);
});

test("merge handles account edits without reviving deleted plans or overwriting new pins", () => {
  const base = settings();
  const latest = { ...base, subscriptions: [], pinnedAccounts: ["a", "b"], accountLabels: { ...base.accountLabels, b: "New" } };
  const result = replaySettings(latest, { base, patch: {
    pinnedAccounts: ["c"], accountLabels: {},
    subscriptions: [{ ...base.subscriptions[0], label: "Deleted elsewhere" }],
  } });
  assert.deepEqual(result.subscriptions, []);
  assert.deepEqual(result.pinnedAccounts, ["b", "c"]);
  assert.deepEqual(result.accountLabels, { b: "New" });
});

test("a stale delayed read cannot replace a newer settings event", async () => {
  let finish!: (s: AppSettings) => void;
  const writer = createSettingsWriter({
    read: () => new Promise((resolve) => { finish = resolve; }),
    write: async (s) => s, committed() {}, render() {},
  });
  const first = writer.read();
  writer.receive({ ...settings(), language: "en" });
  finish(settings());
  assert.equal((await first).language, "en");
});
