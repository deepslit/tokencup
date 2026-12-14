/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import type { LiveStats } from "@tokencup/contract";
import { liveInterval, liveSpeed, outputSessions, rateText, requestMedianSpeed } from "./live.ts";

const sample = (overrides: Partial<LiveStats> = {}): LiveStats => ({
  tsMs: 300_000, outputTokensPerSec: 13, activeSessions: 5, sessionOutputTokensPerSec: 39,
  tokensPerSecSeries: [13, 13], lastEventMs: 300_000, todayCostUsd: 1, todayTokens: 780,
  outputByHarness: [{ harness: "codex", sessions: 1, outputTokens: 780, lastOutputMs: 291_000 }],
  tightestQuota: null, ...overrides,
});

test("one contributor can produce 13 tok/s while five sessions have recent activity and request p50 is 39", () => {
  assert.equal(liveSpeed(sample()), 13);
  assert.equal(requestMedianSpeed(sample()), 39);
  assert.equal(outputSessions(sample()), 1);
  assert.equal(outputSessions(sample({ outputByHarness: undefined })), null);
  assert.equal(liveInterval(sample()), 5_000);
});

test("throughput below one must never appear as zero, even with no current session", () => {
  const low = liveSpeed(sample({ outputTokensPerSec: 1 / 60, activeSessions: 0 }));
  assert.equal(rateText(low), "<1");
  assert.equal(rateText(0), "0");
  assert.equal(rateText(1.5), "2");
  assert.equal(rateText(null), "—");
  assert.equal(liveSpeed(sample({ outputTokensPerSec: Infinity })), null);
});

test("tool-only activity ages away even if the chart has no output", () => {
  const tool = sample({ outputTokensPerSec: 0, tokensPerSecSeries: [], outputByHarness: [], sessionOutputTokensPerSec: null });
  assert.equal(liveSpeed(tool), 0);
  assert.equal(outputSessions(tool), 0);
  assert.equal(liveInterval(tool), 30_000);
  const idle = { ...tool, activeSessions: 0 };
  assert.equal(liveSpeed(idle), null);
  assert.equal(liveInterval(idle), false);
  assert.equal(liveInterval({ ...idle, refreshPending: true }), 1_250);
  assert.equal(liveInterval(undefined), false);
});
