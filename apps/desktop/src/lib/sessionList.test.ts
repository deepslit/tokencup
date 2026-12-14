import assert from "node:assert/strict";
import { test } from "node:test";
import { historyUrl, PAGE_SIZE, sessionKey, sessionPage, sessionWindow } from "./sessionList.ts";

test("page size is fixed, the lookahead is never duplicated or reported as the total", () => {
  for (const size of [0, 1, 59, 60, 61, 88, 120, 600, 1001]) {
    const all = Array.from({ length: size }, (_, i) => i);
    const seen: number[] = [];
    for (let page = 0; ; page++) {
      const { offset, limit } = sessionPage(page);
      assert.equal(limit, PAGE_SIZE + 1);
      const view = sessionWindow(all.slice(offset, offset + limit), page);
      assert.equal(view.first, size ? seen.length + 1 : 0);
      seen.push(...view.rows);
      assert.equal(view.last, seen.length);
      assert.equal(view.hasNext, seen.length < size);
      if (!view.hasNext) break;
    }
    assert.deepEqual(seen, all);
  }
});

test("session identity separates tools and devices even for identical IDs", () => {
  const row = { harness: "codex" as const, sessionId: "same:1" };
  assert.equal(sessionKey(row), sessionKey({ ...row, deviceId: null }));
  assert.notEqual(sessionKey(row), sessionKey({ ...row, harness: "claude" }));
  assert.notEqual(sessionKey(row), sessionKey({ ...row, deviceId: "remote" }));
});

test("project links carry only the intended filters and the exact session identity", () => {
  const prior = new URLSearchParams("span=365d&sub=a%2Bb&s=previous&q=stale");
  const next = new URL(historyUrl(prior, "a/b", { harness: "codex", sessionId: "now & then", deviceId: "remote" }), "https://local.invalid");
  assert.deepEqual(Object.fromEntries(next.searchParams), { project: "a/b", span: "365d", sub: "a+b", session: "now & then", h: "codex", device: "remote" });
  assert.equal(prior.get("s"), "previous");
});
