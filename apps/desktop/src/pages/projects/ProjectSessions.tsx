import type { Harness, ProjectSummary, SessionSummary, TimeRange } from "@tokencup/contract";
import { useScope } from "@/lib/subscriptionView";
import { ArrowLeft, ChevronDown, ChevronUp, ExternalLink, GitBranch, List, MessagesSquare, Search } from "lucide-react";
import { useDeferredValue, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import { Link, useParams, useSearchParams } from "react-router";
import { BarList, StackBar } from "@/components/charts/BarList";
import { PageHeader } from "@/components/layout/PageHeader";
import { Card } from "@/components/ui/Card";
import { DeviceFilter } from "@/components/ui/DeviceFilter";
import { EmptyState } from "@/components/ui/EmptyState";
import { TextField } from "@/components/ui/form";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Skeleton, Stat } from "@/components/ui/misc";
import { RangePicker } from "@/components/ui/RangePicker";
import { Segmented } from "@/components/ui/Segmented";
import { RowCost } from "@/components/ui/Cost";
import { useProject, useSessions } from "@/data/queries";
import { useProjectRange } from "./useProjectRange";
import { Pager } from "@/components/ui/Pager";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { cn } from "@/lib/cn";
import { clock, duration, int, locale, shortModel, tokens, totalTokens } from "@/lib/format";
import { addSums, type CostSum } from "@/lib/price";
import { harnessMeta, modelColor } from "@/lib/harness";
import { DAY, HOUR, dayStart } from "@/lib/range";
import { tuned } from "@/lib/tone";
import { RatingControls, SessionDetailGrid } from "@/pages/sessions/SessionDetail";
import { historyUrl } from "@/lib/sessionList";

/** One `get_sessions` call for the whole project in range (stats need every row); the list renders it in pages. */
const CAP = 2000;
const PAGE = 80;

type SortKey = "time" | "cost" | "duration";
const len = (s: SessionSummary) => s.lastActiveMs - s.startedMs;
const SORT: Record<SortKey, (a: SessionSummary, b: SessionSummary) => number> = {
  time: (a, b) => b.lastActiveMs - a.lastActiveMs,
  cost: (a, b) => b.costUsd - a.costUsd,
  duration: (a, b) => len(b) - len(a),
};

/**
 * /projects/:id/sessions — every session of one project in the range: stats on top, the list on the left,
 * the selected session beside it (or instead of it on a narrow window). `?s=<sessionId>` is the selection;
 * ↑ / ↓ step through the list. No polling: the data refreshes on `usage://updated` like every list.
 */
export function ProjectSessionsPage() {
  const { t } = useTranslation();
  const { id = "" } = useParams();
  const rs = useProjectRange();
  const scope = useScope();
  const project = useProject(id, rs.range, scope);
  const sessions = useSessions({ range: rs.range, harness: null, projectId: id, search: null, limit: CAP + 1, offset: 0 }, scope);
  const { isLoading } = sessions;
  const data = useMemo(() => sessions.data?.slice(0, CAP), [sessions.data]);
  const [params, setParams] = useSearchParams();
  const [search, setSearch] = useState("");
  const q = useDeferredValue(search.trim().toLowerCase());
  const [sort, setSort] = useState<SortKey>("time");
  const [page, setPage] = useState(0);

  const rows = useMemo(() => {
    const all = data ?? [];
    const hit = (s: SessionSummary) =>
      !q ||
      (s.title ?? "").toLowerCase().includes(q) ||
      (s.gitBranch ?? "").toLowerCase().includes(q) ||
      (s.cwd ?? "").toLowerCase().includes(q) ||
      s.sessionId.toLowerCase().includes(q) ||
      s.models.some((m) => m.toLowerCase().includes(q));
    return all.filter(hit).sort(SORT[sort]);
  }, [data, q, sort]);
  useEffect(() => setPage(0), [q, sort, id, rs.range.fromMs, rs.range.toMs]);

  const selId = params.get("s");
  const harness = params.get("h");
  const index = selId ? rows.findIndex((s) => s.sessionId === selId && (!harness || s.harness === harness)) : -1;
  const sel = index >= 0 ? rows[index] : null;
  const current = index >= 0 ? Math.floor(index / PAGE) : Math.min(page, Math.max(0, Math.ceil(rows.length / PAGE) - 1));
  const select = (s: SessionSummary | null) => {
    const next = new URLSearchParams(params);
    if (s) {
      next.set("s", s.sessionId);
      next.set("h", s.harness);
    } else {
      next.delete("s");
      next.delete("h");
    }
    setPage(current);
    setParams(next, { replace: true });
  };
  const changePage = (n: number) => {
    if (selId) select(null);
    setPage(n);
  };

  // ↑ / ↓ step through the list (not while typing); the step reveals more rows and keeps the row in view
  // (`at` runs ahead of the URL so a held-down key doesn't repeat the same step before React re-renders)
  const at = useRef(index);
  at.current = index;
  const step = useRef<(d: number) => void>(() => {});
  step.current = (d: number) => {
    if (rows.length === 0) return;
    const from = at.current;
    const next = from < 0 ? (d > 0 ? 0 : rows.length - 1) : Math.min(rows.length - 1, Math.max(0, from + d));
    if (next === from) return;
    at.current = next;
    select(rows[next]);
    requestAnimationFrame(() => document.getElementById(`ps-${rows[next].harness}-${rows[next].sessionId}`)?.scrollIntoView({ block: "nearest" }));
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const el = e.target as HTMLElement | null;
      if (e.defaultPrevented || e.isComposing || e.ctrlKey || e.altKey || e.metaKey || document.querySelector('dialog[open], [role="dialog"]')) return;
      if (el && (el.closest('input, textarea, select, [role="tablist"], [role="listbox"], [role="menu"]') || el.isContentEditable)) return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        step.current(e.key === "ArrowDown" ? 1 : -1);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const name = project.data?.name ?? data?.[0]?.projectName ?? "…";
  const backParams = new URLSearchParams(params);
  backParams.delete("s");
  backParams.delete("h");
  backParams.set("p", id);
  const back = "/projects?" + backParams;

  return (
    <div className="px-2 pb-6">
      <PageHeader
        title={
          <span className="flex min-w-0 items-center gap-2">
            <Link to={back} aria-label={t("projects.backToProject")} title={t("projects.backToProject")} className="glass-strong flex size-9 shrink-0 items-center justify-center rounded-full text-ink-3 hover:text-ink">
              <ArrowLeft size={16} />
            </Link>
            <span className="truncate">{name}</span>
          </span>
        }
        subtitle={
          <span className="flex flex-wrap items-center gap-x-2">
            {data ? t("projects.sessionsOf", { count: data.length }) : " "}
            <Link to={historyUrl(params, id)} className="inline-flex items-center gap-1 text-ink-4 hover:text-ink">
              <ExternalLink size={11} /> {t("projects.openInSessions")}
            </Link>
          </span>
        }
      >
        <DeviceFilter />
        <RangePicker state={rs} />
      </PageHeader>

      <div className="flex flex-col gap-4">
        {sessions.isError && !data ? <ReadFailed retry={() => sessions.refetch()} busy={sessions.isFetching} /> :
          <StatsCard sessions={data} range={rs.range} byModel={project.data?.byModel} onPick={(s) => { setSearch(""); select(s); }} capped={(sessions.data?.length ?? 0) > CAP} />}

        <div className="grid grid-cols-12 gap-4">
          <Card index={2} padded={false} className={cn("col-span-12 lg:col-span-5", sel && "max-lg:hidden")}>
            <div className="flex flex-wrap items-center gap-2 p-4 pb-2">
              <TextField type="search" aria-label={t("projects.searchSessions")} className="min-w-0 flex-1" icon={<Search size={14} />} placeholder={t("projects.searchSessions")} value={search} onChange={(e) => { setSearch(e.target.value); if (selId) select(null); }} />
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
            {rows.length > PAGE && (
              <div className="flex justify-end px-4 pb-2">
                <Pager page={current} total={rows.length} onFirst={() => changePage(0)} onPrev={() => changePage(current - 1)}
                  onNext={() => changePage(current + 1)} hasNext={(current + 1) * PAGE < rows.length} />
              </div>
            )}
            <ul key={JSON.stringify([current, q, sort])} className="flex max-h-[calc(100vh-220px)] flex-col gap-0.5 overflow-y-auto px-2 pb-3">
              {isLoading && !data && [0, 1, 2, 3, 4, 5].map((i) => <Skeleton key={i} className="mx-2 my-1 h-12" />)}
              {data && rows.length === 0 && (
                <li>
                  <EmptyState icon={<MessagesSquare size={16} />} text={t(q ? "sessions.noResults" : "projects.noSessions")} />
                </li>
              )}
              {rows.slice(current * PAGE, (current + 1) * PAGE).map((s) => (
                <Row key={s.harness + s.sessionId} s={s} sort={sort} active={s.sessionId === sel?.sessionId && s.harness === sel.harness} onClick={() => select(s)} />
              ))}
            </ul>
          </Card>

          <div className={cn("col-span-12 lg:col-span-7", !sel && "max-lg:hidden")}>
            {sel ? (
              <DetailPanel s={sel} pos={index} total={rows.length} onStep={(d) => step.current(d)} onClose={() => select(null)} projectId={id} />
            ) : (
              <Card index={3} className="lg:sticky lg:top-4">
                <EmptyState icon={<List size={16} />} text={t(selId && data ? "projects.noSessions" : "projects.pickSession")} />
              </Card>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

/* ── stats ── */

interface Stats {
  count: number;
  /** a sum with its estimated and unpriced parts (0.29.0) */
  cost: CostSum;
  tokens: number;
  avg: number;
  longest: SessionSummary | null;
  busy: number | null;
  awaiting: number | null;
  harness: { key: Harness; cost: CostSum; count: number }[];
  buckets: { ts: number; n: number }[];
  bucketMs: number;
}

/** Sessions per day (per hour for a one-day range, per week past ~2 months), by start time. */
function statsOf(rows: SessionSummary[], range: TimeRange): Stats {
  const span = range.toMs - range.fromMs;
  const days = Math.round((dayStart(range.toMs - 1, 1) - dayStart(range.fromMs, 0)) / DAY);
  const bucketMs = days <= 1 || span <= DAY ? HOUR : days <= 62 ? DAY : 7 * DAY;
  const n = Math.max(1, Math.ceil(bucketMs === HOUR ? span / HOUR : days / (bucketMs / DAY)));
  const buckets = Array.from({ length: n }, (_, i) => ({
    ts: bucketMs === HOUR ? range.fromMs + i * HOUR : dayStart(range.fromMs, i * (bucketMs / DAY)), n: 0,
  }));
  const byH = new Map<Harness, { key: Harness; rows: SessionSummary[] }>();
  let tk = 0;
  let total = 0;
  let longest: SessionSummary | null = null;
  let busy: number | null = null;
  let awaiting: number | null = null;
  for (const s of rows) {
    tk += totalTokens(s.tokens);
    total += len(s);
    if (!longest || len(s) > len(longest)) longest = s;
    if (s.busyMs != null) busy = (busy ?? 0) + s.busyMs;
    if (s.awaitingUserMs != null) awaiting = (awaiting ?? 0) + s.awaitingUserMs;
    const h = byH.get(s.harness) ?? { key: s.harness, rows: [] };
    h.rows.push(s);
    byH.set(s.harness, h);
    const start = Math.max(s.startedMs, range.fromMs);
    const b = bucketMs === HOUR
      ? Math.floor((start - range.fromMs) / HOUR)
      : Math.floor(Math.round((dayStart(start, 0) - dayStart(range.fromMs, 0)) / DAY) / (bucketMs / DAY));
    if (b >= 0 && b < n) buckets[b].n += 1;
  }
  return {
    count: rows.length,
    cost: addSums(rows),
    tokens: tk,
    avg: rows.length ? total / rows.length : 0,
    longest,
    busy,
    awaiting,
    harness: [...byH.values()].map((h) => ({ key: h.key, cost: addSums(h.rows), count: h.rows.length })).sort((a, b) => b.cost.costUsd - a.cost.costUsd),
    buckets,
    bucketMs,
  };
}

/** Bucket label: "12/4" per day / week, "14:00" per hour. */
const tick = (ts: number, bucketMs: number) => (bucketMs === HOUR ? clock(ts) : new Date(ts).toLocaleDateString(locale(), { month: "numeric", day: "numeric" }));

function StatsCard({
  sessions,
  range,
  byModel,
  onPick,
  capped,
}: {
  sessions: SessionSummary[] | undefined;
  range: TimeRange;
  byModel: ProjectSummary["byModel"] | undefined;
  onPick: (s: SessionSummary) => void;
  capped: boolean;
}) {
  const { t } = useTranslation();
  const st = useMemo(() => (sessions ? statsOf(sessions, range) : null), [sessions, range]);
  if (!st)
    return (
      <Card index={1}>
        <Skeleton className="h-[180px]" />
      </Card>
    );
  const peak = Math.max(1, ...st.buckets.map((b) => b.n));
  const bucketLabel = st.bucketMs === HOUR ? t("projects.perHour") : st.bucketMs === DAY ? t("projects.perDay") : t("projects.perWeek");
  const worked = (st.busy ?? 0) + (st.awaiting ?? 0);
  return (
    <Card index={1} glow={[{ tone: "violet", className: "-top-24 -right-10", size: 300 }]}>
      <div className="grid grid-cols-2 gap-4 sm:grid-cols-3 xl:grid-cols-6">
        <Stat label={t("common.sessions")} value={int(st.count)} sub={capped ? t("projects.capped", { n: CAP }) : undefined} />
        <Stat label={t("projects.totalCost")} value={<RowCost row={st.cost} units />} />
        <Stat label={t("common.tokens")} value={tokens(st.tokens)} />
        <Stat label={t("projects.avgSession")} value={duration(st.avg)} />
        <Stat
          label={t("projects.longest")}
          value={st.longest ? duration(len(st.longest)) : "—"}
          sub={
            st.longest ? (
              <button type="button" onClick={() => onPick(st.longest!)} className="max-w-full truncate text-left hover:text-ink">
                {st.longest.title ?? st.longest.sessionId}
              </button>
            ) : undefined
          }
        />
        {worked > 0 ? (
          <div className="min-w-0">
            <div className="mb-1 text-[11.5px] font-medium text-ink-3">{t("projects.busyVsWaiting")}</div>
            <div className="num text-[15px] leading-tight text-ink">
              {duration(st.busy ?? 0)} <span className="text-ink-4">/</span> {duration(st.awaiting ?? 0)}
            </div>
            <div className="sunken mt-2 flex h-1.5 overflow-hidden rounded-full">
              <span style={{ flexGrow: st.busy ?? 0, flexBasis: 0, background: "var(--good)" }} />
              <span style={{ flexGrow: st.awaiting ?? 0, flexBasis: 0, background: "var(--warn)" }} />
            </div>
          </div>
        ) : (
          <Stat label={t("projects.busyVsWaiting")} value="—" />
        )}
      </div>

      <div className="mt-5 grid grid-cols-12 gap-x-6 gap-y-4 border-t border-hairline-2 pt-4">
        <div className="col-span-12 xl:col-span-5">
          <div className="hud mb-2">{bucketLabel}</div>
          {/* static bars (scaleY from a fixed height: no layout per bar); one title per bar for the exact count */}
          <div className="flex h-[64px] items-end gap-[2px]">
            {st.buckets.map((b) => (
              <span
                key={b.ts}
                title={`${tick(b.ts, st.bucketMs)} · ${b.n}`}
                className="h-full min-w-0 flex-1 origin-bottom rounded-[2px]"
                style={{ transform: `scaleY(${b.n ? Math.max(0.06, b.n / peak) : 0.03})`, background: b.n ? "var(--accent)" : "var(--hairline)" } as CSSProperties}
              />
            ))}
          </div>
          <div className="num mt-1 flex justify-between text-[10.5px] text-ink-4">
            <span>{tick(st.buckets[0].ts, st.bucketMs)}</span>
            <span>{tick(st.buckets[st.buckets.length - 1].ts, st.bucketMs)}</span>
          </div>
        </div>
        <div className="col-span-12 md:col-span-6 xl:col-span-3">
          <div className="hud mb-2">{t("projects.byHarness")}</div>
          <StackBar parts={st.harness.map((h) => ({ key: h.key, value: h.cost.costUsd || h.count, color: harnessMeta(h.key).color }))} height={8} />
          <ul className="mt-2 flex flex-col gap-1">
            {st.harness.map((h) => (
              <li key={h.key} className="flex items-center gap-2 text-[12px]">
                <HarnessLogo harness={h.key} size={14} />
                <span className="min-w-0 flex-1 truncate text-ink-2">{harnessMeta(h.key).short}</span>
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
          {byModel ? (
            <BarList
              rows={byModel.slice(0, 4).map((m) => ({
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

function Row({ s, sort, active, onClick }: { s: SessionSummary; sort: SortKey; active: boolean; onClick: () => void }) {
  return (
    <li id={`ps-${s.harness}-${s.sessionId}`} className="[contain-intrinsic-size:auto_52px] [content-visibility:auto]">
      <button
        type="button"
        onClick={onClick}
        aria-current={active || undefined}
        className={cn("flex w-full items-center gap-2.5 rounded-[16px] px-3 py-2 text-left transition-colors", active ? "glass-strong" : "hover:bg-[var(--hairline-2)]")}
      >
        <span className="num w-[52px] shrink-0 text-[10.5px] leading-tight text-ink-3">
          {new Date(s.startedMs).toLocaleDateString(locale(), { month: "numeric", day: "numeric" })}
          <br />
          {clock(s.startedMs)}
        </span>
        <HarnessLogo harness={s.harness} size={18} />
        <span className="min-w-0 flex-1">
          <span className="block truncate text-[13px] text-ink">{s.title ?? s.sessionId}</span>
          <span className="flex items-center gap-1.5 truncate text-[11px] text-ink-4">
            {s.models[0] && <span className="font-mono">{shortModel(s.models[0])}</span>}
            {s.gitBranch && (
              <>
                · <GitBranch size={10} /> <span className="truncate font-mono">{s.gitBranch}</span>
              </>
            )}
          </span>
        </span>
        <span className={cn("num w-12 text-right text-[11.5px]", sort === "duration" ? "text-ink" : "text-ink-3")}>{duration(len(s))}</span>
        <span className={cn("num w-14 text-right text-[12.5px]", sort === "cost" ? "text-ink" : "text-ink-2")}>
          <RowCost row={s} units />
        </span>
      </button>
    </li>
  );
}

function DetailPanel({
  s,
  pos,
  total,
  onStep,
  onClose,
  projectId,
}: {
  s: SessionSummary;
  pos: number;
  total: number;
  onStep: (d: number) => void;
  onClose: () => void;
  projectId: string;
}) {
  const { t } = useTranslation();
  const [params] = useSearchParams();
  const h = harnessMeta(s.harness);
  const worked = (s.busyMs ?? 0) + (s.awaitingUserMs ?? 0);
  const day = (ms: number) => new Date(ms).toLocaleDateString(locale(), { month: "short", day: "numeric", weekday: "short" });
  return (
    <Card index={3} className="lg:sticky lg:top-4" key={s.harness + ":" + s.sessionId}>
      <div className="flex items-center gap-1">
        <button type="button" onClick={onClose} className="inline-flex h-8 items-center gap-1 rounded-full px-2.5 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink lg:hidden">
          <ArrowLeft size={13} /> {t("projects.backToList")}
        </button>
        <span className="flex-1" />
        {pos >= 0 && <span className="num px-2 text-[11.5px] text-ink-4">{`${pos + 1} / ${total}`}</span>}
        <button type="button" aria-label={t("projects.prevSession")} title={`${t("projects.prevSession")} (↑)`} disabled={pos <= 0} onClick={() => onStep(-1)} className="flex size-8 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink disabled:opacity-30">
          <ChevronUp size={15} />
        </button>
        <button type="button" aria-label={t("projects.nextSession")} title={`${t("projects.nextSession")} (↓)`} disabled={pos < 0 || pos >= total - 1} onClick={() => onStep(1)} className="flex size-8 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink disabled:opacity-30">
          <ChevronDown size={15} />
        </button>
      </div>

      <div className="pl-enter mt-1 flex items-start gap-3">
        <HarnessLogo harness={s.harness} size={32} />
        <div className="min-w-0 flex-1">
          <h2 className="font-display text-[20px] leading-snug font-light text-ink">{s.title ?? s.sessionId}</h2>
          <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11.5px] text-ink-3">
            <span>{h.name}</span>
            {s.gitBranch && (
              <span className="inline-flex items-center gap-1 font-mono">
                <GitBranch size={10} /> {s.gitBranch}
              </span>
            )}
            <span className="num">
              {day(s.startedMs)} {clock(s.startedMs)} → {day(s.lastActiveMs) === day(s.startedMs) ? "" : day(s.lastActiveMs) + " "}
              {clock(s.lastActiveMs)}
            </span>
          </div>
          {s.cwd && <div className="mt-0.5 truncate font-mono text-[10.5px] text-ink-4" title={s.cwd}>{s.cwd}</div>}
        </div>
        <div className="text-right">
          <div className="num text-[30px] leading-none font-extralight text-ink">
            <RowCost row={s} units />
          </div>
          <div className="num mt-1 text-[11.5px] text-ink-3">{tokens(totalTokens(s.tokens))} tok</div>
        </div>
      </div>

      {worked > 0 && (
        <div className="mt-4">
          <div className="sunken flex h-2 overflow-hidden rounded-full">
            <span style={{ flexGrow: s.busyMs ?? 0, flexBasis: 0, background: "var(--good)" }} />
            <span style={{ flexGrow: s.awaitingUserMs ?? 0, flexBasis: 0, background: "var(--warn)" }} />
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
            <span className="size-1.5 rounded-full" style={{ background: tuned(modelColor(m)) }} />
            {shortModel(m)}
          </span>
        ))}
      </div>

      <SessionDetailGrid s={s} className="mt-4 border-t border-hairline-2 pt-4" />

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
