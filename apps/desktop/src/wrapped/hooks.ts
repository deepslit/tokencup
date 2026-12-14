import type { WrappedSession, YearWrapped } from "@tokencup/contract";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { source } from "@/data/source";

/** Not under "usage": the scan is cached per year and must not re-run on every usage event. */
const key = (y: number) => ["wrapped", y] as const;

/**
 * The year's report. Since 0.26.2 it can come back with `transcriptsPending` (the database part, at once) and the full
 * report follows by `wrapped://updated` (useWrappedUpdatedEvent). A pending answer never replaces a complete one that
 * the event already delivered.
 */
export function useYearWrapped(year: number, enabled = true) {
  const qc = useQueryClient();
  return useQuery({
    queryKey: key(year),
    queryFn: async () => {
      const w = await source().getYearWrapped({ year });
      const cur = qc.getQueryData<YearWrapped>(key(year));
      if (w.transcriptsPending && cur && !cur.transcriptsPending) return cur;
      return cur?.agent && cur.agent.importedMs > (w.agent?.importedMs ?? 0) ? { ...w, agent: cur.agent } : w;
    },
    // The completion event can arrive after the user left the story.
    // A partial report must be checked again on the next visit.
    staleTime: (query) => query.state.data?.transcriptsPending ? 0 : Infinity,
    enabled,
  });
}

/** `wrapped://updated`: the background transcript scan finished; the payload replaces the cached report. */
export function useWrappedUpdatedEvent(year: number, enabled = true) {
  const qc = useQueryClient();
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    // optional in the contract (older backends never send it): nothing to listen to then
    const off = source().onWrappedUpdated?.((w) => {
      if (!active || w.year !== year) return;
      qc.setQueryData<YearWrapped>(key(year), (current) =>
        current?.agent && current.agent.importedMs > (w.agent?.importedMs ?? 0) ? { ...w, agent: current.agent } : w);
    });
    return () => { active = false; void off?.then((f) => f(), () => {}); };
  }, [qc, year, enabled]);
}

/** Dev-only timing of the visuals' reads (the perf report asks for it); nothing in production builds. */
async function timed<T>(label: string, f: () => Promise<T>): Promise<T> {
  if (!import.meta.env.DEV) return f();
  const t0 = performance.now();
  const out = await f();
  console.debug(`[wrapped] ${label} ${Math.round(performance.now() - t0)} ms`);
  return out;
}
const yearRange = (y: number) => ({ fromMs: new Date(y, 0, 1).getTime(), toMs: new Date(y + 1, 0, 1).getTime() });

/** The year ring's data: tokens per day, all devices. Read once per open (cached for the session). */
export const useWrappedHeatmap = (year: number, enabled: boolean) =>
  useQuery({ queryKey: [...key(year), "heatmap"], queryFn: () => timed("get_heatmap", () => source().getHeatmap({ year, scope: null })), staleTime: Infinity, enabled });

/** The star field's data: the 7×24 rhythm of the year, all devices. */
export const useWrappedRhythm = (year: number, enabled: boolean) =>
  useQuery({ queryKey: [...key(year), "rhythm"], queryFn: () => timed("get_rhythm", () => source().getRhythm({ range: yearRange(year), scope: null })), staleTime: Infinity, enabled });

/** At most this many request pages (500 each) for the mountain ridge; a longer session is drawn from its start. */
const RIDGE_PAGES = 40;

/**
 * The mountain ridge: `contextTokens` per request of one session (this device), oldest first, paged by cursor.
 * Null when the backend has no request log or the requests carry no context size.
 */
export const useSessionRidge = (s: WrappedSession | undefined, enabled: boolean) =>
  useQuery({
    // Switching keys drops the active observer and aborts its paging loop.
    queryKey: enabled ? ["wrapped", "ridge", s?.sessionId ?? "", s?.startedMs, s?.endedMs] : ["wrapped", "ridge", "paused"],
    enabled: enabled && !!s,
    staleTime: Infinity,
    queryFn: ({ signal }) =>
      timed("get_requests (ridge)", async () => {
        const get = source().getRequests;
        if (!get || !s) return null;
        const range = { fromMs: s.startedMs - 60_000, toMs: s.endedMs + 60_000 };
        const pts: [number, number][] = [];
        let cursor: string | null = null;
        const seen = new Set<string>();
        for (let page = 0; page < RIDGE_PAGES; page++) {
          if (signal.aborted) return null;
          const r = await get({ query: { range, sessionId: s.sessionId, sort: "oldest", limit: 500, offset: 0, cursor } });
          for (const row of r.rows) if (row.contextTokens != null && row.contextTokens > 0) pts.push([row.tsMs, row.contextTokens]);
          cursor = r.nextCursor;
          if (!cursor || seen.has(cursor)) break;
          seen.add(cursor);
        }
        return pts.length >= 2 ? pts : null;
      }),
  });

export function useWrappedAgentPrompt() {
  return useMutation({
    gcTime: 0,
    mutationFn: async (a: { year: number; language: string }) => {
      try {
        return await source().getWrappedAgentPrompt(a);
      } catch (error) {
        throw new Error(/still scanning|scan still running/i.test(String(error)) ? "Scanning" : "Unavailable");
      }
    },
  });
}

/** A pasted document is transient input. Keep only validated insights in the report. */
export function useImportAgent(year: number) {
  const qc = useQueryClient();
  const pending = useRef(false);
  const [busy, setBusy] = useState(false);
  return {
    busy,
    async run(json: string | null, onDone: () => void, onError: () => void) {
      if (pending.current) return;
      pending.current = true;
      setBusy(true);
      try {
        const agent = await source().importWrappedAgent({ year, json });
        qc.setQueryData<YearWrapped>(key(year), (w) => w && (!w.agent || w.agent.importedMs <= agent.importedMs) ? { ...w, agent } : w);
        onDone();
      } catch {
        onError();
      } finally {
        pending.current = false;
        setBusy(false);
      }
    },
  };
}

/** The import event has no year. Reread the selected year as the contract
 * specifies, so a watcher for an earlier story cannot overwrite this one. */
export function useAgentImportedEvent(year: number, enabled = true) {
  const qc = useQueryClient();
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    const off = source().onWrappedAgentImported(() => {
      if (active) void qc.invalidateQueries({ queryKey: key(year), exact: true });
    });
    return () => { active = false; void off.then((f) => f(), () => {}); };
  }, [qc, year, enabled]);
}
