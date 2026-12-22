import { MotionConfig } from "motion/react";
import { lazy, Suspense } from "react";
import { useReportZone } from "@/hooks";
import { readSettingsSnapshot } from "@/data/queries";
import { preloadable } from "@/lib/preloadable";
import { BetaOverview } from "@/pages/overview/betaChunk";
import { BrowserRouter, Navigate, Route, Routes } from "react-router";
import { motionConfigValue, useMotionPref } from "@/lib/motionPref";
import { retry } from "@/lib/retry";
import { preloadPage } from "@/pages/registry";

/**
 * The dashboard and recap windows (main.tsx loads this root; the widget has its own). The shell, the page the window
 * opens on and (when the settings snapshot says so) the Beta overview start loading as soon as this module runs, in
 * parallel; main.tsx renders once they are in (`ready`), so the first render doesn't suspend on code and wait out
 * React's 300 ms reveal throttle (lib/preloadable.ts). Nothing else is fetched ahead: other pages load on hover
 * (KeptPages.wakePage), the recap and a project's sessions when opened (PERF-10X.md: no idle warm-up).
 */
const AppShell = preloadable(() => import("@/components/layout/AppShell").then((m) => m.AppShell));
const ProjectSessionsPage = preloadable(() => import("@/pages/projects/ProjectSessions").then((m) => m.ProjectSessionsPage));
const WrappedPage = preloadable(() => import("@/wrapped/WrappedPage").then((m) => m.WrappedPage));
const path = location.pathname;
export const ready: Promise<unknown> = Promise.allSettled([
  path === "/wrapped" ? WrappedPage.preload() : AppShell.preload(),
  /^\/projects\/[^/]+\/sessions/.test(path) ? ProjectSessionsPage.preload() : null,
  preloadPage(path),
  path === "/" && readSettingsSnapshot()?.dashboardVariant === "beta" ? BetaOverview.preload() : null,
]);
const DevGallery = lazy(() => retry(() => import("@/pages/DevGallery")).then((m) => ({ default: m.DevGallery })));
/** `/lab` (visual pass style gallery) is dev-only: in production the import is dead code and no chunk is emitted. */
const LabPage = import.meta.env.DEV ? lazy(() => import("@/lab/LabPage").then((m) => ({ default: m.LabPage }))) : () => null;

export default function DashboardRoot() {
  const zone = useReportZone();
  return (
    <MotionConfig reducedMotion={motionConfigValue(useMotionPref())}>
      <BrowserRouter>
        <Suspense fallback={null}>
          <Routes>
            <Route path="/wrapped" element={<WrappedPage key={zone} />} />
            {import.meta.env.DEV && <Route path="/dev" element={<DevGallery />} />}
            {import.meta.env.DEV && <Route path="/lab" element={<LabPage />} />}
            {/* the sidebar pages are rendered by AppShell (KeptPages, pages/registry.ts); these routes only match */}
            <Route element={<AppShell />}>
              <Route index element={null} />
              <Route path="projects" element={null} />
              <Route path="projects/:id/sessions" element={<ProjectSessionsPage />} />
              <Route path="sessions" element={null} />
              <Route path="models" element={null} />
              <Route path="quotas" element={null} />
              <Route path="harness" element={null} />
              <Route path="payback" element={null} />
              <Route path="recap" element={null} />
              <Route path="settings" element={null} />
              <Route path="*" element={<Navigate to="/" replace />} />
            </Route>
          </Routes>
        </Suspense>
      </BrowserRouter>
    </MotionConfig>
  );
}
