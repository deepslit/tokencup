/// <reference types="node" />
// `pnpm --filter @tokencup/desktop test` (node --test, no extra dependency)
import assert from "node:assert/strict";
import { test } from "node:test";
import type { QuotaWindow } from "@tokencup/contract";
import { compareLeft, isOut, markColor, resetToShow, tensionOf } from "./quotaLeft.ts";

const NOW = 1_800_000_000_000;
const H = 3_600_000;
const win = (kind: QuotaWindow["kind"], usedPercent: number, resetsInH: number | null, label = kind === "five_hour" ? "5h" : "Weekly", scope: string | null = null): QuotaWindow => ({
  kind,
  label,
  usedPercent,
  resetsAtMs: resetsInH == null ? null : NOW + resetsInH * H,
  windowMinutes: null,
  scope,
});

test("a used-up window: the latest reset among the used-up ones, even if another resets sooner", () => {
  const fiveH = win("five_hour", 40, 0.5);
  const week = win("weekly", 100, 50);
  assert.equal(resetToShow([fiveH, week], NOW), week);
  // both used up: the later of the two
  const fiveOut = win("five_hour", 100, 2);
  assert.equal(resetToShow([fiveOut, week], NOW), week);
  assert.equal(resetToShow([win("five_hour", 100, 60), week], NOW)?.kind, "five_hour");
});

test("none used up: the least left; equal → the longer window", () => {
  const a = [win("five_hour", 90, 2), win("weekly", 40, 50)];
  assert.equal(resetToShow(a, NOW), a[0]); // 5h 10 % vs weekly 60 %
  const b = [win("five_hour", 10, 2), win("weekly", 85, 50)];
  assert.equal(resetToShow(b, NOW), b[1]); // 5h 90 % vs weekly 15 %
  const c = [win("five_hour", 70, 2), win("weekly", 70.2, 50)];
  assert.equal(resetToShow(c, NOW), c[1]); // both 30 % as shown → weekly
});

test("one window (GPT Pro: weekly only): that one", () => {
  const w = win("weekly", 20, 30);
  assert.equal(resetToShow([w], NOW), w);
});

test("model pools (Antigravity): one pick over every pool's windows", () => {
  const gemini5 = win("five_hour", 30, 3, "Gemini 5h", "Gemini");
  const geminiW = win("weekly", 55, 90, "Gemini weekly", "Gemini");
  const claude5 = win("five_hour", 100, 1, "Claude and GPT 5h", "Claude and GPT");
  const claudeW = win("weekly", 100, 120, "Claude and GPT weekly", "Claude and GPT");
  const perModel = win("other", 100, 200, "Gemini Argon weekly");
  assert.equal(resetToShow([gemini5, geminiW, claude5, claudeW, perModel], NOW), claudeW);
  // nothing used up: the pool window with the least left
  const pools = [gemini5, geminiW, win("five_hour", 20, 1, "Claude and GPT 5h", "Claude and GPT"), win("weekly", 92, 120, "Claude and GPT weekly", "Claude and GPT")];
  assert.equal(resetToShow(pools, NOW), pools[3]);
});

test("all used up: the latest reset", () => {
  const ws = [win("five_hour", 100, 3), win("weekly", 100, 70), win("other", 100, 20, "3h")];
  assert.equal(resetToShow(ws, NOW), ws[1]);
});

test("stale data: a window whose reset has passed doesn't count", () => {
  const passed = win("weekly", 100, -2); // reset 2 h ago: it has refilled since
  const fiveH = win("five_hour", 60, 1);
  assert.equal(resetToShow([passed, fiveH], NOW), fiveH);
  assert.equal(resetToShow([passed], NOW), null);
  assert.equal(resetToShow([win("other", 50, null, "Credits")], NOW), null);
  assert.equal(resetToShow([], NOW), null);
});

test("per-model limits are never the reset shown", () => {
  const opus = win("weekly_opus", 100, 100, "Opus weekly");
  const fiveH = win("five_hour", 30, 2);
  assert.equal(resetToShow([opus, fiveH], NOW), fiveH);
});

test("tension: one pair of thresholds, on the shown number", () => {
  assert.equal(tensionOf(20), "ok");
  assert.equal(tensionOf(19.6), "ok"); // shows 20 %
  assert.equal(tensionOf(19.4), "low");
  assert.equal(tensionOf(10), "low");
  assert.equal(tensionOf(9.4), "critical");
  assert.equal(tensionOf(0), "critical");
  assert.equal(markColor(50, "#123456"), "#123456");
  assert.equal(markColor(15, "#123456"), "var(--warn)");
  assert.equal(markColor(5, "#123456"), "var(--bad)");
});

test("used up and sorting go by what is shown", () => {
  assert.equal(isOut(win("weekly", 99.6, 1)), true);
  assert.equal(isOut(win("weekly", 99.4, 1)), false);
  const sorted = [win("weekly", 10, 1), win("five_hour", 90, 1), win("weekly", 90, 1)].sort(compareLeft);
  assert.deepEqual(sorted.map((w) => `${w.kind}:${100 - w.usedPercent}`), ["weekly:10", "five_hour:10", "weekly:90"]);
});
