import type { HistorySource } from "@tokencup/contract";

/* History sources (contract 0.16.0). The event itself is DataSource.onHistoryUpdated (useBackendEvents). */

/** A source that brings rows of its own (has a switch); the others are only reported. */
export const importsRows = (s: HistorySource) => s.status !== "nothing_to_import" && s.status !== "unsupported";

/* ── "seen" for the discovery notices: per set of detected sources, so a newly found tool shows again ── */
const SEEN_KEY = "tokencup.historyDiscoverySeen";
export const historyKey = (list: HistorySource[] | null | undefined) =>
  (list ?? [])
    .filter((s) => s.detected)
    .map((s) => s.id)
    .sort()
    .join("+");
export const historySeen = (key: string) => localStorage.getItem(SEEN_KEY) === key;
export const markHistorySeen = (key: string) => key && localStorage.setItem(SEEN_KEY, key);