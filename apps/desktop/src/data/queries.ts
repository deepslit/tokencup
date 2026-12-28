import { setReportZone } from "@/lib/reportTime";
import { liveInterval } from "@/lib/live";
import { pairingQueue } from "@/lib/pairingQueue";
import { QueryClient, useIsMutating, useMutation, useMutationState, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useSyncExternalStore } from "react";
import { createSettingsWriter } from "@/lib/settingsWriter";
import type { AppSettings, SyncStatus, BreakdownBy, DeviceInfo, DeviceScope, Harness, HistorySource, LiveSession, ManualPriceInput, ProviderConfig, ProviderInput, QuotaView, QuotaShareGroup, QuotaWindowKind, RecapPeriod, RequestQuery, SeriesBucket, SessionQuery, TimeRange } from "@tokencup/contract";
import { hasScope, optional, scopeKey as sk } from "@/lib/queryPolicy";
import { subscriptionsChanged } from "@/lib/plans";
import { isViewPinned, withPinned, type Keyed } from "@/lib/accountKeys";
import { isShareQuery, throttledVisible, usageMeta, usageRefresher } from "@/lib/usageRefresh";
import { source } from "./source";

/**
 * gcTime 60 s (default 5 min): pages off screen unmount (KeptPages), so their queries go inactive; their data is
 * dropped a minute later instead of five, which keeps an idle dashboard's heap to what is on screen (PERF-10X.md).
 * Coming back within the minute still renders from the cache; later, one read (< 20 ms) refetches it.
 */
export const queryClient = new QueryClient({
  defaultOptions: {
    // Reads and writes use local IPC, even if the OS reports no internet. A new
    // query key must never inherit clickable rows or totals from another key.
    queries: { staleTime: 30_000, gcTime: 60_000, refetchOnWindowFocus: false, networkMode: "always", retry: 1, retryDelay: 350 },
    mutations: { networkMode: "always" },
  },
});

/**
 * Settings snapshot (PERF-10X.md, cold open): the last settings are kept in localStorage, so a window that was just
 * created renders with them at once instead of waiting for `get_settings`; the read still runs right away and
 * corrects them. AppSettings holds no credentials (keys live in the OS credential store).
 */
const SETTINGS_SNAPSHOT = "tokencup.settings.snapshot";
export function readSettingsSnapshot(): AppSettings | undefined {
  try {
    const s = localStorage.getItem(SETTINGS_SNAPSHOT);
    const data = s ? (JSON.parse(s) as AppSettings) : undefined;
    if (!data?.widget || !data.language || !data.theme || !Array.isArray(data.subscriptions)
      || !Array.isArray(data.pinnedAccounts) || !Array.isArray(data.hiddenAccounts)
      || !Array.isArray(data.workspaceRoots) || !Array.isArray(data.quotaNetworkEnabled)) return undefined;
    return data;
  } catch {
    return undefined;
  }
}

const scoped = <T extends object>(args: T, s?: DeviceScope | null) => (hasScope(s) ? { ...args, scope: s } : args);
const excluding = (excludeHarnesses?: Harness[]) => excludeHarnesses?.length ? { excludeHarnesses } : {};

/**
 * Keys: every usage-derived query starts with "usage", so a user action can invalidate them all. How fast each follows
 * `usage://updated` comes from its `meta` (lib/usageRefresh).
 */
export const qk = {
  overview: (r: TimeRange, s?: DeviceScope | null) => ["usage", "overview", r.fromMs, r.toMs, sk(s)] as const,
  // not under "usage": refetched by its own, slower throttle (useWeekOverview)
  week: (r: TimeRange, s?: DeviceScope | null) => ["week", r.fromMs, r.toMs, sk(s)] as const,
  projects: (r: TimeRange, s?: DeviceScope | null) => ["usage", "projects", r.fromMs, r.toMs, sk(s)] as const,
  project: (id: string, r: TimeRange, s?: DeviceScope | null) => ["usage", "project", id, r.fromMs, r.toMs, sk(s)] as const,
  // under "usage" so a rule change (which re-resolves usage) refreshes them too
  projectRules: ["usage", "project-rules"] as const,
  projectSuggestions: ["usage", "project-suggestions"] as const,
  sessions: (q: SessionQuery, s?: DeviceScope | null) => ["usage", "sessions", q, sk(s)] as const,
  models: (r: TimeRange, s?: DeviceScope | null) => ["usage", "models", r.fromMs, r.toMs, sk(s)] as const,
  series: (r: TimeRange, bucket: SeriesBucket, groupBy: BreakdownBy | null, s?: DeviceScope | null) => ["usage", "series", r.fromMs, r.toMs, bucket, groupBy, sk(s)] as const,
  breakdown: (r: TimeRange, by: BreakdownBy, s?: DeviceScope | null, excluded?: Harness[]) => ["usage", "breakdown", by, r.fromMs, r.toMs, sk(s), excluded ?? []] as const,
  requests: (q: RequestQuery, s?: DeviceScope | null, excluded?: Harness[]) => ["usage", "requests", q, sk(s), excluded ?? []] as const,
  heatmap: (y: number, s?: DeviceScope | null) => ["usage", "heatmap", y, sk(s)] as const,
  rhythm: (r: TimeRange, s?: DeviceScope | null) => ["usage", "rhythm", r.fromMs, r.toMs, sk(s)] as const,
  roi: (r: TimeRange, s?: DeviceScope | null) => ["usage", "roi", r.fromMs, r.toMs, sk(s)] as const,
  subHistory: (n: number, s?: DeviceScope | null) => ["usage", "sub-history", n, sk(s)] as const,
  detectedPlans: ["usage", "detected-plans"] as const,
  recap: (r: TimeRange, p: RecapPeriod) => ["usage", "recap", p, r.fromMs, r.toMs] as const,
  // 0.27.0: under "usage" so user actions that reshape usage (merging projects, history imports) refetch them too; the
  // usage://updated listener skips them (isShareQuery), they follow quota-shares://updated instead (0.27.1)
  quotaShares: (r: TimeRange, group: QuotaShareGroup, w: QuotaWindowKind, s?: DeviceScope | null) => ["usage", "quota-shares", group, w, r.fromMs, r.toMs, sk(s)] as const,
  quotaWeights: ["usage", "quota-weights"] as const,
  quotas: ["quota"] as const,
  live: ["live"] as const,
  liveSessions: ["live-sessions"] as const,
  resources: ["resources"] as const,
  providers: ["providers"] as const,
  sync: ["sync"] as const,
  settings: ["settings"] as const,
  desktopStatus: ["desktop-status"] as const,
  devices: ["devices"] as const,
  history: ["history-sources"] as const,
};

export const useOverview = (range: TimeRange, opts?: { enabled?: boolean; scope?: DeviceScope | null }) =>
  useQuery({
    queryKey: qk.overview(range, opts?.scope),
    meta: usageMeta({ toMs: range.toMs }),
    queryFn: () => source().getOverview(scoped({ range }, opts?.scope)),
    enabled: opts?.enabled ?? true,
  });
export const useProjects = (range: TimeRange, scope?: DeviceScope | null) =>
  useQuery({ queryKey: qk.projects(range, scope), meta: usageMeta({ toMs: range.toMs }), queryFn: () => source().getProjects(scoped({ range }, scope)) });
export const useProject = (id: string | null, range: TimeRange, scope?: DeviceScope | null) =>
  useQuery({ queryKey: qk.project(id ?? "", range, scope), meta: usageMeta({ toMs: range.toMs }), queryFn: () => source().getProject(scoped({ id: id!, range }, scope)), enabled: !!id });
export const useProjectRules = () => useQuery({ queryKey: qk.projectRules, queryFn: () => source().getProjectRules() });
export const useProjectSuggestions = () => useQuery({ queryKey: qk.projectSuggestions, queryFn: () => source().getProjectSuggestions() });
/**
 * "合并到…" ranking for one project (0.14.0). `null` when the backend has no `get_merge_candidates` yet (or it
 * fails): the picker then shows every project by cost.
 */
export const useMergeCandidates = (projectId: string | null) =>
  useQuery({
    queryKey: ["usage", "merge-candidates", projectId] as const,
    enabled: projectId != null,
    queryFn: async () => {
      const get = source().getMergeCandidates;
      if (!get || !projectId) return null;
      try {
        return await get({ projectId });
      } catch {
        return null;
      }
    },
  });

/** Settings → Projects actions. Every one re-resolves usage, so all usage queries are invalidated. */
export function useProjectActions() {
  const qc = useQueryClient();
  const done = {
    mutationKey: ["project-edit"] as const,
    onSuccess: () => {
      // A report and its derived charts can contain project names and phrases.
      qc.removeQueries({ queryKey: ["wrapped"] });
      for (const queryKey of [["usage"], ["week"], qk.live]) void qc.invalidateQueries({ queryKey });
    },
  };
  return {
    merge: useMutation({ mutationFn: (a: { ids: string[]; name?: string | null }) => source().mergeProjects(a), ...done }),
    split: useMutation({ mutationFn: (path: string) => source().splitProject({ path }), ...done }),
    rename: useMutation({ mutationFn: (a: { id: string; name: string }) => source().renameProject(a), ...done }),
    hide: useMutation({
      mutationFn: (a: { id: string; hidden: boolean }) => source().setProjectHidden(a),
      // Keep pending rules out of the history and undo list. Only a confirmed
      // rule has an id that can be undone.
      ...done,
    }),
    undo: useMutation({ mutationFn: (id: string) => source().deleteProjectRule({ id }), ...done }),
  };
}

export const useSessions = (query: SessionQuery, scope?: DeviceScope | null, enabled = true) =>
  useQuery({
    queryKey: qk.sessions(query, scope),
    meta: usageMeta({ harness: query.harness, toMs: query.range?.toMs, limit: query.limit }),
    queryFn: () => source().getSessions(scoped({ query }, scope)),
    enabled,
  });
export const useModelStats = (range: TimeRange, scope?: DeviceScope | null) =>
  useQuery({ queryKey: qk.models(range, scope), meta: usageMeta({ toMs: range.toMs }), queryFn: () => source().getModelStats(scoped({ range }, scope)) });

/** Only an absent command yields null. A failed read reaches the retry UI. */
export const useSeries = (range: TimeRange, opts?: { bucket?: SeriesBucket; groupBy?: BreakdownBy | null; scope?: DeviceScope | null; enabled?: boolean }) => {
  const bucket = opts?.bucket ?? "auto";
  const groupBy = opts?.groupBy ?? null;
  return useQuery({
    queryKey: qk.series(range, bucket, groupBy, opts?.scope),
    meta: usageMeta({ toMs: range.toMs }),
    queryFn: () => {
      const get = source().getSeries;
      return optional(get && (() => get(scoped({ range, bucket, groupBy }, opts?.scope))));
    },
    enabled: opts?.enabled ?? true,
  });
};
export const useBreakdown = (range: TimeRange, by: BreakdownBy, opts?: { scope?: DeviceScope | null; enabled?: boolean; excludeHarnesses?: Harness[] }) =>
  useQuery({
    queryKey: qk.breakdown(range, by, opts?.scope, opts?.excludeHarnesses),
    meta: usageMeta({ toMs: range.toMs }),
    queryFn: () => {
      const get = source().getBreakdown;
      return optional(get && (() => get(scoped({ range, by, ...excluding(opts?.excludeHarnesses) }, opts?.scope))));
    },
    enabled: opts?.enabled ?? true,
  });
/** One cursor page is active. Older pages expire normally instead of refetching a chain on every live event. */
export const useRequests = (query: RequestQuery, opts?: { scope?: DeviceScope | null; enabled?: boolean; excludeHarnesses?: Harness[] }) =>
  useQuery({
    queryKey: qk.requests(query, opts?.scope, opts?.excludeHarnesses),
    meta: usageMeta({ harness: query.harness, toMs: query.range.toMs, limit: query.limit }),
    queryFn: () => {
      const get = source().getRequests;
      return optional(get && (() => get(scoped({ query, ...excluding(opts?.excludeHarnesses) }, opts?.scope))));
    },
    enabled: opts?.enabled ?? true,
  });
export const useHeatmap = (year: number, scope?: DeviceScope | null) =>
  useQuery({ queryKey: qk.heatmap(year, scope), queryFn: () => source().getHeatmap(scoped({ year }, scope)) });
export const useRhythm = (range: TimeRange, scope?: DeviceScope | null) =>
  useQuery({ queryKey: qk.rhythm(range, scope), meta: usageMeta({ toMs: range.toMs }), queryFn: () => source().getRhythm(scoped({ range }, scope)) });
export const useRoi = (range: TimeRange, opts?: { enabled?: boolean; scope?: DeviceScope | null }) =>
  useQuery({ queryKey: qk.roi(range, opts?.scope), meta: usageMeta({ toMs: range.toMs }), queryFn: () => source().getSubscriptionRoi(scoped({ range }, opts?.scope)), enabled: opts?.enabled ?? true });
export const useSubscriptionHistory = (cycles = 12, scope?: DeviceScope | null) =>
  useQuery({ queryKey: qk.subHistory(cycles, scope), queryFn: () => source().getSubscriptionHistory(scoped({ cycles }, scope)) });
/**
 * 0.27.0 quota share (docs/design/QUOTA-SHARE.md). null when the backend has no such read or there are
 * no pools (API-key-only users): every quota UI then stays hidden. Always the weekly window, today and live included
 * (QUOTA-SHARE.md "Which window", decided 2026-12-10): a subscription without a weekly window has no pool here, so it
 * shows dollars only. The contract's `window` stays; the UI never sends "five_hour".
 */
export const useQuotaShares = (range: TimeRange, group: QuotaShareGroup, opts?: { scope?: DeviceScope | null; enabled?: boolean }) => {
  const w: QuotaWindowKind = "weekly";
  return useQuery({
    queryKey: qk.quotaShares(range, group, w, opts?.scope),
    queryFn: async () => {
      const get = source().getQuotaShares;
      const d = await optional(get && (() => get(scoped({ range, group, window: w }, opts?.scope))));
      return d && d.pools.length ? d : null;
    },
    enabled: opts?.enabled ?? true,
  });
};
export const useQuotaWeights = (enabled = true) =>
  useQuery({
    queryKey: qk.quotaWeights,
    queryFn: () => {
      const get = source().getQuotaWeights;
      return optional(get && (() => get()));
    },
    staleTime: 10 * 60_000,
    enabled,
  });
export const useDetectedPlans = () =>
  useQuery({ queryKey: qk.detectedPlans, queryFn: () => source().getDetectedPlans(), staleTime: 5 * 60_000 });
export const useRecap = (range: TimeRange, period: RecapPeriod) =>
  useQuery({ queryKey: qk.recap(range, period), meta: usageMeta({ toMs: range.toMs }), queryFn: () => source().getRecap({ range, period }), staleTime: 5 * 60_000 });
/** No poll: the backend pushes `quota://updated` after every quota fetch, which invalidates this. */
export const useQuotas = (enabled = true) => useQuery({ queryKey: qk.quotas, enabled, queryFn: () => source().getQuotas() });
/**
 * 0.16.1: tell the backend once per mount that the Quotas page is open, so CLI-backed quotas (agy, ~170 MB per
 * run) refresh if their result is older than 5 min. Fire-and-forget; the result arrives as `quota://updated`.
 * Not for the widget.
 */
export function useQuotasPageOpened(shown = true) {
  useEffect(() => {
    // only on screen (the page is pre-rendered hidden at idle, and revealed again on each visit)
    if (!shown) return;
    // one call per visit: StrictMode and the lazy route mount the page more than once in a row
    if (Date.now() - pageOpenedAt < 2_000) return;
    pageOpenedAt = Date.now();
    void source()
      .quotasPageOpened?.()
      .catch(() => {});
  }, [shown]);
}
let pageOpenedAt = 0;
/**
 * Polls every 2 s only while a sync runs (first launch can take minutes; there is no progress event).
 * Idle, `usage://updated` refreshes it — a sync that starts writes usage.
 */
/** FirstSyncBanner is the only progress observer. All other views share its cache. */
export const useSyncStatus = (trackProgress = false) =>
  useQuery({ queryKey: qk.sync, queryFn: () => source().getSyncStatus(), refetchInterval: (q) => (trackProgress && q.state.data?.syncing ? 2_000 : false) });
/**
 * Per-harness CPU / memory (0.8.1, RESOURCES.md). Pull-based: call only while it is on screen — the
 * backend samples only while someone asks. `enabled` = visible window and mounted panel.
 */
export const useResources = (enabled: boolean) =>
  useQuery({
    queryKey: qk.resources,
    queryFn: () => source().getResources(),
    refetchInterval: enabled ? 5_000 : false,
    enabled,
    staleTime: 0,
    gcTime: 10_000,
  });
// One serializer per window. Confirmed backend snapshots are separate from
// the rendered view, which can include edits still in flight.
setReportZone(readSettingsSnapshot()?.statisticsTimeZone);
export const settingsWriter = createSettingsWriter({
  read: () => source().getSettings(),
  write: (settings, base) => source().setSettings({ settings, base }),
  render: (settings) => queryClient.setQueryData(qk.settings, settings),
  committed: (settings, previous) => {
    if (setReportZone(settings.statisticsTimeZone)) {
      // The same epoch range can have different day and hour buckets.
      for (const queryKey of [["usage"], ["week"], ["wrapped"], qk.live, qk.quotas]) {
        queryClient.removeQueries({ queryKey });
      }
    }
    try {
      localStorage.setItem(SETTINGS_SNAPSHOT, JSON.stringify(settings));
    } catch {
      /* storage is optional */
    }
    if (previous && subscriptionsChanged(previous, settings)) refetchPlans(queryClient);
    if (previous && previous.pricesOnline !== settings.pricesOnline) void queryClient.invalidateQueries({ queryKey: PRICES_KEY });
    if (previous && previous.readCcSwitch !== settings.readCcSwitch) {
      for (const queryKey of [qk.providers, qk.quotas, qk.history]) void queryClient.invalidateQueries({ queryKey });
    }
    if (previous && JSON.stringify(previous.pinnedAccounts) !== JSON.stringify(settings.pinnedAccounts)) {
      void queryClient.invalidateQueries({ queryKey: qk.quotas });
      void queryClient.invalidateQueries({ queryKey: qk.live });
    }
  },
});
export const useSettingsStatus = () => useSyncExternalStore(settingsWriter.subscribe, settingsWriter.getStatus);

/** Cached OS integration result, read by the dashboard only. No periodic system probes. */
export const useDesktopStatus = () => useQuery({
  queryKey: qk.desktopStatus,
  queryFn: () => optional(source().getDesktopStatus),
  staleTime: Infinity,
});

export const useSettings = () =>
  useQuery({
    queryKey: qk.settings,
    queryFn: settingsWriter.read,
    // the snapshot counts as stale (updatedAt 0), so the first observer reads the real settings at once
    initialData: readSettingsSnapshot,
    initialDataUpdatedAt: 0,
    staleTime: (q) => (q.state.dataUpdatedAt ? Infinity : 0),
  });

/**
 * Live stats without a fixed poll (performance rule): refetched on `usage://updated` (useBackendEvents,
 * ≤ 1 per s), plus a slow tick so the rate can decay after activity stops: every 5 s while tok/s > 0,
 * every 30 s until recent sessions and the 10-minute series expire, then nothing.
 */
export const useLiveStats = (enabled: boolean) =>
  useQuery({
    queryKey: qk.live,
    queryFn: () => source().getLive(),
    enabled,
    staleTime: 0,
    refetchInterval: (q) => enabled && liveInterval(q.state.data),
  });

/** Payback numbers depend on the subscription list: after it changes, ROI, cycle history and suggestions refetch. */
function refetchPlans(qc: QueryClient) {
  for (const queryKey of [["usage", "roi"], ["usage", "sub-history"], qk.detectedPlans]) void qc.invalidateQueries({ queryKey });
}

// Visibility commands persist their own setting. The palette may close while
// the native request is pending, so every entry point shares one guard.
const widgetVisibility = { mutationKey: ["widget-visibility"] as const };
export function useWidgetVisibility() {
  const qc = useQueryClient();
  const busy = useIsMutating(widgetVisibility) > 0;
  const change = useMutation({
    ...widgetVisibility,
    gcTime: 0,
    mutationFn: async (visible: boolean) => {
      try {
        await (visible ? source().showWidget() : source().hideWidget());
      } catch {
        throw new Error("Widget visibility failed");
      }
    },
    // The settings event normally wins. Refresh if it was delayed or lost.
    onSettled: (_value, error, visible) => {
      if (error || qc.getQueryData<AppSettings>(qk.settings)?.widget.enabled !== visible) {
        return qc.invalidateQueries({ queryKey: qk.settings });
      }
    },
  });
  return {
    busy,
    setVisible(visible: boolean) {
      if (!qc.isMutating(widgetVisibility)) change.mutate(visible);
    },
  };
}

// Manual refreshes all run on the same quota worker. An observer can go
// away (closing the palette), but the worker and in-flight mutation remain.
const quotaRefresh = ["quota-refresh"] as const;
type QuotaRefresh = { views: QuotaView[] } | { providers: ProviderConfig[] };

export function useRefreshQuotas() {
  const qc = useQueryClient();
  const filter = { mutationKey: quotaRefresh };
  const busy = useIsMutating(filter) > 0;
  const change = useMutation({
    mutationKey: quotaRefresh,
    gcTime: 0,
    mutationFn: async (ids?: string[]): Promise<QuotaRefresh> => {
      try {
        if (ids) return { providers: await source().syncProviders({ ids: [...new Set(ids)] }) };
        return { views: await source().refreshQuotas() };
      } catch {
        throw new Error("Quota refresh failed");
      }
    },
    async onSuccess(result) {
      if ("views" in result) {
        await qc.cancelQueries({ queryKey: qk.quotas });
        qc.setQueryData(qk.quotas, result.views);
      } else {
        // A local provider edit may have completed during the network request.
        for (const queryKey of [qk.providers, qk.quotas]) void qc.invalidateQueries({ queryKey });
      }
    },
  });
  return {
    busy,
    isPending: change.isPending,
    mutate(ids?: string[], onSuccess?: (result: QuotaRefresh) => void) {
      if (!qc.isMutating(filter)) change.mutate(ids, { onSuccess });
    },
  };
}

// A command can outlive its button (e.g. closing the palette). A synchronous
// guard protects double clicks even before React has rendered the busy state.
const syncListeners = new Set<() => void>();
let manualSync: "idle" | "pending" | "failed" = "idle";
const watchSync = (cb: () => void) => {
  syncListeners.add(cb);
  return () => { syncListeners.delete(cb); };
};
function markSync(state: typeof manualSync) {
  manualSync = state;
  syncListeners.forEach((cb) => cb());
}

async function syncOnce() {
  if (manualSync === "pending" || queryClient.getQueryData<SyncStatus>(qk.sync)?.syncing) return;
  markSync("pending");
  try {
    const result = await source().syncNow();
    await queryClient.cancelQueries({ queryKey: qk.sync });
    queryClient.setQueryData(qk.sync, result);
    for (const queryKey of [["usage"], ["week"], qk.live]) void queryClient.invalidateQueries({ queryKey });
    markSync("idle");
  } catch {
    markSync("failed");
  }
}

export function useSyncNow() {
  const state = useSyncExternalStore(watchSync, () => manualSync);
  const status = useSyncStatus();
  return {
    mutate: syncOnce,
    data: status.data,
    isPending: state === "pending" || !!status.data?.syncing,
    isError: state === "failed" || status.isError,
  };
}

const invalidateShares = (qc: QueryClient) => void qc.invalidateQueries({ predicate: isShareQuery, refetchType: "active" });

/** Calls `f` each time the document becomes visible after being hidden; resolves to its unsubscribe. */
function onShown(f: () => void): Promise<() => void> {
  let hidden = document.visibilityState === "hidden";
  const on = () => {
    if (document.visibilityState === "hidden") hidden = true;
    else if (hidden) {
      hidden = false;
      f();
    }
  };
  document.addEventListener("visibilitychange", on);
  return Promise.resolve(() => document.removeEventListener("visibilitychange", on));
}

/** Wire backend events to cache invalidation. Mount once per window. */
export function useBackendEvents(onSettings?: (s: AppSettings) => void) {
  const qc = useQueryClient();
  useEffect(() => {
    const usage = usageRefresher(qc);
    const health = throttledVisible(() => void qc.invalidateQueries({ queryKey: qk.sync }), 750);
    // live stats (tok/s, today's $) follow new log lines quickly, but at most once a second
    const live = throttledVisible(() => void qc.invalidateQueries({ queryKey: qk.live, refetchType: "active" }), 1_000);
    // quota share (0.27.1): its own event when the backend has it; otherwise (mock without it, older backend) shares
    // follow quota://updated as before. Hidden windows wait and refetch once on becoming visible.
    const quotas = throttledVisible(() => void qc.invalidateQueries({ queryKey: qk.quotas }), 1_000);
    const shares = throttledVisible(() => invalidateShares(qc), 1_000);
    const sharesEvent = source().onQuotaSharesUpdated?.(shares.fire);
    const offs: Promise<() => void>[] = [
      source().onSyncHealth?.(health.fire) ?? Promise.resolve(() => {}),
      source().onUsageUpdated((e) => {
        usage.fire(e);
        live.fire();
      }),
      source().onQuotaUpdated(() => {
        quotas.fire();
        live.fire();
        if (!sharesEvent) shares.fire();
      }),
      // history sources (0.16.0): a scan changed what was imported → the list, and the usage views when the
      // imported rows changed (the backend throttles the event to ≤ 1/s; usage refetches stay throttled too)
      source().onHistoryUpdated?.((list) => {
        const before = qc.getQueryData<HistorySource[]>(qk.history);
        qc.setQueryData(qk.history, list);
        const rows = (l: HistorySource[] | undefined) => (l ?? []).map((x) => `${x.id}:${x.importedEvents}`).join();
        if (before && rows(before) !== rows(list)) usage.fire();
      }) ?? Promise.resolve(() => {}),
      // multi-device sync (0.13.0): optional until the backend wires it (B39)
      source().onDevicesChanged?.((list) => qc.setQueryData<DeviceInfo[]>(qk.devices, list)) ?? Promise.resolve(() => {}),
      // PERF-10X / B67: the backend sends no usage://updated while no window shows usage, so a window that
      // becomes visible again reads once itself (the backend also sends one; the throttle merges the two)
      onShown(() => {
        usage.fire();
        live.fire();
        void qc.invalidateQueries({ queryKey: qk.liveSessions, refetchType: "active" });
      }),
      source().onSettingsChanged((s) => {
        settingsWriter.receive(s);
        void qc.invalidateQueries({ queryKey: qk.desktopStatus });
        onSettings?.(s);
      }),
    ];
    return () => {
      usage.dispose();
      health.dispose();
      live.dispose();
      shares.dispose();
      quotas.dispose();
      void sharesEvent?.then((off) => off());
      offs.forEach((p) => p.then((off) => off()));
    };
  }, [qc, onSettings]);
}

/**
 * The widget's 7-day stacked bars (get_overview over 7 days → daily `seriesByHarness`). Its own key, so the
 * usage invalidation skips it; it refetches on `usage://updated` at most once per 10 s, and only while
 * mounted and enabled.
 */
export function useWeekOverview(range: TimeRange, enabled: boolean, scope?: DeviceScope | null) {
  const qc = useQueryClient();
  useEffect(() => {
    if (!enabled) return;
    const week = throttledVisible(() => void qc.invalidateQueries({ queryKey: ["week"], refetchType: "active" }), 10_000);
    const off = source().onUsageUpdated(week.fire);
    const resume = onShown(week.fire);
    return () => {
      week.dispose();
      void resume.then((f) => f());
      void off.then((f) => f());
    };
  }, [qc, enabled]);
  return useQuery({ queryKey: qk.week(range, scope), queryFn: () => source().getOverview(scoped({ range }, scope)), enabled, staleTime: 10_000 });
}

/** The render snapshot matters when two controls commit before React renders again. */
export function useUpdateSettings() {
  const { data } = useSettings();
  return useCallback((patch: Partial<AppSettings>) => {
    void settingsWriter.save(patch, data);
  }, [data]);
}

/** Include pins in the same write queue as every other preference. */
export function useTogglePin() {
  const { data } = useSettings();
  return useMutation({
    mutationFn: async (v: Keyed) => {
      const cur = data ?? (await settingsWriter.read());
      const pinned = withPinned(cur.pinnedAccounts, v, !isViewPinned(v, cur.pinnedAccounts));
      return settingsWriter.save({ pinnedAccounts: pinned }, cur);
    },
  });
}

/**
 * Live session states (`get_live_sessions` + `sessions://live`, full list each time). No poll: the
 * backend emits on every state change, time-based ones (idle, ended) included (LIVE-SESSIONS.md).
 */
export function useLiveSessions(enabled = true) {
  const qc = useQueryClient();
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    const off = source().onSessionsLive((list) => {
      if (active) qc.setQueryData<LiveSession[]>(qk.liveSessions, list);
    }).catch(() => undefined);
    return () => {
      active = false;
      void off.then((unsubscribe) => unsubscribe?.());
    };
  }, [qc, enabled]);
  return useQuery({
    queryKey: qk.liveSessions,
    queryFn: () => source().getLiveSessions(),
    enabled,
    staleTime: 5_000,
  });
}

export const useProviders = (enabled = true) => useQuery({ queryKey: qk.providers, enabled, queryFn: () => source().getProviders(), staleTime: 60_000 });

const providerWrite = ["provider-write"] as const;
type ProviderWrite = { remove: string } | { ids: string[]; enabled: boolean };

async function reloadProviders() {
  await Promise.all([qk.providers, qk.quotas].map((queryKey) => queryClient.invalidateQueries({ queryKey })));
}

/** Sensitive submissions go straight to the IPC adapter. Mutation caches retain their variables and errors. */
export async function saveManualProvider(provider: ProviderInput): Promise<void> {
  await source().saveProvider({ provider });
  await reloadProviders();
}

export function useProviderActions() {
  const qc = useQueryClient();
  const filter = { mutationKey: providerWrite };
  const busy = useIsMutating(filter) > 0;
  const change = useMutation({
    mutationKey: providerWrite,
    gcTime: 0,
    mutationFn: async (action: ProviderWrite) => {
      try {
        if ("remove" in action) return await source().deleteProvider({ id: action.remove });
        // The worker locks the same catalog for each entry. A merged
        // account can have multiple aliases, each with its own preference.
        for (const id of new Set(action.ids)) {
          await source().setProviderQuota({ id, enabled: action.enabled });
        }
      } catch {
        throw new Error("Provider update failed");
      }
    },
    // A partial update must be visible even if one of the aliases failed.
    onSettled: reloadProviders,
  });
  return {
    busy,
    apply(action: ProviderWrite) {
      if (!qc.isMutating(filter)) change.mutate(action);
    },
  };
}

/**
 * Multi-device sync (docs/design/MULTI-DEVICE.md §7): this device, paired and discovered ones. No poll:
 * `devices://changed` replaces the list (useBackendEvents). Absent / failing command (backend before B39)
 * = no devices, so every device control stays hidden.
 */
export const useDevices = (enabled = true) =>
  useQuery({
    queryKey: qk.devices,
    enabled,
    queryFn: async () => (await optional(source().getDevices)) ?? [],
    staleTime: Infinity,
    retry: false,
  });

/**
 * Other trackers found on this device and what each imported (HISTORY-SOURCES.md, 0.16.0). No poll:
 * `history://updated` replaces the list (useBackendEvents). Absent / failing command (backend before B50) = null,
 * so the history UI stays hidden and the old cc-switch toggle shows.
 */
/**
 * Price table status (0.29.0, PRICES.md). Only read while Settings is on screen (`enabled`), never polled; null from an
 * older backend. Refresh and manual prices answer with the new status; repriced usage arrives as `usage://updated`.
 */
export const usePriceStatus = (enabled: boolean) =>
  useQuery({
    queryKey: PRICES_KEY,
    queryFn: () => {
      const get = source().getPriceStatus;
      return optional(get && (() => get()));
    },
    enabled,
    staleTime: 0,
    retry: false,
  });
export const PRICES_KEY = ["prices"] as const;

type PriceAction = { kind: "refresh" } | { kind: "manual"; model: string; harness: Harness | null; price: ManualPriceInput | null };
const priceWrite = ["price-write"] as const;

/** Both commands return the whole table. Don't let an older refresh or an
 * in-flight status read replace a manual edit after navigating away. */
export function usePriceActions() {
  const qc = useQueryClient();
  const filter = { mutationKey: priceWrite };
  const pending = useMutationState({
    filters: { ...filter, status: "pending" },
    select: (m) => (m.state.variables as PriceAction).kind,
  })[0];
  const change = useMutation({
    mutationKey: priceWrite,
    mutationFn: (a: PriceAction) => a.kind === "refresh"
      ? source().refreshPrices!()
      : source().setManualPrice!({ model: a.model, harness: a.harness, price: a.price }),
    async onSuccess(status) {
      await qc.cancelQueries({ queryKey: PRICES_KEY });
      qc.setQueryData(PRICES_KEY, status);
    },
  });
  return {
    busy: !!pending,
    refreshing: pending === "refresh",
    failed: change.isError && change.variables?.kind === "refresh",
    apply(action: PriceAction, onSuccess?: () => void, onError?: () => void) {
      if (!qc.isMutating(filter)) change.mutate(action, { onSuccess, onError });
    },
  };
}

export function useEnhancedCollection(tool: "claude" | "codex") {
  const collectionKey = ["enhanced-collection", tool] as const;
  const client = useQueryClient();
  const status = useQuery({
    queryKey: collectionKey,
    queryFn: () => optional(tool === "codex" ? source().getCodexCollection : source().getClaudeCollection),
    staleTime: 0,
  });
  const busy = useIsMutating({ mutationKey: collectionKey }) > 0;
  const change = useMutation({
    mutationKey: collectionKey,
    onMutate: () => client.cancelQueries({ queryKey: collectionKey }),
    mutationFn: async (enabled: boolean) => {
      const set = tool === "codex" ? source().setCodexCollection : source().setClaudeCollection;
      if (!set) throw new Error("unavailable");
      return set({ enabled });
    },
    onSuccess: (next) => client.setQueryData(collectionKey, next),
    onSettled: () => client.invalidateQueries({ queryKey: collectionKey }),
  });
  return { status, change, busy };
}

export const useHistorySources = () =>
  useQuery({
    queryKey: qk.history,
    queryFn: () => optional(source().getHistorySources),
    staleTime: Infinity,
    retry: false,
  });

/** Switch a source on / off. Off removes its imported rows; cc-switch is `readCcSwitch` too (providers, quotas). */
const historyWrite = ["history-switch"] as const;

export function useSetHistorySource() {
  const qc = useQueryClient();
  // The command returns the whole list. Watch all pending writes, even if
  // the user changed settings sections and the original observer unmounted.
  const pending = useMutationState({
    filters: { mutationKey: historyWrite, status: "pending" },
    select: (m) => (m.state.variables as { id: string }).id,
  });
  const change = useMutation({
    mutationKey: historyWrite,
    scope: { id: historyWrite[0] },
    onMutate: () => qc.cancelQueries({ queryKey: qk.history }),
    mutationFn: (a: { id: string; enabled: boolean }) => {
      const f = source().setHistorySourceEnabled;
      if (!f) throw new Error("history sources are not available in this build");
      return f(a);
    },
    onSuccess: (list, a) => {
      qc.setQueryData(qk.history, list);
      void qc.invalidateQueries({ queryKey: ["usage"] });
      if (a.id === "cc-switch") for (const queryKey of [qk.settings, qk.providers, qk.quotas]) void qc.invalidateQueries({ queryKey });
    },
    onError: () => { void qc.invalidateQueries({ queryKey: qk.history }); },
  });
  return { change, busy: pending[0] };
}

/** No device code or server error passes through the React Query cache. */
export const pairing = pairingQueue(
  async () => {
    const issue = source().startPairing;
    if (!issue) throw new Error("Pairing unavailable");
    return issue();
  },
  async () => {
    const revoke = source().cancelPairing;
    if (!revoke) throw new Error("Pairing unavailable");
    return revoke();
  },
);

export async function pairDevice(id: string, code: string): Promise<DeviceInfo> {
  const pair = source().pairDevice;
  if (!pair) throw new Error("Pairing unavailable");
  const result = await pair({ id, code });
  void queryClient.invalidateQueries({ queryKey: qk.devices });
  void queryClient.invalidateQueries({ queryKey: ["usage"] });
  return result;
}

/** Non-sensitive device actions use the regular mutation cache. */
export function useDeviceActions() {
  const qc = useQueryClient();
  const after = (usage: boolean) => () => {
    void qc.invalidateQueries({ queryKey: qk.devices });
    if (usage) void qc.invalidateQueries({ queryKey: ["usage"] });
  };
  const need = <T,>(f: T | undefined): T => {
    if (!f) throw new Error("multi-device sync is not available in this build");
    return f;
  };
  return {
    unpair: useMutation({ mutationFn: (id: string) => need(source().unpairDevice)({ id }), onSuccess: after(true) }),
    addAddress: useMutation({ mutationFn: (address: string) => need(source().addDeviceAddress)({ address }), onSuccess: after(false) }),
  };
}