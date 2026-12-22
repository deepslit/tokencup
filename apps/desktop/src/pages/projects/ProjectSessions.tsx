import { reportDate } from "../../lib/reportTime.ts";
import type {
  Harness,
  ProjectLongestItem,
  ProjectSummary,
  SessionSort,
  SessionSummary,
  TimeRange,
} from "@tokencup/contract";
import { useScope } from "@/lib/subscriptionView";
import {
  ArrowLeft,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  ExternalLink,
  GitBranch,
  List,
  MessagesSquare,
  Search,
} from "lucide-react";
import { useDeferredValue, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import { Link, useParams, useSearchParams } from "react-router";
import { BarList, StackBar } from "@/components/charts/BarList";
import { PageHeader } from "@/components/layout/PageHeader";
import { PoolTiles, useShareView, type ShareView } from "@/components/quota/QuotaShare";
import {
  AgentBreakdownList,
  SessionTaskBadges,
  TaskBreakdownList,
} from "@/components/sessions/TaskBreakdownList";
import { Card } from "@/components/ui/Card";
import { CostNote, RowCost } from "@/components/ui/Cost";
import { DeviceFilter } from "@/components/ui/DeviceFilter";
import { EmptyState } from "@/components/ui/EmptyState";
import { TextField } from "@/components/ui/form";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Skeleton, Stat } from "@/components/ui/misc";
import { Pager } from "@/components/ui/Pager";
import { RangePicker } from "@/components/ui/RangePicker";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { Segmented } from "@/components/ui/Segmented";
import { useProject, useQuotaShares, useSessions } from "@/data/queries";
import { cn } from "@/lib/cn";
import { clock, duration, int, locale, shortModel, tokens, totalTokens } from "@/lib/format";
import { HARNESS, harnessMeta, modelColor } from "@/lib/harness";
import { mixOfSum } from "@/lib/price";
import {
  PROJECT_SESSIONS_PAGE_SIZE,
  buildProjectRangeStats,
  buildProjectSessionsPageQuery,
  findSelectedInRows,
  resolveSelectedProjectSession,
  shouldTaskRowAutoExpand,
  sliceProjectSessionsPage,
} from "@/lib/projectSessionsView";
import { DAY, HOUR } from "@/lib/range";
import { historyUrl } from "@/lib/sessionList";
import {
  childRoleLabel,
  flattenTaskBreakdown,
  hasAgentBreakdown,
  isGroupedTask,
  isGuardianSession,
  shortSessionId,
  taskWallSpanMs,
} from "@/lib/taskGroups";
import { tuned } from "@/lib/tone";
import { Detail, RatingControls, SessionDetailGrid } from "@/pages/sessions/SessionDetail";
import { useProjectRange } from "./useProjectRange";

type ViewMode = "tasks" | "raw";

const len = (s: SessionSummary) => taskWallSpanMs(s);

interface NavEntry {
  key: string;
  domId: string;
  root: SessionSummary;
  target: SessionSummary;
  isMainOwn: boolean;
  isChild: boolean;
}

const rootKeyOf = (s: { harness: Harness; sessionId: string }) => `${s.harness}:${s.sessionId}`;

/**
 * /projects/:id/sessions — root tasks (grouped by verified same-project parent-child lineage by default)
 * or raw sessions of one project in the range: full-range stats on top (`get_project`), server-paginated
 * list on the left (`get_sessions`), and the selected task / main-own / child session beside it.
 */
export function ProjectSessionsPage() {
  const { t } = useTranslation();
  const { id = "" } = useParams();
  const rs = useProjectRange();
  const scope = useScope();
  const [params, setParams] = useSearchParams();
  const viewMode: ViewMode = params.get("view") === "raw" ? "raw" : "tasks";
  const grouped = viewMode === "tasks";

  const [search, setSearch] = useState("");
  const q = useDeferredValue(search.trim());
  const searching = search.trim() !== q;
  const [sort, setSort] = useState<SessionSort>("time");
  const [page, setPage] = useState(0);
  const [expandedTasks, setExpandedTasks] = useState<Set<string>>(() => new Set());

  useEffect(() => setPage(0), [q, sort, id, viewMode, rs.range.fromMs, rs.range.toMs]);

  const project = useProject(id, rs.range, scope);
  const pageQuery = useMemo(
    () =>
      buildProjectSessionsPageQuery({
        range: rs.range,
        projectId: id,
        search: q,
        grouped,
        sort,
        page,
        pageSize: PROJECT_SESSIONS_PAGE_SIZE,
      }),
    [grouped, id, page, q, rs.range, sort],
  );
  const sessions = useSessions(pageQuery, scope, Boolean(id) && !searching);
  const share = useShareView(useQuotaShares(rs.range, "session", { scope }).data);

  const ready = !searching && !sessions.isError && sessions.data != null;
  const { rows: pageRows, hasNext } = useMemo(
    () => sliceProjectSessionsPage(ready ? sessions.data : undefined, PROJECT_SESSIONS_PAGE_SIZE),
    [ready, sessions.data],
  );

  const selId = params.get("s");
  const rawHarness = params.get("h");
  const harness: Harness | null =
    rawHarness && Object.hasOwn(HARNESS, rawHarness) ? (rawHarness as Harness) : null;
  const selOwn = params.get("own") === "1";

  const onPageSelection = useMemo(
    () => findSelectedInRows(pageRows, selId, harness, selOwn, grouped),
    [grouped, harness, pageRows, selId, selOwn],
  );

  const lookup = useSessions(
    {
      range: rs.range,
      harness,
      projectId: id,
      search: null,
      sessionId: selId ?? undefined,
      groupByTask: grouped,
      limit: harness ? 1 : 16,
      offset: 0,
    },
    scope,
    Boolean(id && selId && ready && !onPageSelection),
  );

  const { resolved } = useMemo(
    () =>
      resolveSelectedProjectSession({
        pageRows,
        lookupRows: lookup.data,
        selId,
        harness,
        selOwn,
        grouped,
      }),
    [grouped, harness, lookup.data, pageRows, selId, selOwn],
  );

  // Auto-expand a root task when search matched one of its children or URL deep-linked to a child/own row.
  const isTaskOpen = (s: SessionSummary) =>
    shouldTaskRowAutoExpand({
      task: s,
      searchQuery: q,
      expandedKeys: expandedTasks,
      resolved,
    });

  const toggleExpand = (s: SessionSummary) => {
    const key = rootKeyOf(s);
    setExpandedTasks((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const selectByIdentity = (
    target: { harness: Harness; sessionId: string } | null,
    opts?: { isMainOwn?: boolean; nextPage?: number },
  ) => {
    const next = new URLSearchParams(params);
    if (target) {
      next.set("s", target.sessionId);
      next.set("h", target.harness);
      if (opts?.isMainOwn) next.set("own", "1");
      else next.delete("own");
    } else {
      next.delete("s");
      next.delete("h");
      next.delete("own");
    }
    if (opts?.nextPage != null) setPage(opts.nextPage);
    setParams(next, { replace: true });
  };

  const selectTarget = (
    target: SessionSummary | null,
    opts?: { isMainOwn?: boolean; keepPage?: number },
  ) => {
    selectByIdentity(target, { isMainOwn: opts?.isMainOwn, nextPage: opts?.keepPage });
  };

  const setViewMode = (mode: ViewMode) => {
    const next = new URLSearchParams(params);
    if (mode === "raw") next.set("view", "raw");
    else next.delete("view");
    next.delete("own");
    setPage(0);
    setParams(next, { replace: true });
  };

  const changePage = (n: number) => {
    const clamped = Math.max(0, n);
    if (selId) selectTarget(null, { keepPage: clamped });
    else setPage(clamped);
  };

  // Visible navigable entries on the current page for ↑ / ↓ / ← / → keyboard navigation
  const navEntries = useMemo<NavEntry[]>(() => {
    const out: NavEntry[] = [];
    for (const r of pageRows) {
      out.push({
        key: `root:${r.harness}:${r.sessionId}`,
        domId: `ps-${r.harness}-${r.sessionId}`,
        root: r,
        target: r,
        isMainOwn: false,
        isChild: false,
      });
      if (grouped && isTaskOpen(r)) {
        for (const item of flattenTaskBreakdown(r)) {
          const isMain = item.kind === "main_own";
          out.push({
            key: `${item.key}:${r.sessionId}`,
            domId: `ps-${r.harness}-${r.sessionId}`,
            root: r,
            target: item.summary,
            isMainOwn: isMain,
            isChild: !isMain,
          });
        }
      }
    }
    return out;
  }, [pageRows, grouped, expandedTasks, q, resolved]);

  const navIndex = resolved
    ? navEntries.findIndex(
        (e) =>
          e.target.sessionId === resolved.target.sessionId &&
          e.target.harness === resolved.target.harness &&
          e.isMainOwn === resolved.isMainOwn &&
          e.isChild === resolved.isChild,
      )
    : -1;

  const at = useRef(navIndex);
  at.current = navIndex;
  const step = useRef<(d: number) => void>(() => {});
  step.current = (d: number) => {
    if (navEntries.length === 0) return;
    const from = at.current;
    const next =
      from < 0
        ? d > 0
          ? 0
          : navEntries.length - 1
        : Math.min(navEntries.length - 1, Math.max(0, from + d));
    if (next === from) return;
    at.current = next;
    const entry = navEntries[next];
    selectTarget(entry.target, { isMainOwn: entry.isMainOwn });
    requestAnimationFrame(() =>
      document.getElementById(entry.domId)?.scrollIntoView({ block: "nearest" }),
    );
  };

  const arrowFold = useRef<(expand: boolean) => void>(() => {});
  arrowFold.current = (expand: boolean) => {
    if (!grouped || !resolved) return;
    const r = resolved.root;
    if (!isGroupedTask(r) && !hasAgentBreakdown(r)) return;
    const key = rootKeyOf(r);
    if (expand) {
      if (!isTaskOpen(r)) {
        setExpandedTasks((prev) => new Set(prev).add(key));
      }
    } else if (resolved.isChild || resolved.isMainOwn) {
      selectTarget(r);
    } else if (isTaskOpen(r)) {
      setExpandedTasks((prev) => {
        const next = new Set(prev);
        next.delete(key);
        return next;
      });
    }
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const el = e.target as HTMLElement | null;
      if (
        e.defaultPrevented ||
        e.isComposing ||
        e.ctrlKey ||
        e.altKey ||
        e.metaKey ||
        document.querySelector('dialog[open], [role="dialog"]')
      )
        return;
      if (
        el &&
        (el.closest('input, textarea, select, [role="tablist"], [role="listbox"], [role="menu"]') ||
          el.isContentEditable)
      )
        return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        step.current(e.key === "ArrowDown" ? 1 : -1);
      } else if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
        e.preventDefault();
        arrowFold.current(e.key === "ArrowRight");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const projectForStats: ProjectSummary | null | undefined = project.isLoading
    ? undefined
    : (project.data ?? null);
  const fullStats = useMemo(
    () => buildProjectRangeStats(projectForStats, rs.range, grouped),
    [grouped, projectForStats, rs.range],
  );

  const name = project.data?.name ?? pageRows[0]?.projectName ?? (project.isLoading ? "…" : id);
  const pagerTotal =
    !q && fullStats
      ? fullStats.count
      : page === 0 && ready && !hasNext
        ? pageRows.length
        : undefined;

  const backParams = new URLSearchParams(params);
  backParams.delete("s");
  backParams.delete("h");
  backParams.delete("own");
  backParams.delete("view");
  backParams.set("p", id);
  const back = "/projects?" + backParams;

  const listLoading = (sessions.isLoading || searching) && !ready;

  return (
    <div className="px-2 pb-6">
      <PageHeader
        title={
          <span className="flex min-w-0 items-center gap-2">
            <Link
              to={back}
              aria-label={t("projects.backToProject")}
              title={t("projects.backToProject")}
              className="glass-strong flex size-9 shrink-0 items-center justify-center rounded-full text-ink-3 hover:text-ink"
            >
              <ArrowLeft size={16} />
            </Link>
            <span className="truncate">{name}</span>
          </span>
        }
        subtitle={
          <span className="flex flex-wrap items-center gap-x-2">
            {fullStats
              ? grouped
                ? t("projects.tasksOf", { tasks: fullStats.rootTasks, raw: fullStats.rawCount })
                : t("projects.sessionsOf", { count: fullStats.rawCount })
              : " "}
            <Link
              to={historyUrl(params, id)}
              className="inline-flex items-center gap-1 text-ink-4 hover:text-ink"
            >
              <ExternalLink size={11} /> {t("projects.openInSessions")}
            </Link>
          </span>
        }
      >
        <Segmented
          size="sm"
          value={viewMode}
          onChange={setViewMode}
          options={[
            { value: "tasks", label: t("sessions.viewTasks") },
            { value: "raw", label: t("sessions.viewRaw") },
          ]}
        />
        <DeviceFilter />
        <RangePicker state={rs} />
      </PageHeader>

      <div className="flex flex-col gap-4">
        {project.isError && project.data === undefined ? (
          <ReadFailed retry={() => project.refetch()} busy={project.isFetching} />
        ) : (
          <StatsCard
            project={projectForStats}
            grouped={grouped}
            range={rs.range}
            byModel={project.data?.byModel}
            onPickLongest={(item) => {
              setSearch("");
              selectByIdentity({ harness: item.harness, sessionId: item.sessionId });
            }}
          />
        )}

        <div className="grid grid-cols-12 gap-4">
          <Card
            index={2}
            padded={false}
            className={cn("col-span-12 lg:col-span-5", resolved && "max-lg:hidden")}
          >
            <div className="flex flex-wrap items-center gap-2 p-4 pb-2">
              <TextField
                type="search"
                aria-label={t("projects.searchSessions")}
                className="min-w-0 flex-1"
                icon={<Search size={14} />}
                placeholder={t("projects.searchSessions")}
                value={search}
                onChange={(e) => {
                  setSearch(e.target.value);
                  if (selId) selectTarget(null, { keepPage: 0 });
                }}
              />
              <Segmented
                size="sm"
                value={sort}
                onChange={setSort}
                options={[
                  { value: "time", label: t("projects.sortTime") },
                  { value: "cost", label: t("projects.sortCost") },
                  { value: "duration", label: t("projects.sortDuration") },
                ]}
              />
            </div>
            {(page > 0 || hasNext) && (
              <div className="flex justify-end px-4 pb-2">
                <Pager
                  page={page}
                  total={pagerTotal}
                  onFirst={() => changePage(0)}
                  onPrev={() => changePage(page - 1)}
                  onNext={() => changePage(page + 1)}
                  hasNext={hasNext}
                  busy={sessions.isFetching}
                />
              </div>
            )}
            {sessions.isError && !ready ? (
              <div className="p-4 pt-1">
                <ReadFailed retry={() => sessions.refetch()} busy={sessions.isFetching} />
              </div>
            ) : (
              <ul
                key={JSON.stringify([page, q, sort, viewMode])}
                className="flex max-h-[calc(100vh-220px)] flex-col gap-1 overflow-y-auto px-2 pb-3"
              >
                {listLoading &&
                  [0, 1, 2, 3, 4, 5].map((i) => <Skeleton key={i} className="mx-2 my-1 h-12" />)}
                {ready && pageRows.length === 0 && (
                  <li>
                    <EmptyState
                      icon={<MessagesSquare size={16} />}
                      text={t(q ? "sessions.noResults" : "projects.noSessions")}
                    />
                  </li>
                )}
                {pageRows.map((s) => {
                  const open = grouped && isTaskOpen(s);
                  const rootSelected =
                    resolved?.root.sessionId === s.sessionId &&
                    resolved.root.harness === s.harness &&
                    !resolved.isChild &&
                    !resolved.isMainOwn;
                  const activeChildId =
                    resolved?.root.sessionId === s.sessionId &&
                    resolved.root.harness === s.harness &&
                    (resolved.isChild || resolved.isMainOwn)
                      ? resolved.target.sessionId
                      : null;
                  return (
                    <Row
                      key={s.harness + ":" + s.sessionId}
                      s={s}
                      sort={sort}
                      rawView={!grouped}
                      open={open}
                      active={rootSelected}
                      activeChildId={activeChildId}
                      activeIsMainOwn={Boolean(resolved?.isMainOwn)}
                      onClick={() => selectTarget(s)}
                      onToggleExpand={() => toggleExpand(s)}
                      onPickBreakdown={(target, isMainOwn) => selectTarget(target, { isMainOwn })}
                    />
                  );
                })}
              </ul>
            )}
          </Card>

          <div className={cn("col-span-12 lg:col-span-7", !resolved && "max-lg:hidden")}>
            {resolved ? (
              <DetailPanel
                s={resolved.target}
                parentTask={resolved.isChild || resolved.isMainOwn ? resolved.root : null}
                isMainOwn={resolved.isMainOwn}
                pos={navIndex}
                total={navEntries.length}
                share={share}
                onStep={(d) => step.current(d)}
                onClose={() => selectTarget(null)}
                onSelectTarget={(target, isMainOwn) => selectTarget(target, { isMainOwn })}
                projectId={id}
              />
            ) : selId && lookup.isLoading ? (
              <Card index={3} className="lg:sticky lg:top-4">
                <Skeleton className="h-[260px]" />
              </Card>
            ) : (
              <Card index={3} className="lg:sticky lg:top-4">
                <EmptyState
                  icon={<List size={16} />}
                  text={t(selId && ready && !lookup.isFetching ? "projects.noSessions" : "projects.pickSession")}
                />
              </Card>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

/* ── stats ── */

const tick = (ts: number, bucketMs: number) =>
  bucketMs === HOUR
    ? clock(ts)
    : reportDate(ts).toLocaleDateString(locale(), { month: "numeric", day: "numeric" });

function StatsCard({
  project,
  grouped,
  range,
  byModel,
  onPickLongest,
}: {
  project: ProjectSummary | null | undefined;
  grouped: boolean;
  range: TimeRange;
  byModel: ProjectSummary["byModel"] | undefined;
  onPickLongest: (item: ProjectLongestItem) => void;
}) {
  const { t } = useTranslation();
  const st = useMemo(
    () => buildProjectRangeStats(project, range, grouped),
    [grouped, project, range],
  );
  if (!st)
    return (
      <Card index={1}>
        <Skeleton className="h-[180px]" />
      </Card>
    );
  const peak = Math.max(1, ...st.buckets.map((b) => b.n));
  const bucketLabel =
    st.bucketMs === HOUR
      ? t("projects.perHour")
      : st.bucketMs === DAY
        ? t("projects.perDay")
        : t("projects.perWeek");
  const worked = (st.busy ?? 0) + (st.awaiting ?? 0);
  const mix = mixOfSum(st.cost.costUsd, st.cost);
  const effectiveByModel = byModel ?? (project === null ? [] : undefined);
  return (
    <Card index={1} glow={[{ tone: "violet", className: "-top-24 -right-10", size: 300 }]}>
      <div className="grid grid-cols-2 gap-4 sm:grid-cols-3 xl:grid-cols-6">
        <Stat
          label={grouped ? t("projects.tasksCountLabel") : t("common.sessions")}
          value={int(st.count)}
          sub={t("projects.rawSessionsSub", {
            raw: int(st.rawCount),
            req: int(st.requests),
          })}
        />
        <Stat
          label={grouped ? t("projects.knownEstimate") : t("projects.totalCost")}
          value={<RowCost row={st.cost} units />}
          sub={<CostNote mix={mix} className="text-[11px]" />}
        />
        <Stat label={t("common.tokens")} value={tokens(st.tokens)} />
        <Stat label={t("projects.avgSession")} value={duration(st.avg)} />
        <Stat
          label={t("projects.longest")}
          value={st.longest ? duration(st.longest.durationMs) : "—"}
          sub={
            st.longest ? (
              <button
                type="button"
                onClick={() => onPickLongest(st.longest!)}
                className="max-w-full truncate text-left hover:text-ink"
              >
                {st.longest.title ?? st.longest.sessionId}
              </button>
            ) : undefined
          }
        />
        {worked > 0 ? (
          <div className="min-w-0">
            <div className="mb-1 text-[11.5px] font-medium text-ink-3">
              {t("projects.busyVsWaiting")}
            </div>
            <div className="num text-[15px] leading-tight text-ink">
              {duration(st.busy ?? 0)} <span className="text-ink-4">/</span>{" "}
              {duration(st.awaiting ?? 0)}
            </div>
            <div className="sunken mt-2 flex h-1.5 overflow-hidden rounded-full">
              <span style={{ flexGrow: st.busy ?? 0, flexBasis: 0, background: "var(--good)" }} />
              <span
                style={{ flexGrow: st.awaiting ?? 0, flexBasis: 0, background: "var(--warn)" }}
              />
            </div>
          </div>
        ) : (
          <Stat label={t("projects.busyVsWaiting")} value="—" />
        )}
      </div>

      <div className="mt-5 grid grid-cols-12 gap-x-6 gap-y-4 border-t border-hairline-2 pt-4">
        <div className="col-span-12 xl:col-span-5">
          <div className="hud mb-2">{bucketLabel}</div>
          <div className="flex h-[64px] items-end gap-[2px]">
            {st.buckets.map((b) => (
              <span
                key={b.ts}
                title={`${tick(b.ts, st.bucketMs)} · ${b.n}`}
                className="h-full min-w-0 flex-1 origin-bottom rounded-[2px]"
                style={
                  {
                    transform: `scaleY(${b.n ? Math.max(0.06, b.n / peak) : 0.03})`,
                    background: b.n ? "var(--accent)" : "var(--hairline)",
                  } as CSSProperties
                }
              />
            ))}
          </div>
          {st.buckets.length > 0 && (
            <div className="num mt-1 flex justify-between text-[10.5px] text-ink-4">
              <span>{tick(st.buckets[0].ts, st.bucketMs)}</span>
              <span>{tick(st.buckets[st.buckets.length - 1].ts, st.bucketMs)}</span>
            </div>
          )}
        </div>
        <div className="col-span-12 md:col-span-6 xl:col-span-3">
          <div className="hud mb-2">{t("projects.byHarness")}</div>
          <StackBar
            parts={st.harness.map((h) => ({
              key: h.key,
              value: h.cost.costUsd || h.count,
              color: harnessMeta(h.key).color,
            }))}
            height={8}
          />
          <ul className="mt-2 flex flex-col gap-1">
            {st.harness.map((h) => (
              <li key={h.key} className="flex items-center gap-2 text-[12px]">
                <HarnessLogo harness={h.key} size={14} />
                <span className="min-w-0 flex-1 truncate text-ink-2">
                  {harnessMeta(h.key).short}
                </span>
                <span className="num text-ink-4">{int(h.count)}</span>
                <span className="num w-14 text-right text-ink">
                  <RowCost row={h.cost} />
                </span>
              </li>
            ))}
          </ul>
        </div>
        <div className="col-span-12 md:col-span-6 xl:col-span-4">
          <div className="hud mb-1">{t("projects.modelMix")}</div>
          {effectiveByModel ? (
            <BarList
              rows={effectiveByModel.slice(0, 4).map((m) => ({
                key: m.key,
                label: <span className="font-mono text-[11.5px]">{shortModel(m.key)}</span>,
                value: m.costUsd,
                display: <RowCost row={m} />,
                color: modelColor(m.key),
                leading: <HarnessLogo harness={m.harness} size={14} />,
              }))}
            />
          ) : (
            <Skeleton className="h-24" />
          )}
        </div>
      </div>
    </Card>
  );
}

/* ── list + detail ── */

function formatTimeWindow(s: SessionSummary) {
  const startDay = reportDate(s.startedMs).toLocaleDateString(locale(), {
    month: "numeric",
    day: "numeric",
  });
  const endDay = reportDate(s.lastActiveMs).toLocaleDateString(locale(), {
    month: "numeric",
    day: "numeric",
  });
  if (startDay === endDay) {
    return `${startDay} ${clock(s.startedMs)}–${clock(s.lastActiveMs)}`;
  }
  return `${startDay} ${clock(s.startedMs)} → ${endDay} ${clock(s.lastActiveMs)}`;
}

function Row({
  s,
  sort,
  rawView,
  open,
  active,
  activeChildId,
  activeIsMainOwn,
  onClick,
  onToggleExpand,
  onPickBreakdown,
}: {
  s: SessionSummary;
  sort: SessionSort;
  rawView: boolean;
  open: boolean;
  active: boolean;
  activeChildId: string | null;
  activeIsMainOwn: boolean;
  onClick: () => void;
  onToggleExpand: () => void;
  onPickBreakdown: (target: SessionSummary, isMainOwn: boolean) => void;
}) {
  const { t } = useTranslation();
  const hasChildren = !rawView && isGroupedTask(s);
  const hasAgents = !hasChildren && hasAgentBreakdown(s);
  const expandable = hasChildren || hasAgents;
  return (
    <li
      id={`ps-${s.harness}-${s.sessionId}`}
      className={cn(
        "rounded-[16px] transition-colors",
        !open && "[contain-intrinsic-size:auto_56px] [content-visibility:auto]",
        active ? "glass-strong" : open ? "bg-[var(--hairline-2)]/50" : "hover:bg-[var(--hairline-2)]",
      )}
    >
      <div className="flex items-center gap-1.5 px-2 py-2">
        {expandable ? (
          <button
            type="button"
            aria-expanded={open}
            aria-label={t(
              hasChildren
                ? open
                  ? "sessions.collapseTask"
                  : "sessions.expandTask"
                : open
                  ? "sessions.collapseAgents"
                  : "sessions.expandAgents",
            )}
            title={t(
              hasChildren
                ? open
                  ? "sessions.collapseTask"
                  : "sessions.expandTask"
                : open
                  ? "sessions.collapseAgents"
                  : "sessions.expandAgents",
            )}
            onClick={(e) => {
              e.stopPropagation();
              onToggleExpand();
            }}
            className="flex size-6 shrink-0 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink"
          >
            <ChevronRight
              size={14}
              className={cn("transition-transform duration-150", open && "rotate-90")}
            />
          </button>
        ) : (
          <span aria-hidden className="w-2 shrink-0" />
        )}
        <button
          type="button"
          onClick={onClick}
          aria-current={active || undefined}
          className="flex min-w-0 flex-1 items-center gap-2.5 text-left"
        >
          <HarnessLogo harness={s.harness} size={18} />
          <span className="min-w-0 flex-1">
            <span className="flex min-w-0 flex-wrap items-center gap-1.5">
              <span className="truncate text-[13px] font-medium text-ink">
                {s.title ?? s.sessionId}
              </span>
              <SessionTaskBadges s={s} rawView={rawView} />
            </span>
            <span className="mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 truncate text-[11px] text-ink-4">
              <span className="num">{formatTimeWindow(s)}</span>
              <span>·</span>
              <span className="num">{t("sessions.requestsN", { n: int(s.requests) })}</span>
              {s.models[0] && (
                <>
                  <span>·</span>
                  <span className="font-mono">{shortModel(s.models[0])}</span>
                </>
              )}
              {s.gitBranch && (
                <>
                  <span>·</span>
                  <GitBranch size={10} />
                  <span className="truncate font-mono">{s.gitBranch}</span>
                </>
              )}
            </span>
          </span>
          <span
            className={cn(
              "num w-12 shrink-0 text-right text-[11.5px]",
              sort === "duration" ? "text-ink" : "text-ink-3",
            )}
            title={t("sessions.wallSpanHint")}
          >
            {duration(len(s))}
          </span>
          <span
            className={cn(
              "num w-16 shrink-0 text-right text-[12.5px]",
              sort === "cost" ? "text-ink" : "text-ink-2",
            )}
          >
            <RowCost row={s} units />
          </span>
        </button>
      </div>

      {open && hasChildren && (
        <div className="px-2 pb-2.5 pt-0.5">
          <TaskBreakdownList
            task={s}
            compact
            activeId={activeChildId}
            activeIsMainOwn={activeIsMainOwn}
            onSelect={onPickBreakdown}
          />
        </div>
      )}
      {open && hasAgents && (
        <div className="px-2 pb-2.5 pt-0.5">
          <AgentBreakdownList session={s} compact />
        </div>
      )}
    </li>
  );
}

function DetailPanel({
  s,
  parentTask,
  isMainOwn,
  pos,
  total,
  share,
  onStep,
  onClose,
  onSelectTarget,
  projectId,
}: {
  s: SessionSummary;
  parentTask: SessionSummary | null;
  isMainOwn: boolean;
  pos: number;
  total: number;
  share: ShareView | null;
  onStep: (d: number) => void;
  onClose: () => void;
  onSelectTarget: (target: SessionSummary, isMainOwn: boolean) => void;
  projectId: string;
}) {
  const { t } = useTranslation();
  const [params] = useSearchParams();
  const h = harnessMeta(s.harness);
  const worked = (s.busyMs ?? 0) + (s.awaitingUserMs ?? 0);
  const mix = mixOfSum(s.costUsd, s);
  const day = (ms: number) =>
    reportDate(ms).toLocaleDateString(locale(), { month: "short", day: "numeric", weekday: "short" });
  const roleInfo = !isGroupedTask(s) && s.parentSessionId ? childRoleLabel(s) : null;
  const shareKey = `${s.harness}:${s.sessionId}`;

  return (
    <Card
      index={3}
      className="lg:sticky lg:top-4"
      key={`${s.harness}:${s.sessionId}:${isMainOwn ? "own" : "merged"}`}
    >
      <div className="flex items-center gap-1">
        <button
          type="button"
          onClick={onClose}
          className="inline-flex h-8 items-center gap-1 rounded-full px-2.5 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink lg:hidden"
        >
          <ArrowLeft size={13} /> {t("projects.backToList")}
        </button>
        {parentTask && (
          <button
            type="button"
            onClick={() => onSelectTarget(parentTask, false)}
            className="inline-flex h-7 items-center gap-1 rounded-full bg-[var(--hairline-2)] px-2.5 text-[11.5px] text-ink-2 hover:text-ink"
          >
            <ArrowLeft size={12} /> {t("sessions.parentTask")}:{" "}
            <span className="max-w-44 truncate font-medium">
              {parentTask.title ?? shortSessionId(parentTask.sessionId)}
            </span>
          </button>
        )}
        <span className="flex-1" />
        {pos >= 0 && (
          <span className="num px-2 text-[11.5px] text-ink-4">{`${pos + 1} / ${total}`}</span>
        )}
        <button
          type="button"
          aria-label={t("projects.prevSession")}
          title={`${t("projects.prevSession")} (↑)`}
          disabled={pos <= 0}
          onClick={() => onStep(-1)}
          className="flex size-8 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink disabled:opacity-30"
        >
          <ChevronUp size={15} />
        </button>
        <button
          type="button"
          aria-label={t("projects.nextSession")}
          title={`${t("projects.nextSession")} (↓)`}
          disabled={pos < 0 || pos >= total - 1}
          onClick={() => onStep(1)}
          className="flex size-8 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink disabled:opacity-30"
        >
          <ChevronDown size={15} />
        </button>
      </div>

      <div className="pl-enter mt-1 flex items-start gap-3">
        <HarnessLogo harness={s.harness} size={32} />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="font-display text-[20px] leading-snug font-light text-ink">
              {s.title ?? s.sessionId}
            </h2>
            {isMainOwn && (
              <span
                className="pl-badge"
                style={{ "--badge": "var(--accent)" } as CSSProperties}
              >
                {t("sessions.mainOwn")}
              </span>
            )}
            {roleInfo && (
              <span
                className="pl-badge"
                style={{ "--badge": "var(--ink-2)" } as CSSProperties}
              >
                {roleInfo.label}
              </span>
            )}
            <SessionTaskBadges s={s} />
          </div>
          <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11.5px] text-ink-3">
            <span>{h.name}</span>
            <span className="font-mono text-ink-4">#{shortSessionId(s.sessionId)}</span>
            {s.gitBranch && (
              <span className="inline-flex items-center gap-1 font-mono">
                <GitBranch size={10} /> {s.gitBranch}
              </span>
            )}
            <span className="num">
              {day(s.startedMs)} {clock(s.startedMs)} →{" "}
              {day(s.lastActiveMs) === day(s.startedMs) ? "" : day(s.lastActiveMs) + " "}
              {clock(s.lastActiveMs)}
            </span>
          </div>
          {s.cwd && (
            <div className="mt-0.5 truncate font-mono text-[10.5px] text-ink-4" title={s.cwd}>
              {s.cwd}
            </div>
          )}
        </div>
        <div className="shrink-0 text-right">
          <div className="num text-[30px] leading-none font-extralight text-ink">
            <RowCost row={s} units />
          </div>
          <CostNote mix={mix} className="mt-1 block text-[11px]" />
          <div className="num mt-1 text-[11.5px] text-ink-3">
            {t("sessions.requestsN", { n: int(s.requests) })} · {tokens(totalTokens(s.tokens))} tok
          </div>
        </div>
      </div>

      <div className="mt-2 text-[11px] text-ink-4">{t("sessions.costBasisNote")}</div>
      <PoolTiles view={share} rowKey={shareKey} className="mt-2" />

      {isGroupedTask(s) && (
        <div className="mt-4">
          <div className="hud mb-1.5">{t("sessions.taskBreakdownTitle")}</div>
          <TaskBreakdownList task={s} onSelect={onSelectTarget} />
        </div>
      )}
      {!isGroupedTask(s) && hasAgentBreakdown(s) && (
        <div className="mt-4">
          <div className="hud mb-1.5">{t("sessions.agentBreakdownTitle")}</div>
          <AgentBreakdownList session={s} />
        </div>
      )}

      {worked > 0 && (
        <div className="mt-4">
          <div className="sunken flex h-2 overflow-hidden rounded-full">
            <span style={{ flexGrow: s.busyMs ?? 0, flexBasis: 0, background: "var(--good)" }} />
            <span
              style={{ flexGrow: s.awaitingUserMs ?? 0, flexBasis: 0, background: "var(--warn)" }}
            />
          </div>
          <div className="mt-1 flex justify-between text-[11px] text-ink-3">
            <span>
              {t("sessions.busy")} {duration(s.busyMs ?? 0)}
            </span>
            <span>
              {t("sessions.awaiting")} {duration(s.awaitingUserMs ?? 0)}
            </span>
          </div>
        </div>
      )}

      <div className="mt-4 flex flex-wrap items-center gap-x-3 gap-y-1">
        {s.models.map((m) => (
          <span key={m} className="inline-flex items-center gap-1 font-mono text-[11px] text-ink-2">
            <span
              className="size-1.5 rounded-full"
              style={{ background: tuned(modelColor(m)) }}
            />
            {shortModel(m)}
          </span>
        ))}
        {s.efforts?.length ? (
          <span className="rounded-full bg-[var(--hairline-2)] px-2 py-0.5 font-mono text-[10.5px] text-ink-3">
            {t("sessions.effortLabel")}: {s.efforts.join(", ")}
          </span>
        ) : null}
        {isGuardianSession(s) && (
          <span className="rounded-full bg-[var(--hairline-2)] px-2 py-0.5 text-[10.5px] text-ink-3">
            {t("sessions.guardianReview")}
          </span>
        )}
      </div>

      <SessionDetailGrid s={s} className="mt-4 border-t border-hairline-2 pt-4" />
      {s.parentSessionId && (
        <div className="mt-2 grid grid-cols-2 gap-x-8 gap-y-2 text-[12px] md:grid-cols-4">
          <Detail
            label={t("sessions.parentTask")}
            value={<span className="font-mono text-[11px] break-all">{s.parentSessionId}</span>}
          />
          {roleInfo && <Detail label={t("sessions.colRole")} value={roleInfo.label} />}
        </div>
      )}

      <div className="mt-4 flex items-center gap-1 border-t border-hairline-2 pt-3">
        <RatingControls s={s} />
        <span className="flex-1" />
        <Link
          to={historyUrl(params, projectId, s)}
          className="inline-flex h-8 items-center gap-1.5 rounded-full px-3 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink"
        >
          <ExternalLink size={12} /> {t("projects.openInSessions")}
        </Link>
      </div>
    </Card>
  );
}
