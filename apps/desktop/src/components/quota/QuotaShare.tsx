import { reportDate } from "../../lib/reportTime.ts";
import type { QuotaShare, QuotaSharePool, QuotaShares, QuotaWindowKind } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useQuotas, useSettings } from "@/data/queries";
import { cn } from "@/lib/cn";
import { locale } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { subscriptionState } from "@/lib/visibleSubs";
import { poolTags } from "./poolTags";

/**
 * Quota share UI (0.28.0, docs/design/QUOTA-SHARE.md "Display rules"): a share is an estimate, cost × model weight ×
 * the pool's learned rate, never forced to equal the vendor number.
 * - percents are never summed across pools: one chip per pool, highest first; short of room, the top one plus "+N"
 *   and the rest on hover;
 * - always "≈"; cards add "±" from the rate's uncertainty, tables don't;
 * - `extrapolated` (usage before the pool's first quota reading) is dimmer and says "推算" on hover, dashed in charts;
 * - a learning pool shows its learning state, never a number and never 0 %;
 * - a key missing from the rows has no share (API-key usage): nothing is shown, never 0 %;
 * - the vendor number is "官方", next to "本周估算"; never "当前窗口".
 */

/** A pool as shown: `tag` names its account when another shown pool would read the same (poolTags.ts). */
export type SharePool = QuotaSharePool & { tag?: string };

/** Rows by key and pools by id. `data` holds only the shown pools and their shares. */
export interface ShareView {
  pools: Map<string, SharePool>;
  rows: Map<string, QuotaShare[]>;
  data: QuotaShares;
}

export interface ShareViewOptions {
  /** True for a subscription hidden on 订阅: its pools and shares are left out everywhere. */
  hidden?: (subscriptionId: string) => boolean;
  /** poolId → account tag, given the shown pools. */
  tags?: (pools: QuotaSharePool[]) => Map<string, string>;
}

/** Every quota-share display goes through here, so hidden accounts and same-name accounts are handled once. */
export function useShareView(d: QuotaShares | null | undefined): ShareView | null {
  const { t } = useTranslation();
  const settings = useSettings().data;
  const views = useQuotas().data;
  const hidden = settings?.hiddenAccounts;
  const labels = settings?.accountLabels;
  return useMemo(
    () =>
      shareView(d, {
        hidden: (id) => subscriptionState(id, { hidden, views }) === "hidden",
        tags: (pools) => poolTags(t, pools, views ?? [], labels ?? undefined),
      }),
    [d, hidden, labels, views, t],
  );
}

export function shareView(d: QuotaShares | null | undefined, opts: ShareViewOptions = {}): ShareView | null {
  if (!d) return null;
  const kept = opts.hidden ? d.pools.filter((p) => !opts.hidden!(p.subscriptionId)) : d.pools;
  if (!kept.length) return null;
  const tags = opts.tags?.(kept);
  const shown: SharePool[] = kept.map((p) => (tags?.has(p.id) ? { ...p, tag: tags.get(p.id) } : p));
  const pools = new Map(shown.map((p) => [p.id, p]));
  const rows = new Map<string, QuotaShare[]>();
  const keptRows: QuotaShares["rows"] = [];
  for (const r of d.rows) {
    const own = r.shares.filter((x) => pools.has(x.poolId));
    if (own.length) keptRows.push(own.length === r.shares.length ? r : { ...r, shares: own });
    const s = own.filter((x) => pools.get(x.poolId)?.rate.status !== "learning" && x.percent > 0).sort((a, b) => b.percent - a.percent);
    if (s.length) rows.set(r.key, s);
  }
  return { pools, rows, data: { ...d, pools: shown, rows: keptRows } };
}

export const isReady = (p: QuotaSharePool) => p.rate.status === "ready";

/** Pools still learning their rate (no shares yet). */
export function learningPools(view: ShareView | null): QuotaSharePool[] {
  return view ? view.data.pools.filter((p) => !isReady(p)) : [];
}

/** The pool with the largest total share over all rows (the one a single-pool chart or chip shows). */
export function topPool(view: ShareView | null): QuotaSharePool | null {
  if (!view) return null;
  const sum = new Map<string, number>();
  for (const shares of view.rows.values()) for (const s of shares) sum.set(s.poolId, (sum.get(s.poolId) ?? 0) + s.percent);
  const best = [...sum.entries()].sort((a, b) => b[1] - a[1])[0];
  return best ? (view.pools.get(best[0]) ?? null) : null;
}

/** Row keys of the "day" / "hour" groups for a bucket start (local time). */
export function bucketKey(ms: number, hourly: boolean): string {
  if (hourly) return String(ms);
  const d = reportDate(ms);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

/** "≈12%", "≈3.4%", "<0.1%". */
export function fmtShare(p: number): string {
  if (p < 0.1) return "<0.1%";
  if (p < 10) return `≈${p.toFixed(1)}%`;
  return `≈${Math.round(p)}%`;
}

/** "±8%": the rate's relative uncertainty applied to this percent, in points (83 % at 0.1 → ±8 %). Null without one. */
export function fmtPlusMinus(p: QuotaSharePool | undefined, percent: number): string | null {
  const u = p?.rate.uncertainty;
  if (u == null || u <= 0) return null;
  const d = percent * u;
  if (d < 0.1) return "±<0.1%";
  return `±${d < 10 ? d.toFixed(1) : Math.round(d)}%`;
}

export function uncertaintyHint(t: TFunction, p: QuotaSharePool | undefined): string | undefined {
  const u = p?.rate.uncertainty;
  return u != null ? t("share.uncertainty", { p: Math.round(u * 100) }) : undefined;
}

/** "12月4日" / "Dec 4" */
function fmtDay(ms: number): string {
  const d = reportDate(ms);
  return locale() === "zh-CN" ? `${d.getMonth() + 1}月${d.getDate()}日` : d.toLocaleDateString("en-US", { month: "short", day: "numeric" });
}

/** "推算（早于额度记录 12月4日）" */
export function extrapolatedHint(t: TFunction, p: QuotaSharePool | undefined): string {
  const from = p?.rate.trackedFromMs ?? null;
  return from != null ? t("share.extrapolated", { date: fmtDay(from) }) : t("share.extrapolatedNoDate");
}

/** Hover text of one share: "推算…" when extrapolated, else the column hint. */
export function shareHint(t: TFunction, s: QuotaShare, p: QuotaSharePool | undefined): string {
  return s.extrapolated ? extrapolatedHint(t, p) : t("share.colHint");
}

export function windowLabel(t: TFunction, w: QuotaWindowKind): string {
  return t(`share.window.${w}`);
}

/** "Claude Max 20x · 周" */
export function poolLabel(t: TFunction, p: SharePool | undefined): string {
  if (!p) return "";
  const w = windowLabel(t, p.windowKind);
  const label = p.tag ? `${p.label}（${p.tag}）` : p.label;
  return w ? `${label} · ${w}` : label;
}

/** No ETA can also mean that history is being rebuilt. Don't infer a lack of usage. */
export function learningText(t: TFunction, p: QuotaSharePool): string {
  const need = p.rate.needDays;
  return need != null ? t("share.learningDays", { days: p.rate.evidenceDays, need: Math.max(1, Math.ceil(need)) }) : t("share.learning");
}

/** "本周估算 ≈83% · 官方 89%" (either side alone when the other is missing); null with neither. */
export function weekLine(t: TFunction, p: QuotaSharePool): string | null {
  const est = p.estimatePercentNow;
  const used = p.usedPercentNow;
  if (est != null && used != null) return t("share.weekBoth", { est: fmtShare(est), used: Math.round(used) });
  if (est != null) return t("share.weekEst", { est: fmtShare(est) });
  if (used != null) return t("share.weekUsed", { used: Math.round(used) });
  return null;
}

/** Tooltip listing every pool of a row, highest first, with the 推算 note per extrapolated pool. */
export function shareTitle(t: TFunction, shares: QuotaShare[], view: ShareView): string {
  const lines = shares.map((s) => `${fmtShare(s.percent)}  ${poolLabel(t, view.pools.get(s.poolId))}${s.extrapolated ? " *" : ""}`);
  if (view.data.recalculating) lines.push(t("share.recalculatingHint"));
  const ex = shares.filter((s) => s.extrapolated);
  if (ex.length === 1) lines.push(`* ${extrapolatedHint(t, view.pools.get(ex[0].poolId))}`);
  else if (ex.length > 1) for (const s of ex) lines.push(`* ${poolLabel(t, view.pools.get(s.poolId))}: ${extrapolatedHint(t, view.pools.get(s.poolId))}`);
  return lines.join("\n");
}

/**
 * The shares of one row: `max` chips (the top pools) and "+N" for the rest, all on hover. Renders nothing when the
 * key has no share. `labels` adds the pool name after each percent (cards); tables leave it off.
 */
export function ShareChips({
  view,
  rowKey,
  shares: given,
  max = 1,
  labels = false,
  className,
}: {
  view: ShareView | null;
  rowKey?: string;
  shares?: QuotaShare[];
  max?: number;
  labels?: boolean;
  className?: string;
}) {
  const { t } = useTranslation();
  const shares = given ?? (view && rowKey != null ? view.rows.get(rowKey) : undefined);
  if (!view || !shares?.length) return null;
  const shown = shares.slice(0, max);
  const rest = shares.length - shown.length;
  return (
    <span className={cn("num inline-flex min-w-0 items-baseline gap-1.5 whitespace-nowrap", className)} title={shareTitle(t, shares, view)}>
      {shown.map((s) => {
        const p = view.pools.get(s.poolId);
        return (
          <span key={s.poolId} className={cn("inline-flex items-baseline gap-1", s.extrapolated && "opacity-55")}>
            {labels && p && <PoolDot pool={p} />}
            <span>{fmtShare(s.percent)}</span>
            {labels && p && <span className="truncate text-[0.9em] text-ink-3">{poolLabel(t, p)}</span>}
          </span>
        );
      })}
      {rest > 0 && <span className="text-[0.88em] text-ink-4">+{rest}</span>}
    </span>
  );
}

/** A table cell: the top pool's percent and "+N"; empty (not 0 %) for keys without a share. */
export function ShareCell({ view, rowKey, className }: { view: ShareView | null; rowKey: string; className?: string }) {
  return (
    <span className={cn("inline-flex justify-end text-ink-2", className)}>
      <ShareChips view={view} rowKey={rowKey} />
    </span>
  );
}

export function PoolDot({ pool }: { pool: QuotaSharePool }) {
  return <span className="inline-block size-1.5 shrink-0 translate-y-[-1px] rounded-full" style={{ background: harnessMeta(pool.harness).color }} />;
}

/** Column header (a `<th>`) with the "never summed" hint. */
export function ShareHead({ className }: { className?: string }) {
  const { t } = useTranslation();
  return (
    <th className={className} title={t("share.colHint")}>
      {t("share.col")}
    </th>
  );
}

/** "≈83%" and a small "±8%" after it, for cards. */
export function PctPlusMinus({ pool, s, className, pmClassName }: { pool: QuotaSharePool | undefined; s: QuotaShare; className?: string; pmClassName?: string }) {
  const { t } = useTranslation();
  const pm = fmtPlusMinus(pool, s.percent);
  return (
    <span className={cn("inline-flex items-baseline gap-1", className)}>
      <span className={cn("num", s.extrapolated && "opacity-55")} title={s.extrapolated ? extrapolatedHint(t, pool) : undefined}>
        {fmtShare(s.percent)}
      </span>
      {pm && (
        <span className={cn("num text-[11px] font-normal text-ink-4", pmClassName)} title={uncertaintyHint(t, pool)}>
          {pm}
        </span>
      )}
    </span>
  );
}

/** "本周估算 ≈83% · 官方 89%", the gap explained on hover. */
export function WeekLine({ pool, className }: { pool: QuotaSharePool; className?: string }) {
  const { t } = useTranslation();
  const text = weekLine(t, pool);
  if (!text) return null;
  const both = pool.estimatePercentNow != null && pool.usedPercentNow != null;
  return (
    <span className={cn(both && "cursor-help underline decoration-dotted underline-offset-2", className)} title={both ? t("share.gapHint") : undefined}>
      {text}
    </span>
  );
}

/**
 * One line per pool for cards: the percent of this range ("≈", "±"), a bar, and "本周估算 · 官方". On the total
 * (rowKey ""), pools still learning follow with their learning state instead of a number.
 */
export function SharePools({ view, rowKey = "", compact = false }: { view: ShareView; rowKey?: string; compact?: boolean }) {
  const { t } = useTranslation();
  const shares = view.rows.get(rowKey) ?? [];
  const learning = rowKey === "" ? learningPools(view) : [];
  if (!shares.length && !learning.length) return <div className="text-[12.5px] text-ink-3">{t("share.none")}</div>;
  return (
    <ul className={cn("flex flex-col", compact ? "gap-2" : "gap-3")} title={view.data.recalculating ? t("share.recalculatingHint") : undefined}>
      {shares.map((s, i) => {
        const p = view.pools.get(s.poolId);
        if (!p) return null;
        // the top pool reads as large as the $ next to it ("和价格同样重要")
        const hero = i === 0 && !compact;
        return (
          <li key={p.id} className="min-w-0">
            <div className="flex items-baseline gap-2">
              <PoolDot pool={p} />
              <span className="min-w-0 flex-1 truncate text-[12.5px] text-ink-2">{poolLabel(t, p)}</span>
              <PctPlusMinus
                pool={compact ? undefined : p}
                s={s}
                className={cn("text-ink", compact ? "text-[15px]" : hero ? "text-[40px] leading-none font-extralight" : "text-[20px] font-light")}
              />
            </div>
            <div className="mt-1.5 h-[3px] overflow-hidden rounded-full bg-[var(--ring-track)]">
              <div className="h-full rounded-full" style={{ width: `${Math.min(100, s.percent)}%`, background: harnessMeta(p.harness).color, opacity: s.extrapolated ? 0.5 : 1 }} />
            </div>
            {!compact && <WeekLine pool={p} className="mt-1 inline-block text-[11px] text-ink-4" />}
          </li>
        );
      })}
      {learning.map((p) => (
        <li key={p.id} className="min-w-0">
          <div className="flex items-baseline gap-2">
            <PoolDot pool={p} />
            <span className="min-w-0 flex-1 truncate text-[12.5px] text-ink-2">{poolLabel(t, p)}</span>
            <span className="text-[12px] text-ink-4">{t("share.learning")}</span>
          </div>
          {!compact && (p.rate.needDays != null || p.usedPercentNow != null) && (
            <div className="mt-1 flex flex-wrap gap-x-3 text-[11px] text-ink-4">
              {p.rate.needDays != null && <span>{learningText(t, p)}</span>}
              {p.usedPercentNow != null && <span>{t("share.weekUsed", { used: Math.round(p.usedPercentNow) })}</span>}
            </div>
          )}
        </li>
      ))}
    </ul>
  );
}

/**
 * One small card per pool for a detail view (a project, a session), beside its $: the percent large with "±",
 * dimmer when extrapolated. Nothing when the key has no share.
 */
export function PoolTiles({ view, rowKey, className }: { view: ShareView | null; rowKey: string; className?: string }) {
  const { t } = useTranslation();
  if (!view) return null;
  const shares = view.rows.get(rowKey) ?? [];
  if (!shares.length) return null;
  return (
    <div className={cn("flex flex-wrap gap-2", className)}>
      {shares.map((s) => {
        const p = view.pools.get(s.poolId);
        return (
          <div key={s.poolId} className="sunken min-w-[132px] rounded-[16px] px-3 py-2" title={view.data.recalculating ? `${shareHint(t, s, p)}\n${t("share.recalculatingHint")}` : shareHint(t, s, p)}>
            <div className="flex items-center gap-1.5 text-[11px] text-ink-3">
              {p && <PoolDot pool={p} />}
              <span className="truncate">{poolLabel(t, p)}</span>
            </div>
            <PctPlusMinus pool={p} s={s} className="mt-1 text-[22px] leading-none font-light text-ink" />
          </div>
        );
      })}
    </div>
  );
}

/** Shares of several keys (a model family's variants) added up per pool, never across pools; highest first. */
export function sharesOf(view: ShareView | null, keys: string[]): QuotaShare[] | undefined {
  if (!view) return undefined;
  const by = new Map<string, QuotaShare>();
  for (const k of keys)
    for (const s of view.rows.get(k) ?? []) {
      const cur = by.get(s.poolId);
      by.set(s.poolId, cur ? { poolId: s.poolId, percent: cur.percent + s.percent, extrapolated: cur.extrapolated || s.extrapolated } : { ...s });
    }
  const out = [...by.values()].sort((a, b) => b.percent - a.percent);
  return out.length ? out : undefined;
}
