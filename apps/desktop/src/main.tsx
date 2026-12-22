import { onReportZone, reportZone } from "./lib/reportTime";
import "./styles/index.css";
import { QueryClientProvider } from "@tanstack/react-query";
import React, { useEffect } from "react";
import ReactDOM from "react-dom/client";
import { queryClient, useSettings } from "./data/queries";
import { loadSource } from "./data/source";
import { ThemeProvider } from "./hooks/theme";
import { i18nReady } from "./i18n";
import { setMotionSetting } from "./lib/motionPref";
import { retry } from "./lib/retry";

/**
 * Entry shared by every window (PERF-10X.md). It holds only what all of them need: React, the query client, the
 * window's language, the theme. Each window's own code is a separate root, fetched here in parallel with the data
 * source and the language:
 * - the widget (widget/WidgetRoot) brings no router, no motion library, no dashboard parts;
 * - the dashboard (app/DashboardRoot) also starts loading the page it opens on, so code and data don't wait in turn.
 * Windows are created again each time they are shown (B66), so this is the cold-open path.
 */
// perf runs: `?profile` samples the cold open (JS Self-Profiling, needs CCP_PROFILE=1 on the preview server) until
// the first page has its data; the trace is left on `window.__ccpProfile` (src/perf/ only reads it)
if ((import.meta.env.DEV || import.meta.env.VITE_PERF) && location.search.includes("profile")) {
  const P = (window as unknown as { Profiler?: new (o: { sampleInterval: number; maxBufferSize: number }) => { stop(): Promise<unknown> } }).Profiler;
  if (P) {
    const prof = new P({ sampleInterval: 1, maxBufferSize: 100_000 });
    new PerformanceObserver((l, o) => {
      if (!l.getEntriesByName("ccp:first-ready").length) return;
      o.disconnect();
      void prof.stop().then((t) => ((window as unknown as { __ccpProfile?: unknown }).__ccpProfile = t));
    }).observe({ type: "mark" });
  }
}

const isWidget = location.pathname.startsWith("/widget");
const rootModule = isWidget ? retry(() => import("./widget/WidgetRoot")) : retry(() => import("./app/DashboardRoot"));

/** Every window mirrors the Motion setting onto <html data-motion> (lib/motionPref); the dashboard adds MotionConfig. */
function MotionAttr() {
  const motion = useSettings().data?.motion;
  useEffect(() => setMotionSetting(motion), [motion]);
  useEffect(() => { window.dispatchEvent(new Event("tokencup:mounted")); }, []);
  return null;
}

function windowFailed() {
  window.dispatchEvent(new Event("tokencup:failed"));
}

try {
  // Observe all three startup promises immediately. A rejected import must
  // still leave a way to retry even before the router can mount.
  const [{ default: Root, ready }] = await Promise.all([rootModule, loadSource(), i18nReady]);
  await ready;
  // perf runs: `await ccpTour()` in the console (src/perf/tour.ts); not in normal builds
  if (import.meta.env.DEV || import.meta.env.VITE_PERF) {
    const w = window as unknown as Record<string, unknown>;
    w.ccpTour = (o?: import("./perf/tour").TourOptions) => import("./perf/tour").then((t) => t.tour(o));
    w.ccpWidgetProbe = (s?: number) => import("./perf/tour").then((t) => t.widgetProbe(s));
    // `?source=replay` by hand (pages the tour doesn't open): reset, click around, then read how the reads matched
    w.ccpReplayReset = () => import("./perf/source").then((s) => s.resetReplayStats());
    w.ccpReplayStats = () => import("./perf/source").then((s) => JSON.parse(JSON.stringify(s.replayStats)) as unknown);
    // memory runs: queries in the cache, how many are observed, and their data size (JSON chars)
    w.ccpCacheStats = () => {
      const all = queryClient.getQueryCache().getAll();
      const bytes = all.reduce((a, q) => a + (JSON.stringify(q.state.data ?? null)?.length ?? 0), 0);
      return { queries: all.length, observed: all.filter((q) => q.getObserversCount() > 0).length, mb: Math.round(bytes / 1e4) / 100 };
    };
    // the real app (WebView2, visible window): Ctrl+Alt+Shift+P runs the tour and shows the numbers (perf/overlay.ts)
    window.addEventListener("keydown", (e) => {
      if (!(e.ctrlKey && e.altKey && e.shiftKey && e.code === "KeyP")) return;
      e.preventDefault();
      void import("./perf/overlay").then((o) => o.runOverlay());
    });
  }

  function ReportingRoot() {
    const zone = React.useSyncExternalStore(onReportZone, reportZone);
    return <Root key={zone ?? "system"} />;
  }

  ReactDOM.createRoot(document.getElementById("root") as HTMLElement, { onUncaughtError: windowFailed }).render(
    <React.StrictMode>
      <QueryClientProvider client={queryClient}>
        <ThemeProvider>
          <MotionAttr />
          <ReportingRoot />
        </ThemeProvider>
      </QueryClientProvider>
    </React.StrictMode>,
  );
} catch {
  windowFailed();
}
