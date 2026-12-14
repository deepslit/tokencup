import { test } from "node:test";
import assert from "node:assert/strict";
import { capturedLate, cliffs, debuts, downsample, isNightHour, multiDevice, perDay, personaPalette, phrasesWorth, shortSpan, ringRays, shares, staffPicks, starField, topHabit, topModels } from "./model.ts";

const Y = 2026;
const at = (m: number, d = 1) => new Date(Y, m - 1, d).getTime();
const model = (name: string, requests: number, costUsd: number, speed: number | null, first: number) => ({ model: name, harnesses: [], requests, costUsd, outputTokens: 0, speed, firstUsedMs: first, lastUsedMs: at(12) });

test("capturedLate: only after Jan 1", () => {
  assert.equal(capturedLate(null, Y), false);
  assert.equal(capturedLate(at(1, 1) + 3_600_000, Y), false);
  assert.equal(capturedLate(at(10, 14), Y), true);
});

test("multiDevice: null is one device", () => {
  assert.equal(multiDevice(null), false);
  assert.equal(multiDevice(1), false);
  assert.equal(multiDevice(2), true);
});

test("topModels caps by cost, even when the backend sends 33", () => {
  const many = Array.from({ length: 33 }, (_, i) => model(`m${i}`, 100 - i, i, null, at(1 + (i % 12))));
  const top = topModels(many);
  assert.equal(top.length, 8);
  assert.equal(top[0].model, "m32");
  assert.deepEqual(topModels(null), []);
});

test("staffPicks: one card per model, roles merged, rookie needs 3 models", () => {
  const cards = staffPicks([model("opus", 40, 400, 60, at(1, 3)), model("sonnet", 50, 100, 88, at(1, 2)), model("flash", 9, 0, 380, at(6)), model("deepseek", 2, 1, null, at(11, 28))]);
  assert.deepEqual(
    cards.map((c) => [c.model.model, c.roles]),
    [
      ["sonnet", ["main"]],
      ["opus", ["priciest"]],
      ["flash", ["fastest"]],
      ["deepseek", ["rookie"]],
    ],
  );
  const two = staffPicks([model("opus", 40, 400, null, at(1)), model("sonnet", 50, 100, null, at(9))]);
  assert.ok(two.every((c) => !c.roles.includes("rookie")));
  assert.deepEqual(staffPicks([model("opus", 40, 400, null, at(1))]).map((c) => c.roles), [["main", "priciest"]]);
  assert.deepEqual(staffPicks([]), []);
});

test("debuts: top 6 by cost, by first use", () => {
  const ms = Array.from({ length: 10 }, (_, i) => model(`m${i}`, 1, i, null, at(12 - i)));
  const d = debuts(ms);
  assert.equal(d.length, 6);
  assert.deepEqual(d.map((m) => m.model), ["m9", "m8", "m7", "m6", "m5", "m4"]);
});

test("habits and phrases under 20 are noise", () => {
  assert.deepEqual(topHabit([{ name: "question", count: 900 }, { name: "continue", count: 140 }, { name: "thanks", count: 300 }]), { name: "thanks", count: 300 });
  assert.equal(topHabit([{ name: "continue", count: 14 }, { name: "question", count: 90 }]), null);
  assert.deepEqual(phrasesWorth([{ name: "a", count: 14 }, { name: "b", count: 20 }, { name: "c", count: 90 }]).map((p) => p.name), ["c", "b"]);
});

test("small numbers", () => {
  assert.equal(perDay(900, 30), 30);
  assert.equal(perDay(900, 0), 0);
  const s = shares([{ name: "a", count: 6 }, { name: "b", count: 3 }, { name: "c", count: 1 }], 2);
  assert.deepEqual(s, [{ name: "a", share: 0.6 }, { name: "b", share: 0.3 }, { name: "other", share: 0.1, other: true }]);
});

test("ringRays: one ray per day, sqrt scale", () => {
  const r = ringRays([{ date: "2026-01-01", tokens: 100 }, { date: "2026-12-31", tokens: 400 }, { date: "2025-12-31", tokens: 9999 }], 2026);
  assert.equal(r.rays.length, 365);
  assert.equal(r.active, 2);
  assert.equal(r.rays[364], 1);
  assert.equal(r.rays[0], 0.5);
  assert.equal(ringRays([], 2028).rays.length, 366);
});

test("starField: sqrt brightness, null when empty", () => {
  const f = starField([{ weekday: 0, hour: 23, requests: 400 }, { weekday: 6, hour: 9, requests: 100 }]);
  assert.equal(f?.[0][23], 1);
  assert.equal(f?.[6][9], 0.5);
  assert.equal(starField([]), null);
  assert.ok(isNightHour(23) && isNightHour(3) && !isNightHour(6) && !isNightHour(21));
});

test("downsample keeps the cliff", () => {
  const pts: [number, number][] = Array.from({ length: 2000 }, (_, i) => [i, i < 1000 ? i : i - 990]);
  const d = downsample(pts, 400);
  assert.ok(d.length <= 400);
  assert.ok(d.every((p, i) => i === 0 || p[0] > d[i - 1][0]));
  assert.ok(cliffs(d).length === 1);
  assert.deepEqual(downsample([[0, 1], [1, 2]]), [[0, 1], [1, 2]]);
});

test("personaPalette: night is cool, layers follow A/M/T", () => {
  assert.equal(personaPalette("ANMV").night, true);
  assert.equal(personaPalette("ANMV").layers, 4);
  assert.equal(personaPalette("HDST").night, false);
  assert.equal(personaPalette("HDST").layers, 1);
});

test("shortSpan: a few weeks is short, a year is not", () => {
  const now = new Date(2026, 11, 9).getTime();
  assert.equal(shortSpan(new Date(2026, 11, 1).getTime(), 2026, now), true);
  assert.equal(shortSpan(new Date(2026, 2, 9).getTime(), 2026, now), false);
  assert.equal(shortSpan(null, 2026, now), false);
});
