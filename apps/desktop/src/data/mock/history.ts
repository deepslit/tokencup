import type { HistorySource } from "@tokencup/contract";
import { DAY } from "@/lib/range";
import { BOOT } from "./generator";

/**
 * History sources mock (docs/design/HISTORY-SOURCES.md, contract 0.16.0): one source per status.
 *   cc-switch      imported, sessions (rank 2)
 *   magpie         off (switched off by the user)
 *   token-monitor  importing → imported a few seconds after launch (progress events)
 *   tokentracker   imported, time buckets (rank 5, only the shortfall)
 *   codeburn       unsupported (unknown cache version)
 *   claude-monitor error
 *   ccusage, tokscale  nothing_to_import (read the harness logs at query time)
 *   codexbar       not detected (macOS only)
 * Switch state persists in localStorage like the real `AppSettings.historySources`.
 */
const KEY = "tokencup.mock.historyOff";
const off = (): Set<string> => {
  try {
    return new Set(JSON.parse(localStorage.getItem(KEY) ?? '["magpie"]') as string[]);
  } catch {
    return new Set(["magpie"]);
  }
};

const IMPORT_MS = 6_000;
const base = (o: Partial<HistorySource> & Pick<HistorySource, "id" | "name" | "status" | "rank">): HistorySource => ({
  detected: true,
  enabled: true,
  harnesses: [],
  fromMs: null,
  toMs: null,
  units: 0,
  importedUnits: 0,
  duplicateUnits: 0,
  unit: "session",
  importedEvents: 0,
  importedCostUsd: 0,
  lastReadMs: BOOT,
  note: null,
  ...o,
});

export function historySources(now = Date.now()): HistorySource[] {
  const disabled = off();
  const progress = Math.min(1, (now - BOOT) / IMPORT_MS);
  const list: HistorySource[] = [
    base({
      id: "cc-switch",
      name: "cc-switch",
      status: "imported",
      rank: 2,
      harnesses: ["claude", "codex", "antigravity", "kimi"],
      fromMs: BOOT - 52 * DAY,
      toMs: BOOT - 10 * DAY,
      units: 3_647,
      importedUnits: 3_418,
      duplicateUnits: 229,
      importedEvents: 74_213,
      importedCostUsd: 2_357.4,
    }),
    base({
      id: "magpie",
      name: "magpie",
      status: "imported",
      rank: 2,
      harnesses: ["claude", "codex"],
      fromMs: BOOT - 30 * DAY,
      toMs: BOOT - 2 * DAY,
      units: 412,
      importedUnits: 38,
      duplicateUnits: 374,
      importedEvents: 2_105,
      importedCostUsd: 61.2,
    }),
    base({
      id: "token-monitor",
      name: "Token Monitor",
      status: progress < 1 ? "importing" : "imported",
      rank: 3,
      harnesses: ["claude", "codex", "gemini"],
      fromMs: BOOT - 75 * DAY,
      toMs: BOOT - DAY,
      units: 960,
      importedUnits: Math.round(140 * progress),
      duplicateUnits: Math.round(820 * progress),
      importedEvents: Math.round(9_870 * progress),
      importedCostUsd: 188.6 * progress,
      lastReadMs: progress < 1 ? null : BOOT + IMPORT_MS,
    }),
    base({
      id: "tokentracker",
      name: "TokenTracker",
      status: "imported",
      rank: 5,
      unit: "bucket",
      harnesses: ["claude", "codex", "opencode"],
      fromMs: BOOT - 40 * DAY,
      toMs: BOOT - 3 * DAY,
      units: 1_460,
      importedUnits: 212,
      duplicateUnits: 1_248,
      importedEvents: 212,
      importedCostUsd: 23.9,
    }),
    base({ id: "codeburn", name: "codeburn", status: "unsupported", rank: 5, unit: "bucket", harnesses: ["claude", "codex"], note: "daily-cache.v7.json：未知的缓存格式，已跳过" }),
    base({ id: "claude-monitor", name: "Claude-Code-Usage-Monitor", status: "error", rank: 4, harnesses: ["claude"], note: "usage.json 不是有效的 JSON" }),
    base({ id: "ccusage", name: "ccusage", status: "nothing_to_import", rank: 5, harnesses: ["claude", "codex"], lastReadMs: null }),
    base({ id: "tokscale", name: "tokscale", status: "nothing_to_import", rank: 5, harnesses: ["claude", "codex", "gemini"], lastReadMs: null }),
    base({ id: "codexbar", name: "CodexBar", detected: false, status: "nothing_to_import", rank: 5, harnesses: ["codex"], lastReadMs: null }),
  ];
  // off removes the imported rows: nothing imported, the units found stay
  return list.map((s) =>
    disabled.has(s.id) && s.status !== "nothing_to_import" && s.status !== "unsupported"
      ? { ...s, enabled: false, status: "off", importedUnits: 0, duplicateUnits: 0, importedEvents: 0, importedCostUsd: 0 }
      : s,
  );
}

export function setHistoryEnabled(id: string, enabled: boolean): HistorySource[] {
  const s = off();
  if (enabled) s.delete(id);
  else s.add(id);
  localStorage.setItem(KEY, JSON.stringify([...s]));
  return historySources();
}

export const ccSwitchImported = () => !off().has("cc-switch");

/** ms until the importing source finishes (0 = done): the mock emits progress until then. */
export const importLeftMs = (now = Date.now()) => Math.max(0, BOOT + IMPORT_MS - now);
