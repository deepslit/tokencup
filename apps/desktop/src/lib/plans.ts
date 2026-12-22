import { reportDate } from "./reportTime.ts";
import type { AppSettings, Subscription } from "@tokencup/contract";

/**
 * Plan dates (contract 0.12.0, SUBSCRIPTIONS.md "Plan dates"). The backend adds detected Claude / ChatGPT
 * subscriptions and keeps their billing day / start date current (`billingSource = "detected"`).
 */
export const isDetected = (s: Subscription) => s.billingSource === "detected";

/** A detected plan whose price the backend doesn't know (e.g. Codex `prolite`): the UI asks for the price only. */
export const needsPrice = (s: Subscription) => isDetected(s) && !(s.monthlyUsd > 0);

/** Editing the billing day or start date of a detected plan makes it the user's own (`manual`), in the same patch. */
export function planPatch(sub: Subscription, p: Partial<Subscription>): Partial<Subscription> {
  return isDetected(sub) && ("billingDay" in p || "sinceMs" in p) ? { ...p, billingSource: "manual" } : p;
}

/** A change to billing dates makes a detected plan manual without changing its account ID. */
export const accountPlan = (sub: Subscription) => isDetected(sub) || sub.harnesses.some((h) => sub.id.startsWith(`${h}:`));

/** Remove a subscription and suppress automatic re-addition for its account. */
export function removePlan(s: AppSettings, id: string): Partial<AppSettings> {
  const sub = s.subscriptions.find((x) => x.id === id);
  const subscriptions = s.subscriptions.filter((x) => x.id !== id);
  if (!sub || !accountPlan(sub)) return { subscriptions };
  return { subscriptions, dismissedPlans: [...new Set([...(s.dismissedPlans ?? []), id])] };
}

/** Did the subscription list change (added, removed or edited)? Then payback numbers must be refetched. */
export function subscriptionsChanged(a: AppSettings | undefined, b: AppSettings | undefined): boolean {
  return JSON.stringify(a?.subscriptions ?? null) !== JSON.stringify(b?.subscriptions ?? null)
    || JSON.stringify(a?.dismissedPlans ?? []) !== JSON.stringify(b?.dismissedPlans ?? []);
}

/** Keep zero distinct from a cleared field, and never accept exponents or infinities. */
export function parseMonthlyUsd(value: string): number | null {
  const text = value.trim();
  if (!/^(?:\d+\.?\d*|\.\d+)$/.test(text)) return null;
  const n = Number(text);
  return Number.isFinite(n) ? n : null;
}

/** `yyyy-mm-dd` in local time for <input type="date">, and back (local midnight). */
export const toDateInput = (ms: number | null) => {
  if (ms == null) return "";
  const d = reportDate(ms);
  if (!Number.isFinite(d.getTime())) return "";
  return `${String(d.getFullYear()).padStart(4, "0")}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
};
export const fromDateInput = (v: string): number | null => {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(v) || v.startsWith("0000")) return null;
  const ms = reportDate(v + "T00:00:00").getTime();
  return toDateInput(ms) === v ? ms : null;
};
