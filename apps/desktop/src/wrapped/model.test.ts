import { collectible, posterAmount } from "./collection.ts";
import { completeToolSeries, recoverFolded, habitsOfYear, calendar, contrast, crossover, order, reversal, roster, shifts, timeline, type Player } from "./lineup.ts";
import type { BreakdownRow, SeriesGroup, YearWrapped } from "@tokencup/contract";
import { test } from "node:test";
import assert from "node:assert/strict";
import { scanCoverage, hasAnnualActivity, wordHighlight, purchasingPower, firstImportCount, storyReady, timeCapsule, openingDays, focusHours, halfVolume, measuredCode, capturedLate, cliffs, debuts, downsample, isNightHour, multiDevice, perDay, personaPalette, phrasesWorth, shortSpan, ringRays, shares, staffPicks, starField, topHabit, topModels } from "./model.ts";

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

test("missing measurements cannot choose a persona, but zero is a measured result", () => {
  const axes = ["autonomy", "hours", "parallel", "verbosity"].map((id, i) => ({ id, value: 0, score: 0, letter: "HDST"[i] }));
  assert.equal(measuredCode({ code: "HDST", axes }), "HDST");
  assert.equal(measuredCode({ code: "HDST", axes: axes.slice(1) }), "");
  assert.equal(measuredCode({ code: "HDST", axes: axes.map(a => a.id === "hours" ? { ...a, value: null } : a) }), "");
  assert.equal(measuredCode(null), "");
});

test("the half-volume milestone counts distinct active dates and skips sparse years", () => {
  assert.equal(halfVolume([0, 1, 1, 1, 1, 1, 1]), null);
  assert.deepEqual(halfVolume([1, 1, 1, 1, 1, 1, 6]), { count: 1, active: 7, share: 0.5 });
  assert.deepEqual(halfVolume([1, 1, 3, 1, 0, 1, 2, 1]), { count: 2, active: 7, share: 0.5 });
  const cells = [1, 1, 1, 1, 1, 1, 3, 3].map((tokens, i) => ({ date: "2026-01-0" + Math.min(i + 1, 7), tokens }));
  assert.deepEqual(ringRays(cells, Y).half, { count: 1, active: 7, share: 0.5 });
});

test("focus hours cross midnight and skip ties and tiny samples", () => {
  const hours = new Array(24).fill(0);
  hours[23] = 8;
  hours[0] = 6;
  hours[1] = 4;
  assert.equal(focusHours(hours), null);
  hours[9] = 2;
  assert.deepEqual(focusHours(hours), { start: 23, end: 2, share: 0.9 });
  assert.equal(focusHours(new Array(24).fill(3)), null);
});

test("early highlights use only the selected year and never present empty days as activity", () => {
  const cells = ["2026-02-01", "2026-01-01", "2025-12-31", "2026-02-12"].map((date, i) => ({ date, requests: [2, 5, 10, 0][i], tokens: [40, 30, 500, 0][i] }));
  assert.deepEqual(openingDays(cells, Y), { first: cells[1], last: cells[0], peak: cells[0], active: 2, tokens: 70, requests: 7 });
  assert.equal(openingDays(cells, 2024), null);
});

test("time capsule compares strictly with preceding token days in the same year", () => {
  const sample = [2, 3, 1, 6, 0, 13, 4, 5, 1].map((tokens, i) => ({ date: '2026-01-0' + (i+1), tokens }));
  assert.deepEqual(timeCapsule([...sample, { date: '2025-12-31', tokens: 1 }].reverse(), Y),
    { n: 4, date: '2026-01-06', tokens: 13, first: '2026-01-01', sum: 12 });
  assert.equal(timeCapsule(sample.slice(0, 8), Y), null);
  assert.equal(timeCapsule(sample.map(d => ({ ...d, tokens: Math.min(6, d.tokens) })), Y), null);
});

test("only complete or legacy reports unlock the story", () => {
  assert.equal(storyReady(undefined), false);
  assert.equal(storyReady({transcriptsPending: true}), false);
  assert.equal(storyReady({transcriptsPending: false}), true);
  assert.equal(storyReady({transcriptsPending: null}), true);
  assert.equal(storyReady({}), true);
});

test("first import blocks a competing log scan even before the first event", () => {
  assert.equal(firstImportCount(), null);
  assert.equal(firstImportCount({ syncing: true, sources: [] }), 0);
  const sources = [{ lastSyncMs: null, eventsTotal: 7 }, { lastSyncMs: null, eventsTotal: 35 }];
  assert.equal(firstImportCount({ syncing: true, sources }), 42);
  assert.equal(firstImportCount({ syncing: false, sources }), null);
  assert.equal(firstImportCount({ syncing: true, sources: [...sources, { lastSyncMs: 123, eventsTotal: 5 }] }), 47);
  const done = [{ lastSyncMs: 123, eventsTotal: 5 }, { ...sources[0], detected: false, eventsTotal: 0 }];
  assert.equal(firstImportCount({ syncing: true, sources: done }), null);
  assert.equal(firstImportCount({ syncing: true, sources: done }, true), 5);
  assert.equal(firstImportCount({ syncing: false, sources: done }, true), null);
});

const player = (key: string, requests: number, output: number, sessions = 10): Player =>
  ({ key, requests, output, sessions, harness: null, cost: 0 });

test("race requires a real change of leader and rejects ties", () => {
  const a = player("a", 80, 100), b = player("b", 40, 300);
  assert.equal(reversal([a,b], [])?.ratio, 3);
  assert.equal(reversal([a,{...b, requests: 80}], []), null);
  assert.equal(reversal([a,{...b, output: 100}], []), null);
  assert.equal(reversal([], [a,b])?.winner.key, "b");
  assert.equal(reversal([a,b], [])?.by, "output");
});

test("one tool falls back to models and never promotes a combined other row", () => {
  const r = roster({ recap: { byHarness: [], byModel: [{ key: "__other__", requests: 900, tokens: {output: 100} }] },
    models: [model("first", 22, 0, null, 5), model("last", 42, 0, null, 10)] } as unknown as YearWrapped);
  assert.deepEqual(r.entrants.map(p=>p.key), ["last","first"]);
  assert.deepEqual(order(r.models,"depth"),[]);
  assert.equal(contrast(r.models), null);
  assert.equal(contrast([player("a",80,5),player("b",40,3)])?.ratio,2);
  assert.equal(contrast([player("a",80,5),player("b",40,3,1)]),null);
});

test("timeline detects a close same-family handoff but not overlapping versions", () => {
  const from = {...model("gpt-6.2-astra",24,5,null,at(8)),lastUsedMs:at(10)};
  const to = model("gpt-6.3-astra",54,3,null,at(10)+12*3600000);
  assert.equal(timeline([to,from]).handoff.gap,12*3600000);
  assert.equal(timeline([to,{...from,lastUsedMs:at(11)}]).handoff,undefined);
  assert.equal(timeline([{...to,model:"another"},from]).handoff,undefined);
});

const group = (key:string, entries:number[][]) => ({ key, points: entries.map(([startMs,requests])=>({startMs,requests})) } as SeriesGroup);
test("monthly leaders, returnees and first-month winners use calendar days, exclude other", () => {
  const groups = [group("old",[[at(1),100],[at(2),1],[at(4),50]]),group("new",[[at(2),110],[at(4),50]]),group("other",[[at(1),9000]])];
  const data = calendar(groups,Y);
  assert.deepEqual(data.leaders.slice(0,4).map(x=>x?.name),["old","new",undefined,undefined]);
  assert.equal(data.instant?.name,"new");
  assert.equal(data.turnover?.drop,0.99);
  assert.equal(calendar(groups,Y,at(2,7)).turnover,undefined);
  assert.equal(data.returnee?.gap,58);
  assert.deepEqual(crossover(groups),{at:at(2),tools:2});
});
test("shift winners need a comparison, a minimum sample, and separate time bands", () => {
  const clock = (name:string,hour:number,weekday:number) => ({name,cells:[{weekday,hour,requests:60,costUsd:0}]});
  const x = shifts([clock("AM",3,6),clock("PM",14,4),clock("Sat",12,5)]);
  assert.equal(x.night?.name,"AM");
  assert.equal(x.work?.name,"PM");
  assert.equal(shifts([clock("only",1,1)]).night,undefined);
});

test("the cover waits for all charts, even if the transcript scan finished", () => {
  for (let i = 0; i < 3; i++) assert.equal(storyReady({}, ...[0, 1, 2].map(n => n === i)), false);
  assert.equal(storyReady({}, false, false, false), true);
});
test("annual habits skip insufficient evidence, ties, sparse months and gaps", () => {
  const w = { recap: { requests: 200, sessions: 8, activeDays: 21, byModel: [], byHarness: [] }, weekendShare: 0,
    models: [model("A", 160, 0, null, at(1))] } as unknown as YearWrapped;
  const g = [group("A", [[at(1), 40], [at(2), 40], [at(4), 40], [at(6), 40]]),
    group("B", [[at(3), 40], [at(4), 40], [at(5), 10]])];
  const x = { ...calendar(g, Y), ...shifts([]), together: null, mixedDays: { active: 4, count: 4 } };
  const h = habitsOfYear(w, x);
  assert.deepEqual(h?.swaps, { count: 1, total: 2 });
  assert.equal(h?.mixed, undefined);
  assert.equal(h?.depth, 25);
  assert.equal(h?.model, 0.8);
  assert.equal(h?.weekend, 0);
  assert.equal(habitsOfYear({ ...w, recap: { ...w.recap, activeDays: 3 } }, null), null);
});
test("price illustrations count whole objects and bound large collections without losing the remainder", () => {
  assert.equal(purchasingPower(4.99), null);
  assert.equal(purchasingPower(Infinity), null);
  assert.equal(purchasingPower(29)?.item, "coffee");
  assert.equal(purchasingPower(299)?.item, "headset");
  assert.equal(purchasingPower(10500)?.drawings, 10);
  for (const price of [20500, 5000000, 124000, 195, 67890]) {
    const p = purchasingPower(price)!;
    assert.ok(p.drawings <= 20);
    assert.equal(p.drawings * p.bundle + p.rest, Math.floor(price / p.price));
  }
});

test("a frequent short message qualifies even without a recognized habit, without exposing its text in the title", () => {
  const w = { habits: [], prompts: 120, topPhrases: [{ name: "try once more", count: 23 }] };
  assert.deepEqual(wordHighlight(w), { name: "", count: 120 });
  assert.equal(wordHighlight({ ...w, topPhrases: [] }), null);
});

test("automatic illustrations pick memorable scales and never overspend the API equivalent", () => {
  assert.equal(purchasingPower(2000)?.item, "mac");
  assert.equal(purchasingPower(10_400)?.item, "phone");
  assert.equal(purchasingPower(50_400)?.item, "car");
  assert.deepEqual(purchasingPower(50_400)?.extra, { item: "mac", price: 2000, count: 5 });
  for (const amount of [5, 49, 50, 195, 201, 999, 1600, 2113, 3575, 10_000, 18_500, 39_900, 40_000, 68_000, 3e6]) {
    const p = purchasingPower(amount)!;
    assert.ok(p.drawings + (p.extra?.count ?? 0) <= 20);
    assert.ok(p.count * p.price + (p.extra ? p.extra.count * p.extra.price : 0) <= amount);
  }
});

test("each measured four-axis combination owns one distinct collectible", () => {
  const slots = new Set<number>();
  for (const a of "AH") for (const b of "ND") for (const c of "MS") for (const d of "VT") {
    const entry = collectible(a + b + c + d);
    assert.ok(entry && entry.zh && entry.en);
    slots.add(entry.index);
  }
  assert.equal(slots.size, 16);
  assert.equal(collectible(""), null);
  assert.equal(collectible("ABCD"), null);
});

test("print amounts use Chinese magnitudes and compact English units without changing the total", () => {
  assert.deepEqual(posterAmount(38_130_000_000, true), { number: "381.3", suffix: "亿" });
  assert.deepEqual(posterAmount(38_130_000_000, false), { number: "38.13", suffix: "B" });
  assert.deepEqual(posterAmount(75, true), { number: "75", suffix: "" });
});

test("empty years stay closed, transcript-only history is valid", () => {
  const w = { recap: { requests: 0, sessions: 0, activeDays: 0, tokens: { output: 0 } }, longestSessions: [], prompts: 0 } as unknown as YearWrapped;
  assert.equal(hasAnnualActivity(w), false);
  assert.equal(hasAnnualActivity({ ...w, prompts: 1 }), true);
  assert.equal(hasAnnualActivity({ ...w, recap: { ...w.recap, requests: 2 } }), true);
});

test("most-used model can be free and outside the ten most expensive", () => {
  const entry = (key: string, requests: number, costUsd = 0) =>
    ({ key, requests, costUsd, harness: null, tokens: { output: requests }, sessions: 1 });
  const paid = Array.from({ length: 10 }, (_, i) => entry("paid-" + i, 10, 100));
  const w = { recap: { byHarness: [], requests: 5100, activeDays: 10, favoriteModel: "free",
    byModel: [...paid, entry("__other__", 5000)] } } as unknown as YearWrapped;
  const list = w.recap.byModel;
  const rows = [...paid, entry("free", 5000)] as unknown as BreakdownRow[];
  assert.equal(recoverFolded(list, "model"), undefined);
  assert.equal(recoverFolded(list, "model", rows.slice(1)), undefined);
  assert.equal(recoverFolded(list, "model", rows.map(r => ({ ...r, requests: r.requests + 1 }))), undefined);
  assert.deepEqual(roster(w).models, []);
  const omitted = recoverFolded(list, "model", rows);
  const { models } = roster(w, omitted);
  assert.equal(models[0].key, "free");
  assert.equal(models[0].requests, 5000);
  assert.equal(habitsOfYear(w, { ...calendar([], Y), ...shifts([]), together: null, omitted })?.modelKey, "free");
  assert.equal(reversal([], [models[0], player("paid", 50, 5, 20)]), null);
});

test("folded tool history cannot claim an exact multi-tool day count", () => {
  const tools = [player("codex", 10, 1), player("kimi", 20, 1)];
  const known = group("codex", [[at(1), 10]]);
  assert.deepEqual(completeToolSeries(tools, [known, group("other", [[at(1), 20]])]), []);
  assert.deepEqual(completeToolSeries(tools, [known, group("kimi", [[at(1), 18]])]), []);
  assert.equal(completeToolSeries(tools, [known, group("kimi", [[at(1), 20]])]).length, 2);
});

test("scan coverage ignores stale events and only reaches 100 when all files settle", () => {
  const w = { year: 2026, generatedMs: 101, transcriptsPending: true } as YearWrapped;
  const p = { year: 2026, generatedMs: 101, doneFiles: 10, reusedFiles: 8, totalFiles: 20, doneBytes: 300, totalBytes: 400, remainingMs: 2101 };
  assert.equal(scanCoverage(w, p)?.percent, 75);
  assert.equal(scanCoverage(w, p)?.seconds, 3);
  assert.equal(scanCoverage(w, { ...p, generatedMs: 100 }), null);
  assert.equal(scanCoverage(w, { ...p, year: 2025 }), null);
  assert.equal(scanCoverage({ ...w, transcriptsPending: false }, p), null);
  assert.equal(scanCoverage(w, { ...p, doneBytes: 400 })?.percent, 99);
  assert.equal(scanCoverage(w, { ...p, doneFiles: 20 })?.percent, 100);
  assert.equal(scanCoverage(w, { ...p, doneBytes: 0, totalBytes: 0 })?.percent, 50);
});
