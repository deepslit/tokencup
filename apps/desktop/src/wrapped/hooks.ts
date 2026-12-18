import { hasAnnualActivity } from "./model";
import { completeToolSeries, calendar, crossover, toolDays, recoverFolded, roster, shifts, type Extras } from "./lineup";
import type { HeatmapCell, WrappedSession, YearWrapped } from "@tokencup/contract";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { qk } from "@/data/queries";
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
      const before = qc.getQueryData<YearWrapped>(key(year));
      const refresh = !!before && !before.transcriptsPending && !hasAnnualActivity(before);
      const w = await timed("get_year_wrapped", () => source().getYearWrapped({ year, refresh }));
      const cur = qc.getQueryData<YearWrapped>(key(year));
      if (w.transcriptsPending && cur && !cur.transcriptsPending && cur !== before) return cur;
      return cur?.agent && cur.agent.importedMs > (w.agent?.importedMs ?? 0) ? { ...w, agent: cur.agent } : w;
    },
    // Re-check the backend fingerprint once per visit. Never start a scan
    // from dashboard usage events or a mere focus change.
    refetchOnMount: "always",
    refetchOnWindowFocus: false,
    // The completion event can arrive after the user left the story.
    // A partial report must be checked again on the next visit.
    staleTime: (query) => query.state.data?.transcriptsPending ? 0 : Infinity,
    enabled,
  });
}

/** `wrapped://updated`: the background transcript scan finished; the payload replaces the cached report. */
export function useWrappedUpdatedEvent(year: number, enabled = true, onReady?: (year: number) => void) {
  const qc = useQueryClient();
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    // optional in the contract (older backends never send it): nothing to listen to then
    const off = source().onWrappedUpdated?.((w) => {
      if (!active || w.year !== year || !qc.getQueryState(key(year))) return;
      qc.setQueryData<YearWrapped>(key(year), (current) =>
        current?.agent && current.agent.importedMs > (w.agent?.importedMs ?? 0) ? { ...w, agent: current.agent } : w);
      if (hasAnnualActivity(w)) onReady?.(year);
    });
    return () => { active = false; void off?.then((f) => f(), () => {}); };
  }, [qc, year, enabled, onReady]);
}

/** Dev-only timing of the visuals' reads (the perf report asks for it); nothing in production builds. */
async function timed<T>(label: string, f: () => Promise<T>): Promise<T> {
  if (!import.meta.env.DEV) return f();
  const t0 = performance.now();
  const out = await f();
  console.debug(`[wrapped] ${label} ${Math.round(performance.now() - t0)} ms`);
  return out;
}
/** Prepare only small, derived highlights. No event rows, project roots or
 * per-hour response arrays are retained in the report cache. Do not fan out
 * concurrent database readers while the transcript worker is running. */
export function useLineup(w: YearWrapped | undefined, enabled: boolean) {
  return useQuery({
    queryKey: [...key(w?.year ?? 0), "lineup", w?.generatedMs],
    enabled: enabled && !!w,
    staleTime: Infinity,
    retry: false,
    queryFn: async ({ signal }): Promise<Extras | null> => {
      if (!w || !w.recap.requests) return null;
      const api = source();
      const range = w.recap.range;
      // Optional dimensions vary with the installed backend. Never replace
      // a missing statistic with a guess or compare only successful reads.
      const optional = async <T,>(read: () => Promise<T>) => {
        signal.throwIfAborted();
        try { return await read(); } catch { return undefined; }
      };
      const daily = async (groupBy: "model" | "harness") => {
        const series = await optional(() => api.getSeries!({ range, groupBy, bucket: "day", scope: null }));
        return series?.bucket === "day" ? series.groups ?? [] : [];
      };
      const omitted = [];
      for (const by of ["model", "harness"] as const) {
        const list = by === "model" ? w.recap.byModel : w.recap.byHarness;
        if (!api.getBreakdown || !list.some(r => r.key === "__other__")) continue;
        const rows = await optional(() => api.getBreakdown!({ range, by, scope: null }));
        omitted.push(...(recoverFolded(list, by, rows) ?? []));
      }
      const { models, tools } = roster(w, omitted);
      const modelKeys = new Set(models.map(m => m.key));
      const modelSeries = api.getSeries && models.length ? await daily("model") : [];
      const history = calendar(modelSeries.filter(g => modelKeys.has(g.key)), w.year, w.generatedMs);
      const groups = api.getSeries && tools.length >= 2 ? await daily("harness") : [];
      // A folded "other" group makes exact counts and record days unknowable.
      const toolSeries = completeToolSeries(tools, groups);
      const together = crossover(toolSeries);
      const dates = toolDays(toolSeries);
      const mixedDays = { count: [...dates.values()].filter(set => set.size > 1).length, active: dates.size };
      const projects = api.getBreakdown && tools.length >= 2
        ? await optional(() => api.getBreakdown!({range, by: "project", scope: null})) : [];
      const top = projects?.filter(p => p.key && !["__other__", "other", "unknown", "__unknown__"].includes(p.key) && p.harnesses.length > 1)
        .sort((a,b) => b.harnesses.length - a.harnesses.length || b.requests - a.requests)[0];
      const candidates = models.slice(0, 3);
      const clocks = [];
      if (candidates.length >= 2) {
        for (const model of candidates) {
          const cells = await optional(() => api.getRhythm({ range, scope: { devices: [], model: model.key } }));
          if (!cells?.some(cell => cell.requests > 0)) break;
          clocks.push({ name: model.key, cells });
        }
      }
      return { ...history, omitted, together, mixedDays, ...shifts(clocks.length === candidates.length ? clocks : []),
        project: top ? {name: top.label, tools: top.harnesses.length} : undefined };
    },
  });
}

/** Reuse a fresh, unfiltered dashboard year. Do not subscribe the story
 * itself to subsequent live dashboard invalidations. */
export function useWrappedHeatmap(year: number, enabled: boolean, generation?: number) {
  const qc = useQueryClient();
  return useQuery({
    queryKey: [...key(year), "heatmap", generation],
    initialData: () => {
      const state = qc.getQueryState<HeatmapCell[]>(qk.heatmap(year));
      return state && !state.isInvalidated && Date.now() - state.dataUpdatedAt < 30_000 ? state.data : undefined;
    },
    retry: false, retryOnMount: false, refetchOnWindowFocus: false,
    queryFn: () => timed("get_heatmap", () => source().getHeatmap({ year, scope: null })),
    staleTime: Infinity,
    enabled,
  });
}

/** At most this many request pages (500 each) for the mountain ridge; a longer session is drawn from its start. */
const RIDGE_PAGES = 40;

/** Load the first 500 points independently so a long session can be drawn
 * immediately. Keep only coordinates, never full request rows, in the cache. */
export function useSessionRidge(s: WrappedSession | undefined, enabled: boolean) {
  const queryKey = ["wrapped", "ridge", s?.harness, s?.sessionId, s?.startedMs, s?.endedMs];
  const get = source().getRequests;
  async function read(cursor: string | null) {
    if (!s || !get) return null;
    const range = { fromMs: s.startedMs - 60_000, toMs: s.endedMs + 60_000 };
    const r = await get({ query: { range, sessionId: s.sessionId, sort: "oldest", limit: 500, offset: 0, cursor } });
    const points: [number, number][] = [];
    for (const row of r.rows) if (row.contextTokens != null && row.contextTokens > 0) points.push([row.tsMs, row.contextTokens]);
    return { points, next: r.nextCursor };
  }
  const initial = useQuery({
    retry: false, retryOnMount: false, refetchOnWindowFocus: false,
    queryKey: [...queryKey, "first"],
    enabled: enabled && !!s && !!get,
    staleTime: Infinity,
    queryFn: () => timed("get_requests (first)", () => read(null)),
  });
  const first = initial.data;
  const rest = useQuery({
    retry: false, retryOnMount: false, refetchOnWindowFocus: false,
    queryKey: [...queryKey, "rest", first?.next],
    enabled: enabled && !!first?.next,
    staleTime: Infinity,
    queryFn: ({ signal }) =>
      timed("get_requests (rest)", async () => {
        const points = [...(first?.points ?? [])];
        let cursor = first?.next;
        const seen = new Set<string>();
        while (cursor && !signal.aborted && !seen.has(cursor) && seen.size < RIDGE_PAGES - 1) {
          seen.add(cursor);
          const page = await read(cursor);
          if (!page) break;
          points.push(...page.points);
          cursor = page.next;
        }
        return { points, partial: !!cursor };
      }),
  });
  const points = rest.data?.points ?? first?.points;
  const loading = !!s && !!get && (initial.isPending || (!!first?.next && rest.isPending));
  return { points: points && points.length >= 2 ? points : null, partial: rest.data?.partial ?? !!first?.next, loading };
}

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
