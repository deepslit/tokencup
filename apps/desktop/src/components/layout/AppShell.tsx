import { Suspense, useEffect, useEffectEvent, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import { Outlet, useLocation, useNavigate } from "react-router";
import { source } from "@/data/source";
import { Toast, useToast } from "@/components/ui/Toast";
import { queryClient, useBackendEvents } from "@/data/queries";
import { useApplySettings } from "@/hooks/useApplySettings";
import { useReportZone, useWindowActive } from "@/hooks";
import { SettingsNotice } from "./SettingsNotice";
import { CommandPalette } from "./CommandPalette";
import { DiscoverySummary } from "./DiscoverySummary";
import { FirstSyncBanner } from "./FirstSyncBanner";
import { Logo } from "./Logo";
import { KeptPages } from "./KeptPages";
import { LoadErrors, PageSkeleton, RouteBoundary } from "./PageStatus";
import { PAGES } from "@/pages/registry";
import { SideNav } from "./SideNav";
import { WrappedEntry } from "@/wrapped/WrappedEntry";
import { WidgetToggle } from "./WidgetToggle";
import { UpdateEntry } from "./Updates";
import { useDashboardGlass } from "./useDashboardGlass";

export function AppShell() {
  const loc = useLocation();
  const zone = useReportZone();
  const { t } = useTranslation();
  const labels = useMemo(() => ({ chunk: t("pageStatus.chunkFailed"), crash: t("pageStatus.crashed") }), [t]);
  useBackendEvents();
  useApplySettings();
  const active = useWindowActive();
  const main = useDashboardGlass(active, loc.pathname);
  useNavigateEvents();

  return (
    <div className="relative flex h-full gap-4 overflow-clip p-4">
      <aside className="tc-rail relative z-20 flex shrink-0 flex-col text-[#f4f1ec]">
        <div className="tc-brand flex shrink-0 items-center gap-2.5">
          <Logo className="size-8 shrink-0" />
          <span className="tc-rail-label font-display text-[19px] font-semibold tracking-[-0.035em]">Tokencup</span>
        </div>
        <SideNav />
        <div className="mt-auto shrink-0">
          <UpdateEntry />
          <WrappedEntry key={zone} />
          <WidgetToggle />
        </div>
      </aside>

      <main ref={main} className="relative z-10 min-w-0 flex-1 overflow-y-auto overflow-x-hidden rounded-[22px] tc-scroll">
        <FirstSyncBanner />
        <DiscoverySummary />
        {/*
          Never an empty content area: a page's chunk loads under a skeleton, a failed chunk or a crash shows an
          error card with 重试 (RouteBoundary), and a failed read shows one above the page (LoadErrors).
          Sidebar pages stay mounted (KeptPages): switching back reveals them instead of rebuilding them. No page
          transition: it cost a motion animation per switch and could leave the area empty.
        */}
        <div key={zone} className="min-h-full">
          <LoadErrors />
          <KeptPages labels={labels} />
          {!PAGES[loc.pathname] && (
            <RouteBoundary key={loc.pathname} labels={labels}>
              <Suspense fallback={<PageSkeleton />}>
                <Outlet />
              </Suspense>
            </RouteBoundary>
          )}
        </div>
      </main>
      <WriteErrors />
      <SettingsNotice />
      <CommandPalette />
    </div>
  );
}

/** The initiating row may already have unmounted when an edit fails. */
function WriteErrors() {
  const { t } = useTranslation();
  const { toast, show, dismiss } = useToast();
  const failed = useRef<{ id: number; key: readonly unknown[] } | null>(null);
  useEffect(() => queryClient.getMutationCache().subscribe((event) => {
    if (event.type !== "updated") return;
    const group = event.mutation.options.mutationKey;
    if (!group) return;
    const key = group[0];
    const message = key === "project-edit" ? "projects.editFailed"
      : key === "session-rating" ? "sessions.ratingFailed"
      : key === "price-write" ? "prices.changeFailed"
      : key === "provider-write" ? "providers.changeFailed"
      : key === "quota-refresh" ? "quotas.refreshUnavailable"
      : key === "widget-visibility" ? "nav.widgetFailed"
      : key === "history-switch" ? "history.changeFailed"
      : undefined;
    if (!message) return;
    const id = event.mutation.mutationId;
    if (event.action.type === "error") {
      failed.current = { id, key: group };
      show(t(message));
    }
    // A background refresh or an older in-flight write cannot resolve
    // another operation's error. Never retain submitted values or errors.
    const last = failed.current;
    if (event.action.type === "success" && last && id > last.id &&
        last.key.length === group.length && last.key.every((value, i) => value === group[i])) {
      failed.current = null;
      dismiss();
    }
  }), [show, dismiss, t]);
  return <Toast toast={toast} onDismiss={dismiss} />;
}

/** `app://navigate` — e.g. the widget menu's "设置…" routes the main window to /settings. */
function useNavigateEvents() {
  const navigate = useNavigate();
  // In declarative router mode navigate changes identity on each page.
  // Keep one native subscription for the lifetime of the dashboard.
  const follow = useEffectEvent((path: string) => {
    if (typeof path === "string" && /^\/(?![\\/])/.test(path)) navigate(path);
  });
  useEffect(() => {
    let off: (() => void) | undefined;
    let dead = false;
    void source()
      .onNavigate((path) => {
        if (!dead) follow(path);
      })
      // The native fallback can still open the route if registration fails.
      .then((u) => (dead ? u() : (off = u)), () => {});
    return () => {
      dead = true;
      off?.();
    };
  }, []);
}
