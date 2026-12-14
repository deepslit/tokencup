import { useContext, useEffect } from "react";
import { PageReady } from "@/components/layout/pageReady";

/**
 * Route-switch timing (docs/design/FRONTEND-PERF.md): "route:start" on a sidebar click, "route:ready" in the task
 * right after the new page committed its primary data (all main-thread work for the switch; the paint follows in
 * the next frame). Not tied to rAF: a background or unfocused window throttles frames (8 fps measured), which
 * would swamp the number. Two `performance.mark`s per switch and one small array; the tour reads them.
 */
export interface RouteSample {
  path: string;
  ms: number;
  at: number;
}

let pending: { path: string; t: number } | null = null;
export const routeSamples: RouteSample[] = [];
let visits = 0;

export function routeStart(path: string) {
  // PerformanceEntry buffers live as long as this tray app. Retain only a
  // bounded batch of diagnostics and leave unrelated marks intact.
  if (visits++ >= 500) {
    performance.clearMarks("route:start");
    performance.clearMarks("route:ready");
    visits = 1;
  }
  pending = { path, t: performance.now() };
  performance.mark("route:start", { detail: path });
}

/** Marks the switch to `path` ready, in the task after the current commit (its effects have run). */
export function routeReady(path: string) {
  const p = pending;
  if (!p || p.path !== path) return;
  setTimeout(() => {
    if (pending !== p) return;
    pending = null;
    const end = performance.now();
    performance.mark("route:ready", { detail: p.path });
    routeSamples.push({ path: p.path, ms: end - p.t, at: end });
    if (routeSamples.length > 500) routeSamples.shift();
  }, 0);
}

/**
 * The page calls this with `true` once its primary query data is rendered. A kept page reports to KeptPages
 * (pageReady.ts), which marks each visit, also the later ones of a page that stays mounted; the page itself
 * doesn't read the location for it, so a visit doesn't re-render it. Elsewhere the page marks itself.
 */
export function useRouteReady(ready: boolean) {
  const report = useContext(PageReady);
  useEffect(() => {
    if (!ready) return;
    if (report) report();
    else routeReady(window.location.pathname);
  }, [ready, report]);
}
