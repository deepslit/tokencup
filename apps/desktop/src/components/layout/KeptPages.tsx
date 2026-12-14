import { Activity, memo, startTransition, Suspense, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { UNSAFE_LocationContext, useLocation, useNavigationType, type Location, type NavigationType } from "react-router";
import { routeReady } from "@/perf/marks";
import { PAGES, PAGE_PATHS, preloadPage } from "@/pages/registry";
import { PageAgain, PageReady, PageShown } from "./pageReady";
import { PageSkeleton, RouteBoundary } from "./PageStatus";

/** True while the page is on screen; false while it is kept off screen (no "page opened" side effects then). */
export { usePageShown } from "./pageReady";

type LocValue = { location: Location; navigationType: NavigationType };
/** Fallback location for a newly mounted route. */
const fresh = new Map<string, LocValue>();
const freshValue = (path: string): LocValue => {
  let v = fresh.get(path);
  if (!v) {
    const location = { pathname: path, search: "", hash: "", state: null, key: `warm:${path}` } as Location;
    fresh.set(path, (v = { location, navigationType: "POP" as NavigationType }));
  }
  return v;
};
/** Same URL and state: the page keeps the location object it has, so nothing in it re-renders for the visit. */
const sameLoc = (a: Location, b: Location) => a.pathname === b.pathname && a.search === b.search && a.hash === b.hash && a.state === b.state;

/** Keep the two most recent pages for quick backtracking, with effects disconnected. */
const AWAKE_MAX = 2;
const AWAKE_MS = 15_000;

let prepare: ((path: string) => void) | null = null;
/** Ignore a pointer sweeping the rail. A late import must not evict a
 * recently visited page after the pointer or focus has already moved on. */
export function wakePage(path: string, delay = 0) {
  let cancelled = false;
  const start = () => {
    if (!PAGES[path] || cancelled || document.hidden) return;
    void preloadPage(path).then(() => {
      if (!cancelled && !document.hidden) prepare?.(path);
    }, () => {});
  };
  const timer = delay ? window.setTimeout(start, delay) : undefined;
  if (!delay) start();
  return () => {
    cancelled = true;
    if (timer !== undefined) window.clearTimeout(timer);
  };
}

/** Kept for the perf overlay, which used to wait for the idle pre-render; pages are no longer pre-rendered. */
export const pagesWarm = () => true;

/**
 * The sidebar pages (docs/design/FRONTEND-PERF.md "Routes", PERF-10X.md):
 * - recently visited or hovered pages keep their DOM and local state briefly, in a hidden Activity. Hidden effects,
 *   observers and keyboard shortcuts disconnect immediately when the user leaves.
 * - then those unmount: an idle dashboard holds one page's DOM, fibers and query observers, not all nine
 *   (9,192 → ~600 DOM nodes on the overview). Their data stays in the query cache for its gcTime, so coming back
 *   soon renders from the cache without a read; their range / device filter live in module stores (pageStore.ts);
 * - nothing is pre-rendered at idle any more: the next page's code loads on hover (wakePage).
 * Each page keeps the location it last had (its own LocationContext), so navigation elsewhere doesn't re-render it.
 * Scroll position is kept per page. Visits are marked ready (perf/marks.ts) here, from what the pages reported.
 */
export function KeptPages({ labels }: { labels: { chunk: string; crash: string } }) {
  const loc = useLocation();
  const navigationType = useNavigationType();
  const current = PAGES[loc.pathname] ? loc.pathname : null;
  const lastLoc = useRef(new Map<string, LocValue>());
  if (current) {
    const had = lastLoc.current.get(current);
    if (!had || !sameLoc(had.location, loc)) lastLoc.current.set(current, { location: loc, navigationType });
  }

  // pages just left, most recent first
  const [awake, setAwake] = useState<string[]>([]);
  const mru = (p: string, a: string[]) => [p, ...a.filter((x) => x !== p)].slice(0, AWAKE_MAX);
  const [prev, setPrev] = useState(current);
  // pages shown before (this window's life, also ones unmounted since): their entrance animations stay off when they
  // are shown again, revealed or mounted anew (data-kept="again", styles/index.css)
  const left = useRef(new Set<string>());
  if (prev !== current) {
    setPrev(current);
    if (prev) {
      left.current.add(prev);
      setAwake((a) => mru(prev, a));
    }
  }
  useEffect(() => {
    prepare = (p) => {
      if (current === p) return;
      startTransition(() => setAwake((a) => (a[0] === p ? a : mru(p, a))));
    };
    return () => void (prepare = null);
  }, [current]);
  useEffect(() => {
    if (!awake.length) return;
    const id = window.setTimeout(() => startTransition(() => setAwake([])), AWAKE_MS);
    return () => window.clearTimeout(id);
  }, [awake, current]);
  // Let Activity toggle visibility without moving an entire page's DOM on
  // every switch. Only the eviction order needs to track recent visits.
  const kept = new Set(awake);
  if (current) kept.add(current);
  const list = PAGE_PATHS.filter((p) => kept.has(p));

  // pages report once their primary data is rendered (PageReady): a visit to a page that already has is ready now
  const ready = useRef(new Set<string>());
  const firstReady = useRef(false);
  const shown = useRef<string | null>(null); // the page on screen, as of the last commit
  // Defer restoration until the real rows replace the short loading skeleton.
  const restore = useRef<{ path: string; top: number } | null>(null);
  const top = useRef(0);
  const restorePosition = (path: string) => {
    const target = restore.current;
    if (!target || target.path !== path) return;
    const main = document.querySelector("main");
    if (!main) return;
    const apply = (attempt: number) => {
      if (restore.current !== target || shown.current !== path) return;
      main.scrollTop = target.top;
      top.current = main.scrollTop;
      // A previously hidden Activity can expose its rows before the browser has
      // resolved their intrinsic heights. Retry only if the browser clamped the scroll.
      if (attempt < 2 && top.current + 1 < target.top) requestAnimationFrame(() => apply(attempt + 1));
      else restore.current = null;
    };
    apply(0);
  };
  const reports = useRef(new Map<string, () => void>());
  const report = (p: string) => {
    let f = reports.current.get(p);
    if (!f)
      reports.current.set(
        p,
        (f = () => {
          // cold open: the first page with its data on screen (the perf overlay and benchmark runs read it)
          if (!firstReady.current) {
            firstReady.current = true;
            performance.mark("ccp:first-ready", { detail: p });
          }
          ready.current.add(p);
          if (shown.current === p) {
            routeReady(p);
            restorePosition(p);
          }
        }),
      );
    return f;
  };
  // an unmounted page has to report again when it mounts next time
  for (const p of ready.current) if (!kept.has(p)) ready.current.delete(p);
  useEffect(() => {
    if (current && ready.current.has(current)) routeReady(current);
  }, [current, loc]);

  // Per-page scroll position of the shared scroll container. Followed with a passive listener rather than read on
  // the switch: reading (or setting) scrollTop right after the new page appears forces its layout there and then,
  // so it is set only when it has to change.
  const scroll = useRef(new Map<string, number>());
  useEffect(() => {
    const main = document.querySelector("main");
    if (!main) return;
    const on = () => void (top.current = main.scrollTop);
    const cancel = () => void (restore.current = null);
    main.addEventListener("scroll", on, { passive: true });
    main.addEventListener("wheel", cancel, { passive: true });
    main.addEventListener("pointerdown", cancel, { passive: true });
    return () => {
      main.removeEventListener("scroll", on);
      main.removeEventListener("wheel", cancel);
      main.removeEventListener("pointerdown", cancel);
    };
  }, []);
  useLayoutEffect(() => {
    const main = document.querySelector("main");
    if (shown.current && !restore.current) scroll.current.set(shown.current, top.current);
    shown.current = current;
    const destination = new URLSearchParams(loc.search);
    const explicit = loc.hash || ["q", "project", "p", "session"].some((key) => destination.has(key));
    const want = current && !explicit ? (scroll.current.get(current) ?? 0) : 0;
    restore.current = current && want ? { path: current, top: want } : null;
    if (current && want && ready.current.has(current)) restorePosition(current);
    else if (main && top.current) main.scrollTop = top.current = 0;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [current]);

  return (
    <>
      {list.map((p) => {
        const visible = p === current;
        return (
          <KeptPage
            key={p}
            path={p}
            visible={visible}
            again={visible && left.current.has(p)}
            value={lastLoc.current.get(p) ?? freshValue(p)}
            labels={labels}
            report={report(p)}
          />
        );
      })}
    </>
  );
}

/** One kept page. Memoised: navigating elsewhere (or AppShell re-rendering) leaves a hidden page's props equal, so
 *  React skips it instead of re-rendering it at offscreen priority. */
const KeptPage = memo(function KeptPage({
  path,
  visible,
  again,
  value,
  labels,
  report,
}: {
  report: () => void;
  path: string;
  visible: boolean;
  again: boolean;
  value: LocValue;
  labels: { chunk: string; crash: string };
}) {
  // shown before when it mounted, or mounted off screen (woken by a hover): motion entrances stay off for this mount
  // (PageAgain), so nothing animates out of sight and a page coming back doesn't replay them
  const [mountedAgain] = useState(again || !visible);
  // the same element every time: showing / hiding the page re-renders only what reads the location or PageShown
  const page = useMemo(() => {
    const Page = PAGES[path];
    return (
      <RouteBoundary labels={labels}>
        <Suspense fallback={<PageSkeleton />}>
          <Page />
        </Suspense>
      </RouteBoundary>
    );
  }, [path, labels]);
  return (
    <Activity mode={visible ? "visible" : "hidden"}>
      <div data-kept={again ? "again" : undefined}>
        <PageShown.Provider value={visible}>
          <PageReady.Provider value={report}>
            <PageAgain.Provider value={mountedAgain}>
              <UNSAFE_LocationContext.Provider value={value}>{page}</UNSAFE_LocationContext.Provider>
            </PageAgain.Provider>
          </PageReady.Provider>
        </PageShown.Provider>
      </div>
    </Activity>
  );
});
