import type { QuotaView, Subscription } from "@tokencup/contract";
import { accountIds, isStale, isViewHidden, viewLabel, viewOf, type Keyed } from "./accountKeys.ts";
import { accountPlan } from "./plans.ts";

/** A missing login must never fall back to a different account on the same harness. */
export function subscriptionViews(quotas: QuotaView[] | undefined, sub: Subscription | null | undefined): QuotaView[] | undefined {
  if (!quotas || sub === undefined) return undefined;
  if (!sub) return [];
  const own = quotas.filter((v) => accountIds(v).includes(sub.id));
  if (own.length || accountPlan(sub)) return own;
  return quotas.filter((v) => !v.snapshot.providerId && sub.harnesses.includes(v.snapshot.harness));
}

/** A, B, … Z, AA, AB … */
function letter(i: number): string {
  let s = "";
  for (let n = i + 1; n > 0; n = Math.floor((n - 1) / 26)) s = String.fromCharCode(65 + ((n - 1) % 26)) + s;
  return s;
}

type AccountView = Keyed & { snapshot: { accountLabel?: string | null } };
type Labels = Readonly<Record<string, string | undefined>> | null | undefined;

/** A nickname must distinguish the whole group. Otherwise use stable letters, never raw keys. */
export function accountTags(ids: readonly string[], views: readonly AccountView[], labels: Labels, fallback: (letter: string) => string) {
  const sorted = [...new Set(ids)].sort();
  const tags = new Map<string, string>();
  if (sorted.length < 2) return tags;
  const names = sorted.map((id) => {
    const view = viewOf(views, id);
    return view ? viewLabel(view, labels ?? undefined) || view.snapshot.accountLabel?.trim() : labels?.[id]?.trim();
  });
  const named = names.every(Boolean) && new Set(names).size === sorted.length;
  sorted.forEach((id, i) => tags.set(id, named ? names[i]! : fallback(letter(i))));
  return tags;
}

/** Build tags before filtering, so hidden, stale and re-ordered entries keep their identities. */
export function subscriptionTags(subs: readonly Pick<Subscription, "id" | "label">[], views: readonly AccountView[] | undefined, labels: Labels, fallback: (letter: string) => string) {
  const groups = new Map<string, string[]>();
  for (const { id, label } of subs) {
    const name = label.trim().toLowerCase();
    const ids = groups.get(name);
    if (ids) ids.push(id);
    else groups.set(name, [id]);
  }
  const tags = new Map<string, string>();
  for (const ids of groups.values()) {
    if (ids.length > 1) for (const [id, tag] of accountTags(ids, views ?? [], labels, fallback)) tags.set(id, tag);
  }
  return tags;
}

export const planLabel = (sub: Pick<Subscription, "id" | "label">, tags: ReadonlyMap<string, string>) =>
  tags.has(sub.id) ? `${tags.get(sub.id)} · ${sub.label}` : sub.label;

/**
 * Hidden and dead subscriptions. An auto-added subscription's id is `"<harness>:<accountKey>"`, a key of its account
 * (lib/accountKeys). Where usage is browsed (the overview's 订阅 filter, 订阅回本 with its totals):
 * - hidden: its account is hidden on 订阅 (every key of the view), or — no view for it — its id is in
 *   `hiddenAccounts`. Left out.
 * - stale: its account is "已失效" (0.25.0). Left out of the filter; 订阅回本 folds it into "已失效 (n)".
 * Settings → 订阅 still lists both, marked. Unhiding (or the account coming back to life) brings it back. Pure.
 */

export type SubState = "shown" | "hidden" | "stale";

export interface SubCtx {
  /** AppSettings.hiddenAccounts */
  hidden?: readonly string[];
  /** get_quotas; until it loads, only `hidden` decides */
  views?: readonly Keyed[];
}

export function subscriptionState(id: string, ctx: SubCtx): SubState {
  const v = viewOf(ctx.views, id);
  if (!v) return ctx.hidden?.includes(id) ? "hidden" : "shown";
  if (isViewHidden(v, ctx.hidden)) return "hidden";
  return isStale(v) ? "stale" : "shown";
}

/**
 * The subscriptions to browse: neither hidden nor stale, in their order. `keep` (the one `?sub=` points at) stays
 * either way, so the current selection never vanishes from its own filter.
 */
export function visibleSubscriptions<S extends { id: string }>(subs: readonly S[], ctx: SubCtx, keep?: string | null): S[] {
  return subs.filter((s) => s.id === keep || subscriptionState(s.id, ctx) === "shown");
}

/** 订阅回本: the cards shown, and the stale ones folded below; hidden ones are in neither. */
export function splitSubscriptions<S extends { id: string }>(subs: readonly S[], ctx: SubCtx): { shown: S[]; stale: S[] } {
  const shown: S[] = [];
  const stale: S[] = [];
  for (const s of subs) {
    const st = subscriptionState(s.id, ctx);
    if (st === "shown") shown.push(s);
    else if (st === "stale") stale.push(s);
  }
  return { shown, stale };
}

/** Rows (cycles, ROI…) of the given subscriptions only, so totals add up to the cards they sum. */
export function rowsOfVisible<R extends { subscription: { id: string } }>(rows: readonly R[], visible: readonly { id: string }[]): R[] {
  const ids = new Set(visible.map((s) => s.id));
  return rows.filter((r) => ids.has(r.subscription.id));
}
