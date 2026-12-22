import { reportFormatter } from "../../lib/reportTime.ts";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import type { DeviceInfo, Harness, LiveSession, SessionSummary } from "@tokencup/contract";
import { Activity, ChevronDown, GitBranch, Search, X } from "lucide-react";
import { memo, useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import { useSearchParams } from "react-router";
import { PageHeader } from "@/components/layout/PageHeader";
import { PoolTiles, ShareCell, useShareView, type ShareView } from "@/components/quota/QuotaShare";
import {
  AgentBreakdownList,
  SessionTaskBadges,
  TaskBreakdownList,
} from "@/components/sessions/TaskBreakdownList";
import { Card } from "@/components/ui/Card";
import { RowCost } from "@/components/ui/Cost";
import { DeviceFilter, DeviceIcon } from "@/components/ui/DeviceFilter";
import { EmptyState } from "@/components/ui/EmptyState";
import { Chip, TextField } from "@/components/ui/form";
import { ImportedBadge } from "@/components/ui/ImportedBadge";
import { Skeleton } from "@/components/ui/misc";
import { Pager } from "@/components/ui/Pager";
import { RangePicker } from "@/components/ui/RangePicker";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { Segmented } from "@/components/ui/Segmented";
import { SubscriptionChip } from "@/components/ui/SubscriptionFilter";
import {
  useDevices,
  useLiveSessions,
  useProject,
  useQuotaShares,
  useSessions,
  useSyncStatus,
} from "@/data/queries";
import { useWindowActive } from "@/hooks";
import { cn } from "@/lib/cn";
import { localDevice, setDeviceSel } from "@/lib/devices";
import { clock, duration, int, shortModel, tokens, totalTokens } from "@/lib/format";
import { HARNESS, harnessMeta, modelColor } from "@/lib/harness";
import { ACTIVITY_COLOR, isActive } from "@/lib/live";
import { addSums } from "@/lib/price";
import { scopeKey } from "@/lib/queryPolicy";
import { sessionKey, sessionPage, sessionWindow } from "@/lib/sessionList";
import { forgetSubscription, useScope } from "@/lib/subscriptionView";
import {
  findSessionInTasks,
  hasAgentBreakdown,
  isGroupedTask,
  shortSessionId,
  taskWallSpanMs,
} from "@/lib/taskGroups";
import { tuned } from "@/lib/tone";
import { useProjectRange } from "@/pages/projects/useProjectRange";
import { useRouteReady } from "@/perf/marks";
import { LivePending } from "./LivePending";
import { LiveSessions } from "./LiveSessions";
import { ResourcesPanel } from "./ResourcesPanel";
import { RatingControls, SessionDetailGrid } from "./SessionDetail";
import { Timeline } from "./Timeline";
import { useSessionView } from "./useSessionView";

type ViewMode = "tasks" | "raw";

export function SessionsPage() {
  const { t, i18n } = useTranslation();
  const rs = useProjectRange();
  const sync = useSyncStatus();
  const filters = new Set<Harness>(
    sync.data?.sources.filter((x) => x.detected).map((x) => x.harness),
  );
  if (!filters.size)
    for (const h of ["claude", "codex", "antigravity", "kimi"] as const) filters.add(h);
  const [params, setParams] = useSearchParams();
  const viewMode: ViewMode = params.get("view") === "raw" ? "raw" : "tasks";
  const grouped = viewMode === "tasks";
  const projectId = params.get("project");
  const scope = useScope();
  const projectInfo = useProject(projectId, rs.range, scope);
  const linked = params.get("session");
  const tool = params.get("h");
  const view = useSessionView(
    projectId,
    params.get("q"),
    linked,
    JSON.stringify([rs.range, scopeKey(scope), viewMode]),
  );
  const { page, search, searching, harness, open } = view;
  const criteria = {
    range: rs.range,
    harness,
    projectId,
    search: search || null,
    groupByTask: grouped,
  };
  const result = useSessions({ ...criteria, ...sessionPage(page) }, scope, !searching);
  const ready = !searching && !result.isError && result.data != null;
  useRouteReady(ready);
  const data = ready ? result.data : undefined;
  const { rows, first, last, hasNext } = useMemo(
    () => sessionWindow(data ?? [], page),
    [data, page],
  );
  const share = useShareView(useQuotaShares(rs.range, "session", { scope }).data);
  const devices = useDevices().data;
  const deviceById = useMemo(() => new Map((devices ?? []).map((d) => [d.id, d])), [devices]);
  const live = useLiveSessions(useWindowActive());
  const liveById = useMemo(
    () => new Map((live.data ?? []).map((s) => [sessionKey(s), s])),
    [live.data],
  );

  // Keep the clicked live snapshot until its usage arrives, even if it leaves the live list.
  const [picked, setPicked] = useState<LiveSession | null>(null);
  const target = linked ?? picked?.sessionId;
  const targetTool = linked ? tool : picked?.harness;
  const targetDevice = linked ? params.get("device") : null;
  const matches = (s: SessionSummary | LiveSession) =>
    s.sessionId === target &&
    (!targetTool || targetTool === s.harness) &&
    (!targetDevice || ("deviceId" in s && targetDevice === s.deviceId));
  const onPage = useMemo(() => {
    if (!target) return undefined;
    const direct = rows.find(matches);
    if (direct) return direct;
    if (grouped) {
      const hit = findSessionInTasks(rows, target, (targetTool as Harness | null) ?? null);
      return hit?.root;
    }
    return undefined;
  }, [grouped, rows, target, targetDevice, targetTool]);

  const toolKnown =
    targetTool && Object.hasOwn(HARNESS, targetTool) ? (targetTool as Harness) : null;
  const lookup = useSessions(
    {
      ...criteria,
      sessionId: target ?? undefined,
      harness: toolKnown ?? harness,
      limit: toolKnown ? 1 : 32,
      offset: 0,
    },
    scope,
    !!target && ready && !onPage && (!harness || !targetTool || harness === targetTool),
  );
  const elsewhere = useMemo(() => {
    if (onPage || !ready || !target || lookup.isError || (harness && targetTool && harness !== targetTool))
      return undefined;
    const list = lookup.data ?? [];
    return (
      list.find(matches) ??
      (grouped
        ? findSessionInTasks(list, target, (targetTool as Harness | null) ?? null)?.root
        : undefined)
    );
  }, [grouped, harness, lookup.data, lookup.isError, onPage, ready, target, targetTool]);

  const detail = onPage ?? elsewhere;
  const pending =
    !detail && target
      ? (live.data?.find(matches) ?? (picked && matches(picked) ? picked : null))
      : null;
  const missing =
    !!target && ready && !detail && !pending && !lookup.isFetching && !live.isLoading;
  const revealId = detail
    ? "session-" + sessionKey(detail)
    : pending
      ? "live-pending"
      : missing
        ? "linked-message"
        : "";
  useEffect(() => {
    if (!revealId) return;
    const frame = requestAnimationFrame(() =>
      document.getElementById(revealId)?.scrollIntoView({ block: "center" }),
    );
    return () => cancelAnimationFrame(frame);
  }, [revealId, target]);

  const drop = useCallback(
    (...keys: string[]) => {
      if (!keys.some((k) => params.has(k))) return;
      const next = new URLSearchParams(params);
      for (const k of keys) next.delete(k);
      setParams(next, { replace: true });
    },
    [params, setParams],
  );
  const closeLink = useCallback(
    (...extra: string[]) => {
      setPicked(null);
      drop("session", "h", "device", ...extra);
    },
    [drop],
  );
  function pickLive(s: LiveSession) {
    drop("session", "h", "device");
    view.select(null);
    setPicked(s);
  }
  const setViewMode = (mode: ViewMode) => {
    const next = new URLSearchParams(params);
    if (mode === "raw") next.set("view", "raw");
    else next.delete("view");
    setParams(next, { replace: true });
  };
  const expanded = target ? detail && sessionKey(detail) : open;
  const { select } = view;
  const toggle = useCallback(
    (key: string) => {
      closeLink();
      select(expanded === key ? null : key);
    },
    [closeLink, expanded, select],
  );
  function filter(input: string, h: Harness | null) {
    closeLink("q");
    view.filter(input, h);
  }
  function clearFilters() {
    view.filter("", null);
    forgetSubscription();
    drop("project", "sub", "q", "span");
    setDeviceSel("all");
    if (pending && (pending.lastEventMs < rs.range.fromMs || pending.lastEventMs >= rs.range.toMs))
      rs.setKey("7d");
  }
  const localId = localDevice(devices)?.id;
  const filtered = !!(
    harness ||
    projectId ||
    search ||
    scope?.subscription ||
    (scope?.devices.length && (!localId || !scope.devices.includes(localId))) ||
    (pending && (pending.lastEventMs < rs.range.fromMs || pending.lastEventMs >= rs.range.toMs))
  );
  const groups = useMemo(() => {
    const out: { day: string; start: number; rows: SessionSummary[] }[] = [];
    const date = reportFormatter(i18n.language, {
      year: "numeric",
      month: "short",
      day: "numeric",
      weekday: "short",
    });
    for (const [start, s] of rows.entries()) {
      const day = date.format(s.lastActiveMs);
      let g = out[out.length - 1];
      if (!g || g.day !== day) out.push((g = { day, start, rows: [] }));
      g.rows.push(s);
    }
    return out;
  }, [rows, i18n.language]);

  const history = useRef<HTMLDivElement>(null);
  const turn = (next: number) => {
    closeLink();
    view.turn(next);
    history.current?.scrollIntoView({ block: "start" });
    history.current?.focus({ preventScroll: true });
  };
  const pager = (page > 0 || hasNext) && (
    <Pager
      page={page}
      onFirst={() => turn(0)}
      onPrev={() => turn(page - 1)}
      onNext={() => turn(page + 1)}
      hasNext={hasNext}
      busy={!data}
    />
  );
  const summary =
    !data || (!rows.length && page > 0)
      ? " "
      : hasNext
        ? t(grouped ? "sessions.tasksShowing" : "sessions.showing", {
            first: int(first),
            last: int(last),
          })
        : t(grouped ? "sessions.tasksSubtitle" : "sessions.subtitle", { count: last });
  const row = (s: SessionSummary, position = 0) => {
    const key = sessionKey(s);
    const autoOpen = Boolean(
      search && ((s.matchedChildIds?.length ?? 0) > 0 || (s.matchedAgentIds?.length ?? 0) > 0),
    );
    return (
      <SessionRow
        key={key}
        s={s}
        rawView={!grouped}
        eager={position < 9}
        open={expanded === key || autoOpen}
        onToggle={toggle}
        live={liveById.get(key)}
        share={share}
        device={s.deviceId ? (deviceById.get(s.deviceId) ?? null) : undefined}
      />
    );
  };
  return (
    <div className="px-2 pb-6">
      <PageHeader title={t("nav.sessions")} subtitle={summary}>
        <Segmented
          size="sm"
          value={viewMode}
          onChange={setViewMode}
          options={[
            { value: "tasks", label: t("sessions.viewTasks") },
            { value: "raw", label: t("sessions.viewRaw") },
          ]}
        />
        <SubscriptionChip />
        <DeviceFilter />
        <RangePicker state={rs} />
      </PageHeader>
      <div className="flex flex-col gap-4">
        <LiveSessions data={live.data} onPick={pickLive} />
        <button
          type="button"
          aria-expanded={view.monitor}
          aria-controls="session-monitor"
          onClick={view.showMonitor}
          className="glass-strong group flex min-h-11 items-center gap-2.5 rounded-[18px] px-4 text-[13px] text-ink-2 hover:text-ink"
        >
          <Activity size={16} className="text-accent" />
          {t("resources.title")} · {t("sessions.timeline")}
          <ChevronDown
            size={15}
            className={cn("ml-auto transition-transform", view.monitor && "rotate-180")}
          />
        </button>
        <div id="session-monitor" className={view.monitor ? "flex flex-col gap-4" : "hidden"}>
          {view.monitor && (
            <>
              <ResourcesPanel />
              <Timeline />
            </>
          )}
        </div>
        <Card eager index={1} padded={false}>
          <div ref={history} tabIndex={-1} className="scroll-mt-3 space-y-3 p-4 outline-none">
            <div className="flex flex-wrap items-center gap-3">
              <h2 className="mr-1 font-display text-[16px] font-medium tracking-tight text-ink">
                {t("sessions.history")}
              </h2>
              <TextField
                className="min-w-48 flex-1"
                type="search"
                aria-label={t("sessions.search")}
                icon={<Search size={14} />}
                placeholder={t("sessions.search")}
                value={view.input}
                onChange={(e) => filter(e.target.value, harness)}
              />
              {pager}
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              <Chip active={harness === null} onClick={() => filter(view.input, null)}>
                {t("sessions.all")}
              </Chip>
              {[...filters].map((h) => (
                <Chip
                  key={h}
                  active={harness === h}
                  icon={<HarnessLogo harness={h} size={16} />}
                  onClick={() => filter(view.input, harness === h ? null : h)}
                >
                  {harnessMeta(h).short}
                </Chip>
              ))}
              {projectId && (
                <Chip active onClick={() => closeLink("project")}>
                  <span className="max-w-52 truncate">{projectInfo.data?.name ?? "…"}</span>
                  <X size={12} />
                </Chip>
              )}
            </div>
          </div>
          <div className="px-2 pb-3" aria-busy={searching || result.isLoading}>
            {pending && (
              <LivePending
                s={pending}
                hidden={filtered}
                onClear={clearFilters}
                onClose={() => closeLink()}
              />
            )}
            {elsewhere && (
              <>
                <div className="hud px-3 py-2">{t("sessions.linked")}</div>
                <ul>{row(elsewhere)}</ul>
              </>
            )}
            {missing && (
              <div
                id="linked-message"
                role="status"
                className="sunken mx-2 mb-2 flex items-center gap-3 rounded-2xl px-3 py-2 text-[13px] text-ink-2"
              >
                {lookup.isError ? (
                  <ReadFailed retry={lookup.refetch} busy={lookup.isFetching} />
                ) : (
                  t("sessions.linkMissing")
                )}
                <span className="flex-1" />
                {filtered && (
                  <button
                    type="button"
                    onClick={clearFilters}
                    className="text-ink hover:underline"
                  >
                    {t("sessions.clearFilters")}
                  </button>
                )}
                <button
                  type="button"
                  aria-label={t("common.close")}
                  onClick={() => closeLink()}
                  className="grid size-8 place-items-center"
                >
                  <X size={14} />
                </button>
              </div>
            )}
            {(result.isLoading || searching) &&
              [0, 1, 2, 3, 4, 5].map((i) => <Skeleton key={i} className="mx-2 my-1.5 h-12" />)}
            {!searching && result.isError && (
              <ReadFailed retry={result.refetch} busy={result.isFetching} />
            )}
            {data && !data.length && !target && <NoResults text={t("sessions.noResults")} />}
            {groups.map((g) => (
              <section key={g.day} className="mb-2">
                <div className="flex items-center justify-between px-3 py-2">
                  <span className="hud">{g.day}</span>
                  <span className="num text-[11.5px] text-ink-3">
                    {(page > 0 || hasNext) && <span className="mr-2">{t("sessions.here")}</span>}
                    <RowCost row={addSums(g.rows)} />
                  </span>
                </div>
                <ul className="flex flex-col gap-0.5">{g.rows.map((s, i) => row(s, g.start + i))}</ul>
              </section>
            ))}
            {pager && data && <div className="flex justify-center py-3">{pager}</div>}
          </div>
        </Card>
      </div>
    </div>
  );
}

/** Memoized: a sync refetch hands back equal rows, so only changed rows re-render. */
const SessionRow = memo(function SessionRow({
  s,
  rawView,
  eager,
  open,
  onToggle,
  live,
  share,
  device,
}: {
  s: SessionSummary;
  rawView: boolean;
  eager: boolean;
  open: boolean;
  onToggle: (id: string) => void;
  live?: LiveSession;
  share: ShareView | null;
  device?: DeviceInfo | null;
}) {
  const { t } = useTranslation();
  const h = harnessMeta(s.harness);
  const project = s.projectName ?? t("projects.none");
  const key = `${s.harness}:${s.sessionId}`;
  const hasChildren = !rawView && isGroupedTask(s);
  const hasAgents = !hasChildren && hasAgentBreakdown(s);
  const [inspected, setInspected] = useState<{
    target: SessionSummary;
    isMainOwn: boolean;
  } | null>(null);

  useEffect(() => {
    if (!open) setInspected(null);
  }, [open]);

  const detailTarget = inspected?.target ?? s;
  const detailKey = `${detailTarget.harness}:${detailTarget.sessionId}`;
  const detail = (
    <>
      {hasChildren && (
        <div className="px-[68px] pt-1 pb-2">
          <div className="mb-1.5 flex items-center justify-between text-[11px] text-ink-4">
            <span>{t("sessions.taskBreakdownTitle")}</span>
            {inspected && (
              <button
                type="button"
                onClick={() => setInspected(null)}
                className="text-ink-2 hover:text-ink hover:underline"
              >
                {t("sessions.taskTotal")} ({shortSessionId(s.sessionId)})
              </button>
            )}
          </div>
          <TaskBreakdownList
            task={s}
            activeId={inspected?.target.sessionId ?? null}
            activeIsMainOwn={Boolean(inspected?.isMainOwn)}
            onSelect={(target, isMainOwn) => setInspected({ target, isMainOwn })}
          />
        </div>
      )}
      {hasAgents && (
        <div className="px-[68px] pt-1 pb-2">
          <div className="mb-1.5 text-[11px] text-ink-4">{t("sessions.agentBreakdownTitle")}</div>
          <AgentBreakdownList session={s} />
        </div>
      )}
      <PoolTiles view={share} rowKey={detailKey} className="px-[68px] pt-1 pb-2" />
      <SessionDetailGrid s={detailTarget} className="px-[68px] pt-1 pb-4" />
    </>
  );
  return (
    <li
      id={`session-${sessionKey(s)}`}
      className={cn(
        "rounded-[18px] transition-colors",
        eager || open
          ? "ccp-row-eager"
          : "[contain-intrinsic-size:auto_58px] [content-visibility:auto]",
        open ? "glass-strong" : "hover:bg-[var(--hairline-2)]",
      )}
    >
      <div className="flex items-center gap-3 px-3 py-2.5">
        <button
          type="button"
          aria-expanded={open}
          onClick={() => onToggle(sessionKey(s))}
          className="flex min-w-0 flex-1 items-center gap-3 text-left"
        >
          <span className="num w-[86px] shrink-0 text-[11px] text-ink-3">
            {clock(s.startedMs)}–{clock(s.lastActiveMs)}
          </span>
          <HarnessLogo harness={s.harness} size={22} />
          <span className="min-w-0 flex-1">
            <span className="flex min-w-0 flex-wrap items-center gap-1.5">
              <span className="truncate text-[13.5px] text-ink">{s.title ?? s.sessionId}</span>
              <SessionTaskBadges s={s} rawView={rawView} />
              {live && live.activity !== "ended" && (
                <span
                  className="pl-badge shrink-0"
                  style={
                    {
                      "--badge": isActive(live.activity) ? "var(--good)" : "var(--ink-3)",
                    } as CSSProperties
                  }
                >
                  <span
                    className="size-1.5 rounded-full"
                    style={{ background: ACTIVITY_COLOR[live.activity] }}
                  />
                  {t(`live.${live.activity}`)}
                </span>
              )}
              {device !== undefined && (
                <span
                  className="pl-badge shrink-0"
                  style={{ "--badge": "var(--cyan)" } as CSSProperties}
                  title={t("devices.ranOn", { name: device?.name ?? s.deviceId })}
                >
                  <DeviceIcon kind={device?.kind} size={11} />
                  {device?.name ?? s.deviceId?.slice(0, 8)}
                </span>
              )}
              {s.importedFrom && <ImportedBadge from={s.importedFrom} />}
            </span>
            <span className="mt-0.5 flex items-center gap-1.5 truncate text-[11.5px] text-ink-3">
              <span>{h.short}</span>·
              <span title={s.cwd ?? undefined} className={s.projectId ? undefined : "italic"}>
                {project}
              </span>
              <span>·</span>
              <span className="num">{t("sessions.requestsN", { n: int(s.requests) })}</span>
              {s.gitBranch && (
                <>
                  ·<GitBranch size={10} />
                  <span className="truncate font-mono">{s.gitBranch}</span>
                </>
              )}
            </span>
          </span>
          <span
            className="hidden max-w-[19%] items-center gap-1 overflow-hidden lg:flex"
            title={s.models.join(", ")}
          >
            {s.models.map((m) => (
              <span
                key={m}
                className="inline-flex min-w-0 items-center gap-1 px-1 font-mono text-[10.5px] text-ink-3"
              >
                <span
                  className="size-1.5 shrink-0 rounded-full"
                  style={{ background: tuned(modelColor(m)) }}
                />
                <span className="truncate">{shortModel(m)}</span>
              </span>
            ))}
          </span>
          <span
            className="num hidden w-14 shrink-0 text-right text-[11.5px] text-ink-3 md:block"
            title={t("sessions.wallSpanHint")}
          >
            {duration(taskWallSpanMs(s))}
          </span>
          <span className="num w-14 text-right text-[11.5px] text-ink-3">
            {tokens(totalTokens(s.tokens))}
          </span>
          <span className="num w-16 text-right text-[13.5px] text-ink">
            <RowCost row={s} units />
          </span>
          {share && <ShareCell view={share} rowKey={key} className="w-16 text-[11.5px]" />}
          <ChevronDown
            aria-hidden
            size={14}
            className={cn(
              "shrink-0 text-ink-3 transition-transform duration-200",
              open && "rotate-180",
            )}
          />
        </button>
        {s.deviceId ? <span aria-hidden className="w-[66px] shrink-0" /> : <RatingControls s={s} />}
      </div>
      {open && <div className="pl-enter">{detail}</div>}
    </li>
  );
});

function NoResults({ text }: { text: string }) {
  return <EmptyState icon={<Search size={16} />} text={text} />;
}
