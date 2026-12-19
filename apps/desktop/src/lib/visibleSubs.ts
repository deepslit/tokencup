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

/** Hiding an account removes it from live summaries, but its usage history stays accessible. */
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

/** Widget totals only. A dashboard selection must never affect these. */
export function visibleSubscriptions<S extends { id: string }>(subs: readonly S[], ctx: SubCtx): S[] {
  return subs.filter((s) => subscriptionState(s.id, ctx) === "shown");
}

/** Payback folds the two inactive groups separately and sums only the shown group. */
export function splitSubscriptions<S extends { id: string }>(subs: readonly S[], ctx: SubCtx): Record<SubState, S[]> {
  const groups: Record<SubState, S[]> = { shown: [], hidden: [], stale: [] };
  for (const sub of subs) groups[subscriptionState(sub.id, ctx)].push(sub);
  return groups;
}

/** Overview also lists hidden accounts for history. Keep a stale deep link selectable until cleared. */
export function usageSubscriptions<S extends { id: string }>(subs: readonly S[], ctx: SubCtx, selected?: string | null) {
  return subs.flatMap((sub) => {
    const state = subscriptionState(sub.id, ctx);
    return state === "stale" && sub.id !== selected ? [] : [{ sub, state }];
  });
}

/** Rows (cycles, ROI…) of the given subscriptions only, so totals add up to the cards they sum. */
export function rowsOfVisible<R extends { subscription: { id: string } }>(rows: readonly R[], visible: readonly { id: string }[]): R[] {
  const ids = new Set(visible.map((s) => s.id));
  return rows.filter((r) => ids.has(r.subscription.id));
}
