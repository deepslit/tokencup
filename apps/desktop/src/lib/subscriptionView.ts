import type { DeviceScope, Subscription } from "@tokencup/contract";
import { useCallback, useEffect, useMemo, useSyncExternalStore } from "react";
import { useLocation, useSearchParams } from "react-router";
import { useSettings } from "@/data/queries";
import { useDeviceScope } from "./devices";

/**
 * Per-subscription view (contract 0.17.0, docs/design/SUBSCRIPTION-VIEW.md): `?sub=<subscription id>` on Overview,
 * kept on Projects / Sessions / 模型榜. In the URL, and in memory for the app session: it survives visits to
 * 订阅回本 / 设置 and comes back on those pages; it resets on restart. Not in settings; not in the widget.
 */

export const SUB_PARAM = "sub";
/** The pages that keep the selection while the user navigates. */
export const SUB_ROUTES = ["/", "/projects", "/sessions", "/models"];

let remembered: string | null = null;
const listeners = new Set<() => void>();
const subscribe = (f: () => void) => (listeners.add(f), () => void listeners.delete(f));
function remember(id: string | null) {
  if (id === remembered) return;
  remembered = id;
  listeners.forEach((f) => f());
}
/** Reset together with other URL filters in a single navigation. */
export const forgetSubscription = () => remember(null);

/** The selection kept for the app session (the sidebar links carry it). */
export const useRememberedSub = () => useSyncExternalStore(subscribe, () => remembered);

/** The sidebar calls this: a SUB_ROUTES URL with `?sub=` (a link from 订阅 / 订阅回本) becomes the remembered one. */
export function useRememberSubFromUrl() {
  const { pathname, search } = useLocation();
  useEffect(() => {
    const id = new URLSearchParams(search).get(SUB_PARAM);
    if (id && SUB_ROUTES.includes(pathname)) remember(id);
  }, [pathname, search]);
}

/** The URL's selection, else the remembered one. */
export function useSubSel(): string | null {
  const [params] = useSearchParams();
  const kept = useRememberedSub();
  return params.get(SUB_PARAM) || kept;
}

/** Choose a subscription (null = 全部) on the current page, keeping the other query params. */
export function useSetSub() {
  const [, setParams] = useSearchParams();
  return useCallback(
    (id: string | null) => {
      remember(id);
      setParams((p) => {
        const next = new URLSearchParams(p);
        if (id) next.set(SUB_PARAM, id);
        else next.delete(SUB_PARAM);
        return next;
      });
    },
    [setParams],
  );
}

/** Device + subscription scope for the reads on Overview, Projects, Sessions and 模型榜. */
export function useScope(): DeviceScope | null {
  const devices = useDeviceScope();
  const sub = useSubSel();
  return useMemo(() => (sub ? { devices: devices?.devices ?? [], subscription: sub } : devices), [devices, sub]);
}

/** The selected subscription from settings; `undefined` while settings load, `null` for an unknown id. */
export function useSelectedSub(): { id: string | null; sub: Subscription | null | undefined } {
  const id = useSubSel();
  const settings = useSettings().data;
  return { id, sub: !id ? null : settings ? (settings.subscriptions.find((s) => s.id === id) ?? null) : undefined };
}

/** `/projects` → `/projects?sub=…` while a subscription is chosen (only for SUB_ROUTES). */
export const withSub = (path: string, sub: string | null) => (sub && SUB_ROUTES.includes(path) ? `${path}?${SUB_PARAM}=${encodeURIComponent(sub)}` : path);

/** Link to the Overview filtered to one subscription (cards on 订阅 and 订阅回本). */
export const overviewFor = (id: string) => `/?${SUB_PARAM}=${encodeURIComponent(id)}`;
