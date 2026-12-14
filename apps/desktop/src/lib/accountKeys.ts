/**
 * The keys of one account (contract 0.25.0, docs/design/ACCOUNTS.md §6). A quota view is one account; when the
 * backend found that several entries are the same account (a key and a login, two keys) it returns one view and
 * lists the other `"<harness>:<accountKey>"` keys in `aliases`. Everything the user sets per account
 * (`AppSettings.accountLabels` / `pinnedAccounts` / `hiddenAccounts`) is keyed by those ids, so it is read and
 * written through here, never by `accountId(v.snapshot)` alone:
 * - a label or a pin set on any key applies to the view;
 * - the view is hidden only when every key is hidden; hiding it hides all of them, unhiding unhides all of them.
 * Pure (node --test).
 */

/** What these rules need of a QuotaView. */
export interface Keyed {
  snapshot: { harness: string; accountKey: string };
  aliases?: readonly string[] | null;
  stale?: boolean | null;
}

/** The view's own key first, then its aliases. */
export const accountIds = (v: Keyed): string[] => [`${v.snapshot.harness}:${v.snapshot.accountKey}`, ...(v.aliases ?? [])];

/** `"<harness>:<accountKey>"` → its parts (the account key may itself hold ":"). */
export function splitKey(id: string): { harness: string; accountKey: string } {
  const i = id.indexOf(":");
  return i < 0 ? { harness: id, accountKey: "" } : { harness: id.slice(0, i), accountKey: id.slice(i + 1) };
}

/** Hidden on 订阅: every key of the view is in `hiddenAccounts`. */
export function isViewHidden(v: Keyed, hidden: readonly string[] | undefined): boolean {
  if (!hidden?.length) return false;
  const set = new Set(hidden);
  return accountIds(v).every((k) => set.has(k));
}

/** Pinned: any key of the view is in `pinnedAccounts`. */
export function isViewPinned(v: Keyed, pinned: readonly string[] | undefined): boolean {
  if (!pinned?.length) return false;
  const set = new Set(pinned);
  return accountIds(v).some((k) => set.has(k));
}

/** The user's name for the account: its own key's label, else the first alias that has one. */
export function viewLabel(v: Keyed, labels: Readonly<Record<string, string | undefined>> | undefined): string | undefined {
  if (!labels) return undefined;
  for (const k of accountIds(v)) {
    const l = labels[k]?.trim();
    if (l) return l;
  }
  return undefined;
}

/** `hiddenAccounts` after hiding (all keys added) or unhiding (all keys removed) the view. */
export function withHidden(list: readonly string[], v: Keyed, hide: boolean): string[] {
  const ids = accountIds(v);
  return hide ? [...new Set([...list, ...ids])] : list.filter((x) => !ids.includes(x));
}

/** `pinnedAccounts` after pinning (its own key) or unpinning (every key, so no alias keeps it pinned) the view. */
export function withPinned(list: readonly string[], v: Keyed, pin: boolean): string[] {
  const ids = accountIds(v);
  if (!pin) return list.filter((x) => !ids.includes(x));
  return isViewPinned(v, list) ? [...list] : [...list, ids[0]];
}

/** `accountLabels` after renaming the view: the name goes on its own key, the aliases' names are dropped so it wins;
 *  an empty name (or the plan's own label) clears them all. */
export function withLabel(labels: Readonly<Record<string, string | undefined>>, v: Keyed, value: string, planLabel?: string | null): Record<string, string | undefined> {
  const next = { ...labels };
  const ids = accountIds(v);
  for (const k of ids) delete next[k];
  const name = value.trim();
  if (name && name !== (planLabel ?? "")) next[ids[0]] = name;
  return next;
}

/** The view an account id belongs to (its own key or an alias). */
export function viewOf<V extends Keyed>(views: readonly V[] | undefined, id: string): V | undefined {
  return views?.find((v) => accountIds(v).includes(id));
}

/** 0.25.0 "已失效": no successful fetch for a day, no use in 14 days, not pinned (the backend decides). */
export const isStale = (v: Keyed): boolean => v.stale === true;

/** The harnesses the view's keys come from, its own first: "用于：Kimi Code、Claude Code". */
export const keyHarnesses = (v: Keyed): string[] => [...new Set(accountIds(v).map((k) => splitKey(k).harness))];
