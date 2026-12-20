import { HarnessLogo, HarnessStack } from "@/components/ui/HarnessLogo";
import { useScope } from "@/lib/subscriptionView";
import type { ProjectRule, ProjectSummary, SeriesPoint, TimeRange } from "@tokencup/contract";
import { Check, ChevronDown, Eye, EyeOff, FolderGit2, GitBranch, Maximize2, Merge, Pencil, Search, Settings2 } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Link, useLocation, useSearchParams } from "react-router";
import { AreaChart } from "@/components/charts/AreaChart";
import { BarList, StackBar } from "@/components/charts/BarList";
import { SparkBars, Sparkline } from "@/components/charts/Sparkline";
import { StackedBars } from "@/components/charts/Bars";
import { PageHeader } from "@/components/layout/PageHeader";
import { Card, CardHeader } from "@/components/ui/Card";
import { TextField } from "@/components/ui/form";
import { Skeleton, Stat } from "@/components/ui/misc";
import { DeviceFilter } from "@/components/ui/DeviceFilter";
import { SubscriptionChip } from "@/components/ui/SubscriptionFilter";
import { RangePicker } from "@/components/ui/RangePicker";
import { RollingNumber } from "@/components/ui/RollingNumber";
import { useProject, useProjectActions, useProjectRules, useProjects, useQuotaShares, useSessions } from "@/data/queries";
import { useProjectRange } from "./useProjectRange";
import { searchProjects } from "@/lib/projectSearch";
import { Pager } from "@/components/ui/Pager";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { cn } from "@/lib/cn";
import { CostNote, RowCost } from "@/components/ui/Cost";
import { costKind, mixOfSum } from "@/lib/price";
import { int, relative, shortModel, tokens, totalTokens, usd } from "@/lib/format";
import { harnessMeta, modelColor } from "@/lib/harness";
import { axisLabel, bucketOf, drawAsBars, nowIndex, tipTitle, trendKey, type Bucket } from "@/lib/projectSeries";
import { spring } from "@/lib/motion";
import { Units } from "@/components/ui/Units";
import { EmptyState } from "@/components/ui/EmptyState";
import { Toast, useToast } from "@/components/ui/Toast";
import { MergePicker } from "./MergePicker";
import { LikelyPartBanner } from "./MergeSuggestions";
import { useRouteReady } from "@/perf/marks";
import { PoolTiles, ShareChips, useShareView, type ShareView } from "@/components/quota/QuotaShare";
import { SessionTaskBadges } from "@/components/sessions/TaskBreakdownList";

const ROWS_STEP = 30;

export function ProjectsPage() {
  // A result picked from the palette supersedes a local search left on a kept page.
  const { state } = useLocation();
  return <ProjectsView key={state?.lookup ?? "projects"} />;
}

function ProjectsView() {
  const { t } = useTranslation();
  const { state } = useLocation();
  const rs = useProjectRange();
  const scope = useScope();
  const projects = useProjects(rs.range, scope);
  const { data, isLoading } = projects;
  // 额度 per project (0.27.0): next to the $ in the list, a card per pool in the detail
  const share = useShareView(useQuotaShares(rs.range, "project", { scope }).data);
  useRouteReady(!!data);
  const [params, setParams] = useSearchParams();
  const [filter, setFilter] = useState("");
  const list = useMemo(() => searchProjects(data ?? [], filter), [data, filter]);
  const requested = params.get("p");
  const match = requested ? list.findIndex((p) => p.id === requested) : -1;
  const missing = !!requested && match < 0 && !filter.trim();
  const selected = missing ? undefined : list[Math.max(0, match)];
  const max = list.reduce((m, p) => Math.max(m, p.costUsd), 1e-9);
  const page = Math.max(0, Math.floor(match / ROWS_STEP));
  const pick = (id?: string) => {
    const next = new URLSearchParams(params);
    if (id) next.set("p", id);
    else next.delete("p");
    setParams(next, { replace: true, state });
  };
  const go = (n: number) => pick(list[n * ROWS_STEP]?.id);
  const listRef = useRef<HTMLUListElement>(null);
  const revealed = useRef(false);
  useEffect(() => {
    const ul = listRef.current;
    const row = ul?.querySelector<HTMLElement>('[aria-current="true"]');
    // The list is keyed by page, range and filter, so its first row is
    // already visible on mount. Preserve a manual scroll on simple return.
    if (!ul || !row || (!state?.lookup && !requested)) return;
    const top = row.getBoundingClientRect().top - ul.getBoundingClientRect().top;
    if (top < 0 || top + row.offsetHeight > ul.clientHeight) ul.scrollTop += top;
    if (state?.lookup && !revealed.current) {
      revealed.current = true;
      row.scrollIntoView({ block: "nearest" });
    }
  }, [page, selected?.id, requested, state]);
  const toast = useToast();
  const actions = useProjectActions();
  // hiding takes the project off every list at once: offer the way back right there ("已隐藏 X · 撤销")
  const onHidden = (name: string, ruleId: string) => {
    pick();
    toast.show(t("projects.hiddenToast", { name }), { label: t("projects.undo"), run: () => actions.undo.mutate(ruleId) });
  };
  // every merge can be taken back from the toast too (the rule also stays in Settings → Projects)
  const onMerged = (text: string, ruleId: string) => toast.show(text, { label: t("projects.undo"), run: () => actions.undo.mutate(ruleId) });
  const [merging, setMerging] = useState<string | null>(null);

  return (
    <div className="px-2 pb-6">
      <PageHeader title={t("nav.projects")} subtitle={data ? t("projects.subtitle", { count: data.length }) : " "}>
        <SubscriptionChip />
        <DeviceFilter />
        <RangePicker state={rs} />
      </PageHeader>

      {!filter && !state?.lookup && <LikelyPartBanner className="mb-4" onMerged={onMerged} />}

      <div className="grid grid-cols-12 gap-4">
        {/* 2026-12: the card used to stretch to the detail column while the list stopped at a fixed height
            (blank space, rows cut mid-way). Now the card is only as tall as its content, at most the window,
            stays in view while the detail scrolls, and the list fills it and scrolls inside. */}
        <Card eager index={0} className="col-span-12 min-[930px]:sticky min-[930px]:top-3 min-[930px]:col-span-5 min-[930px]:self-start" padded={false}>
          <div className="flex max-h-[60vh] flex-col min-[930px]:max-h-[calc(100vh-60px)]">
            <div className="shrink-0 p-4 pb-2">
              <TextField type="search" icon={<Search size={14} />} aria-label={t("projects.search")} placeholder={t("projects.search")} value={filter} onChange={(e) => setFilter(e.target.value)} />
            </div>
            <ul
              key={JSON.stringify([page, filter, rs.range.fromMs, rs.range.toMs])}
              ref={listRef}
              className="flex min-h-0 flex-1 flex-col gap-1 overflow-y-auto px-2 pb-3"
            >
              {isLoading && !data && [0, 1, 2, 3, 4].map((i) => <Skeleton key={i} className="mx-2 my-1 h-16" />)}
              {data && list.length === 0 && <ListEmpty text={t("pager.total", { n: 0 })} />}
              {list.slice(page * ROWS_STEP, (page + 1) * ROWS_STEP).map((p, i) => (
                <ProjectRow key={p.id} p={p} i={i} max={max} share={share} active={p.id === selected?.id} onClick={() => pick(p.id)} />
              ))}
            </ul>
            {list.length > ROWS_STEP && (
              <div className="flex shrink-0 justify-center border-t border-hairline-2 p-2">
                <Pager page={page} total={list.length} onFirst={() => go(0)} onPrev={() => go(page - 1)}
                  onNext={() => go(page + 1)} hasNext={(page + 1) * ROWS_STEP < list.length} />
              </div>
            )}
            <HiddenProjects range={rs.range} />
          </div>
        </Card>

        <div className="col-span-12 min-w-0 min-[930px]:col-span-7">
          {selected ? (
            <ProjectDetail key={selected.id} p={selected} range={rs.range} span={params.get("span")} share={share} onHidden={onHidden} onMerge={() => setMerging(selected.id)} />
          ) : (
            <Card eager index={1}>
              {isLoading ? <Skeleton className="h-[420px]" />
                : projects.isError ? <ReadFailed busy={projects.isFetching} retry={() => projects.refetch()} />
                : <EmptyState icon={<FolderGit2 size={18} />}
                    text={t(filter.trim() ? "projects.noMatch" : missing ? "projects.unavailable" : "projects.empty")}
                    action={(filter.trim() || missing) && (
                      <button type="button" className="sunken rounded-full px-4 py-2 text-[12px] text-ink" onClick={() => { setFilter(""); pick(); }}>
                        {t(filter.trim() ? "projects.clear" : "projects.showList")}
                      </button>
                    )} />}
            </Card>
          )}
        </div>
      </div>
      <MergePicker sourceId={merging} onClose={() => setMerging(null)} onMerged={(target, ruleId) => (setFilter(""), pick(target.id), onMerged(t("projects.merge.merged", { name: target.name }), ruleId))} />
      <Toast toast={toast.toast} onDismiss={toast.dismiss} />
    </div>
  );
}

/**
 * Projects hidden now. `set_project_hidden` appends a rule each time (rules come in the order they apply), so
 * a project hidden and then shown again has both rules: the latest one wins.
 */
function hiddenProjectIds(rules: ProjectRule[] | undefined): string[] {
  const state = new Map<string, boolean>();
  for (const r of rules ?? []) if (r.kind === "hide") state.set(r.projectId, r.hidden);
  return [...state].flatMap(([id, hidden]) => (hidden ? [id] : []));
}

/**
 * "已隐藏 N 个项目 · 查看" under the list (2026-12: hidden projects were impossible to find again).
 * Hidden ids come from the rules; `get_projects` leaves them out, so each name comes from `get_project`.
 */
function HiddenProjects({ range }: { range: TimeRange }) {
  const { t } = useTranslation();
  const rules = useProjectRules();
  const [open, setOpen] = useState(false);
  const ids = useMemo(() => hiddenProjectIds(rules.data), [rules.data]);
  if (ids.length === 0) return null;
  return (
    <div className="shrink-0 border-t border-hairline-2 px-2 py-1.5">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        className="flex w-full items-center gap-1.5 rounded-full px-3 py-1.5 text-left text-[12px] text-ink-3 hover:text-ink"
      >
        <EyeOff size={12} />
        <span className="flex-1">
          {t("projects.hiddenCount", { n: ids.length })} · <span className="text-ink-2">{open ? t("projects.hiddenClose") : t("projects.hiddenView")}</span>
        </span>
        <ChevronDown size={13} className={cn("transition-transform duration-200", open && "rotate-180")} />
      </button>
      {open && (
        <ul className="pl-enter flex max-h-[30vh] flex-col gap-0.5 overflow-y-auto pb-1 no-scrollbar">
          {ids.map((id) => (
            <HiddenRow key={id} id={id} range={range} />
          ))}
        </ul>
      )}
    </div>
  );
}

function HiddenRow({ id, range }: { id: string; range: TimeRange }) {
  const { t } = useTranslation();
  const { data: p } = useProject(id, range);
  const actions = useProjectActions();
  return (
    <li className="flex items-center gap-2.5 rounded-[14px] px-3 py-1.5 hover:bg-[var(--hairline-2)]">
      <span className="sunken flex size-7 shrink-0 items-center justify-center rounded-[10px] text-ink-4">
        <FolderGit2 size={13} />
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex items-center gap-1.5">
          <span className="truncate text-[12.5px] text-ink-2">{p?.name ?? "…"}</span>
          {p && <HarnessStack harnesses={p.harnesses.slice(0, 3)} size={12} />}
        </span>
        {p && <span className="block truncate font-mono text-[10.5px] text-ink-4">{p.rootPath}</span>}
      </span>
      {p && (p.costUsd > 0 || costKind(mixOfSum(0, p)) === "none") && (
        <span className="num text-[11.5px] text-ink-4">
          <RowCost row={p} />
        </span>
      )}
      <button
        type="button"
        disabled={actions.hide.isPending}
        onClick={() => actions.hide.mutate({ id, hidden: false })}
        className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full px-2.5 text-[11.5px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink"
      >
        <Eye size={12} /> {t("projects.unhide")}
      </button>
    </li>
  );
}

function ListEmpty({ text }: { text: string }) {
  return (
    <li>
      <EmptyState icon={<FolderGit2 size={16} />} text={text} />
    </li>
  );
}

function ProjectRow({ p, i, max, share: quota, active, onClick }: { p: ProjectSummary; i: number; max: number; share: ShareView | null; active: boolean; onClick: () => void }) {
  const { t } = useTranslation();
  const share = (p.costUsd / max) * 100;
  const costs = useMemo(() => p.series.map((s) => s.costUsd), [p.series]);
  const bars = useMemo(() => drawAsBars(p.series), [p.series]);
  const body = (
    <button
      type="button"
      onClick={onClick}
      aria-current={active ? "true" : undefined}
      title={p.name + " · " + p.rootPath}
      className={cn(
        "relative flex w-full items-center gap-3 rounded-[20px] px-3 py-2.5 text-left transition",
        active ? "glass-strong" : "hover:bg-[var(--hairline-2)]",
      )}
    >
      <span className={cn("flex size-9 shrink-0 items-center justify-center rounded-[12px]", active ? "bg-capsule text-on-ink" : "sunken text-ink-3")}>
        <FolderGit2 size={15} />
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex items-center gap-1.5">
          <span className="truncate text-[13.5px] text-ink">{p.name}</span>
          <HarnessStack harnesses={p.harnesses} size={14} />
        </span>
        <span className="mt-0.5 flex items-center gap-1.5 font-mono text-[11px] text-ink-4">
          <span className="truncate">{p.rootPath}</span>
          {p.paths.length > 1 && <span className="shrink-0 rounded-full bg-[var(--hairline-2)] px-1.5 font-sans text-[10px]" title={p.paths.join("\n")}>{t("projects.dirs", { n: p.paths.length })}</span>}
        </span>
        {/* accent-tinted track, transform fill (no width animation), staggered once with the row */}
        <span className="relative mt-1.5 block h-1 overflow-hidden rounded-full bg-[color-mix(in_oklab,var(--accent)_14%,transparent)]">
          <span
            className="pl-bar-fill pl-bar-in absolute inset-0 rounded-full bg-[var(--accent)]"
            style={{ transform: `translateX(${share - 100}%)`, animationDelay: `${Math.min(i, 5) * 8}ms` }}
          />
        </span>
      </span>
      <span className="flex flex-col items-end gap-1">
        <span className="num text-[14px] text-ink">
          <RowCost row={p} units />
        </span>
        <ShareChips view={quota} rowKey={p.id} className="text-[11px] text-ink-3" />
        {bars ? (
          <SparkBars values={costs} width={64} height={18} color={active ? "var(--accent)" : "var(--ink-2)"} />
        ) : (
          <Sparkline values={costs} width={64} height={18} color={active ? "var(--accent)" : "var(--ink-2)"} fill={false} strokeWidth={1.25} />
        )}
      </span>
    </button>
  );
  // a CSS entrance (compositor) instead of one motion.li per row
  return (
    <li className={cn("pl-enter", i < 9 ? "ccp-row-eager" : "[contain-intrinsic-size:auto_76px] [content-visibility:auto]")} style={{ animationDelay: `${Math.min(i, 5) * 8}ms` }}>
      {body}
    </li>
  );
}

function ProjectDetail({ p, range, span, share, onHidden, onMerge }: { p: ProjectSummary; range: TimeRange; span: string | null; share: ShareView | null; onHidden: (name: string, ruleId: string) => void; onMerge: () => void }) {
  const { t, i18n } = useTranslation();
  const sessions = useSessions({ range, harness: null, projectId: p.id, search: null, groupByTask: true, limit: 6, offset: 0 }, useScope());
  const actions = useProjectActions();
  const [showPaths, setShowPaths] = useState(false);
  const zh = i18n.language.startsWith("zh");
  const bucket = bucketOf(p);
  const mix = mixOfSum(p.costUsd, p);
  const head = (ms: number) => tipTitle(ms, bucket, zh, (date) => t("projects.weekOf", { date }));
  const tip = (pt: SeriesPoint) => (
    <div className="w-[120px]">
      <div className="text-[11px] text-ink-3">{head(pt.tsMs)}</div>
      <div className="num text-[15px] text-ink">{usd(pt.costUsd)}</div>
      <div className="num text-[11px] text-ink-3">{tokens(pt.tokens)} tok</div>
    </div>
  );
  /** cwd shown relative to the project root ("./.claude/worktrees/x"), or in full when it lives elsewhere. */
  const rel = (cwd: string | null) => (!cwd || cwd === p.rootPath ? null : cwd.startsWith(p.rootPath + "/") ? "./" + cwd.slice(p.rootPath.length + 1) : cwd);

  return (
    <div className="flex flex-col gap-4">
      <Card eager index={1} glow={[{ tone: "violet", className: "-top-24 -right-10", size: 320 }, { tone: "coral", className: "-bottom-32 -left-10", size: 280 }]}>
        <div className="flex items-start justify-between gap-4">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <HarnessStack harnesses={p.harnesses} size={18} />
              <span className="hud">{p.harnesses.map((h) => harnessMeta(h).short).join(" · ")}</span>
            </div>
            <Rename p={p} onSave={(name) => actions.rename.mutate({ id: p.id, name })} />
            <div className="mt-0.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11.5px] text-ink-3">
              <span className="truncate font-mono">{p.rootPath}</span>
              {p.remote && (
                <span className="inline-flex min-w-0 items-center gap-1 font-mono" title={p.remote}>
                  <GitBranch className="shrink-0" size={11} />
                  <span className="truncate">{p.remote}</span>
                </span>
              )}
              {p.paths.length > 1 && (
                <button type="button" onClick={() => setShowPaths((v) => !v)} className="rounded-full bg-[var(--hairline-2)] px-2 py-0.5 hover:text-ink">
                  {t("projects.dirs", { n: p.paths.length })}
                </button>
              )}
            </div>
          </div>
          {/* 0.29.0: nothing priced at all is 无价格, never $0; a part without a real price is noted under it */}
          <div className="flex shrink-0 flex-col items-end">
            {costKind(mix) === "none" ? (
              <span className="text-[30px] leading-[44px] font-extralight text-ink-3">{t("prices.none")}</span>
            ) : (
              <RollingNumber value={p.costUsd} format={(v) => usd(v, { decimals: 2 })} className="text-[44px] font-extralight text-ink" />
            )}
            <CostNote mix={mix} className="text-[11.5px]" />
          </div>
        </div>
        <AnimatePresence initial={false}>
          {showPaths && (
            <motion.ul initial={{ height: 0, opacity: 0 }} animate={{ height: "auto", opacity: 1 }} exit={{ height: 0, opacity: 0 }} transition={spring.smooth} className="sunken mt-3 overflow-hidden rounded-[16px] px-3 py-2">
              {p.paths.map((x) => (
                <li key={x} className="truncate py-0.5 font-mono text-[11px] text-ink-2">
                  {rel(x) ?? x}
                </li>
              ))}
            </motion.ul>
          )}
        </AnimatePresence>
        {/* 额度 beside the $: one card per pool (0.27.0) */}
        <PoolTiles view={share} rowKey={p.id} className="mt-3 justify-end" />
        <div className="mt-5 grid grid-cols-2 gap-4 min-[1250px]:grid-cols-4 border-t border-hairline-2 pt-4">
          <Stat label={t("common.tokens")} value={tokens(totalTokens(p.tokens))} />
          <Stat label={t("common.requests")} value={int(p.requests)} />
          <Stat label={t("common.sessions")} value={int(p.sessions)} sub={costKind(mix) === "none" ? undefined : t("projects.perSession", { amount: usd(p.costUsd / Math.max(1, p.sessions)) })} />
          <Stat label={t("projects.lastActive")} value={<span className="text-[17px]">{relative(p.lastActiveMs)}</span>} sub={p.topModel ? shortModel(p.topModel) : undefined} />
        </div>
        <div className="mt-4">
          <div className="hud mb-1">{t(trendKey(bucket))}</div>
          <Trend p={p} bucket={bucket} head={head} tip={tip} />
        </div>
        <div className="mt-3 flex items-center gap-1 border-t border-hairline-2 pt-3">
          <button
            type="button"
            disabled={actions.hide.isPending}
            onClick={() => actions.hide.mutate({ id: p.id, hidden: !p.hidden }, { onSuccess: (rule) => !p.hidden && onHidden(p.name, rule.id) })}
            className="inline-flex h-8 items-center gap-1.5 rounded-full px-3 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink"
          >
            <EyeOff size={13} /> {p.hidden ? t("projects.unhide") : t("projects.hide")}
          </button>
          <button type="button" onClick={onMerge} className="inline-flex h-8 items-center gap-1.5 rounded-full px-3 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
            <Merge size={13} /> {t("projects.manage")}
          </button>
          <Link to="/settings#projects" aria-label={t("projects.settingsLink")} title={t("projects.settingsLink")} className="ml-auto flex size-8 items-center justify-center rounded-full text-ink-4 hover:bg-[var(--hairline-2)] hover:text-ink">
            <Settings2 size={13} />
          </Link>
        </div>
      </Card>

      <Card index={2}>
        <CardHeader hud={t("projects.byHarnessHint")} title={t("projects.byHarness")} />
        <StackBar parts={p.byHarness.map((b) => ({ key: b.key, value: b.costUsd, color: harnessMeta(b.harness).color }))} height={10} />
        <ul className="mt-3 flex flex-col">
          {p.byHarness.map((b) => (
            <li key={b.key} className="flex items-center gap-3 border-b border-hairline-2 py-2 text-[12.5px] last:border-0">
              <HarnessLogo harness={b.harness} size={24} />
              <span className="min-w-0 flex-1 truncate text-ink">{harnessMeta(b.harness).name}</span>
              <span className="num w-12 text-right text-ink-3">
                <Units text={`${Math.round((b.costUsd / Math.max(1e-9, p.costUsd)) * 100)}%`} />
              </span>
              <span className="num hidden w-16 text-right text-ink-3 sm:block">{tokens(totalTokens(b.tokens))}</span>
              <span className="num hidden w-20 text-right text-ink-3 sm:block">
                {int(b.sessions)} {t("common.sessions")}
              </span>
              <span className="num w-16 text-right text-ink">
                <RowCost row={b} units />
              </span>
            </li>
          ))}
        </ul>
      </Card>

      <div className="grid grid-cols-12 gap-4">
        <Card index={3} className="col-span-12 xl:col-span-5">
          <CardHeader hud={t("projects.modelMix")} title={p.topModel ? shortModel(p.topModel) : "—"} />
          <BarList
            rows={p.byModel.map((m) => ({
              key: m.key,
              label: <span className="font-mono text-[12px]">{shortModel(m.key)}</span>,
              value: m.costUsd,
              display: <RowCost row={m} />,
              color: modelColor(m.key),
              leading: <HarnessLogo harness={m.harness} size={16} />,
            }))}
          />
        </Card>
        <Card index={4} className="col-span-12 xl:col-span-7">
          <CardHeader
            hud={t("projects.recentSessions")}
            title={`${int(p.sessions)} ${t("common.sessions")}`}
            extra={
              // the project's own sessions view (stats, every session, detail) — not a jump to the global list
              <Link
                to={`/projects/${encodeURIComponent(p.id)}/sessions${span ? "?span=" + encodeURIComponent(span) : ""}`}
                className="inline-flex h-7 items-center gap-1 rounded-full px-2.5 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink"
              >
                <Maximize2 size={12} /> {t("projects.expand")}
              </Link>
            }
          />
          <ul className="flex flex-col">
            {(sessions.data ?? []).slice(0, 6).map((s) => (
              <li key={s.harness + ":" + s.sessionId} className="border-b border-hairline-2 last:border-0">
                <Link to={`/projects/${encodeURIComponent(p.id)}/sessions?${new URLSearchParams({ s: s.sessionId, h: s.harness, ...(span ? { span } : {}) })}`}
                  className="flex items-center gap-2.5 rounded-lg px-1 py-2 text-[12.5px] hover:bg-[var(--hairline-2)]">
                  <HarnessLogo harness={s.harness} size={16} />
                  <span className="min-w-0 flex-1">
                    <span className="flex min-w-0 flex-wrap items-center gap-1.5">
                      <span className="truncate text-ink">{s.title || s.sessionId}</span>
                      <SessionTaskBadges s={s} />
                    </span>
                    {rel(s.cwd) && <span className="block truncate font-mono text-[10.5px] text-ink-4">{rel(s.cwd)}</span>}
                  </span>
                  <span className="text-[11px] text-ink-4">{relative(s.lastActiveMs)}</span>
                  <span className="num w-14 text-right text-ink">
                    <RowCost row={s} />
                  </span>
                </Link>
              </li>
            ))}
            {sessions.isPending && <li><Skeleton className="h-32" /></li>}
            {sessions.isError && <li><ReadFailed retry={() => sessions.refetch()} busy={sessions.isFetching} /></li>}
            {sessions.data?.length === 0 && <ListEmpty text={t("projects.noSessions")} />}
          </ul>
        </Card>
      </div>
    </div>
  );
}

/** Project name with an inline rename (saved as a rename rule; undo lives in Settings → Projects). */
/**
 * The project's cost over the range, in the series' own bucket (0.25.1). Fewer than 3 non-empty buckets draw as bars:
 * two partial days joined by a line read as a crash that did not happen.
 */
function Trend({ p, bucket, head, tip }: { p: ProjectSummary; bucket: Bucket; head: (ms: number) => string; tip: (pt: SeriesPoint) => ReactNode }) {
  const { t } = useTranslation();
  const s = p.series;
  const n = s.length;
  const yFmt = (v: number) => usd(v, { decimals: v >= 10 ? 0 : v >= 1 ? 1 : 2 });
  const bars = useMemo(() => drawAsBars(s), [s]);
  const stacks = useMemo(() => [{ key: "cost", label: t("common.cost"), color: "var(--chart-line)", values: s.map((x) => x.costUsd) }], [s, t]);
  if (bars) {
    return (
      <StackedBars
        series={stacks}
        height={130}
        nowIdx={nowIndex(s, bucket, Date.now())}
        xLabel={(i) => axisLabel(s[i].tsMs, i, n, bucket)}
        yLabel={yFmt}
        tip={(i) => ({
          title: head(s[i].tsMs),
          rows: [
            { color: "var(--chart-line)", label: t("common.cost"), value: usd(s[i].costUsd) },
            { label: t("common.tokens"), value: tokens(s[i].tokens), muted: true },
          ],
        })}
      />
    );
  }
  return <AreaChart data={s} label={t("common.cost")} describe={(p) => usd(p.costUsd)} height={130} nowMs={Date.now()} formatX={(ms, i) => axisLabel(ms, i, n, bucket)} formatY={yFmt} tooltip={tip} />;
}

function Rename({ p, onSave }: { p: ProjectSummary; onSave: (name: string) => void }) {
  const { t } = useTranslation();
  const [edit, setEdit] = useState<string | null>(null);
  if (edit != null)
    return (
      <form
        className="mt-1 flex items-center gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (edit.trim() && edit.trim() !== p.name) onSave(edit.trim());
          setEdit(null);
        }}
      >
        <input autoFocus aria-label={t("projects.rename")} value={edit} onChange={(e) => setEdit(e.target.value)} onKeyDown={(e) => e.key === "Escape" && setEdit(null)} className="sunken h-10 min-w-0 rounded-full px-4 font-display text-[20px] font-light text-ink outline-none" />
        <button type="submit" aria-label={t("projects.rename")} className="flex size-9 items-center justify-center rounded-full bg-capsule text-on-ink">
          <Check size={15} />
        </button>
      </form>
    );
  return (
    <h2 className="group mt-1 flex items-center gap-2 font-display text-[26px] font-light text-ink">
      <span className="truncate" title={p.name}>{p.name}</span>
      {p.hidden && <span className="rounded-full bg-[var(--hairline-2)] px-2 py-0.5 font-sans text-[11px] text-ink-3">{t("projects.hiddenBadge")}</span>}
      <button type="button" aria-label={t("projects.rename")} onClick={() => setEdit(p.name)} className="flex size-7 items-center justify-center rounded-full text-ink-3 opacity-70 transition group-hover:opacity-100 focus-visible:opacity-100 hover:text-ink">
        <Pencil size={13} />
      </button>
    </h2>
  );
}
