import { AlertTriangle, RotateCw } from "lucide-react";
import { Component, useCallback, useSyncExternalStore, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { Query } from "@tanstack/react-query";
import { Card } from "@/components/ui/Card";
import { Skeleton } from "@/components/ui/misc";
import { languageFailure, setLanguage } from "@/i18n";
import { queryClient } from "@/data/queries";

/**
 * What the content area shows while a page's chunk loads: the page's shape, never an empty area.
 * Pages render their own skeletons once mounted.
 */
export function PageSkeleton() {
  return (
    <div className="px-2 pb-6" aria-busy="true">
      <div className="flex items-end justify-between gap-4 px-2 pt-3 pb-6">
        <div className="flex flex-col gap-2">
          <Skeleton className="h-8 w-44 rounded-full" />
          <Skeleton className="h-3.5 w-64 rounded-full" />
        </div>
        <Skeleton className="h-9 w-56 rounded-full" />
      </div>
      <div className="grid grid-cols-12 gap-4">
        <Skeleton className="col-span-12 h-48 rounded-[30px] lg:col-span-8" />
        <Skeleton className="col-span-12 h-48 rounded-[30px] lg:col-span-4" />
        <Skeleton className="col-span-12 h-64 rounded-[30px]" />
      </div>
    </div>
  );
}

/** A page chunk that failed to load (`import()` rejected): only a reload fetches it again. */
const isChunkError = (e: unknown) =>
  e instanceof Error && /dynamically imported module|Importing a module script failed|error loading dynamically|Failed to fetch/i.test(e.message);

function ErrorCard({ title, detail, onRetry }: { title: string; detail?: string; onRetry: () => void }) {
  const { t } = useTranslation();
  return (
    <Card className="col-span-12 mx-2 mb-4" role="alert">
      <div className="flex items-start gap-3">
        <AlertTriangle size={16} className="mt-0.5 shrink-0 text-warn" />
        <div className="min-w-0 flex-1">
          <div className="text-[13.5px] text-ink">{title}</div>
          {detail && <div className="mt-1 font-mono text-[11.5px] break-words text-ink-3">{detail}</div>}
        </div>
        <button
          type="button"
          onClick={onRetry}
          className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full bg-capsule px-3.5 text-[12.5px] text-on-ink shadow-pill active:scale-[0.97]"
        >
          <RotateCw size={12} />
          {t("pageStatus.retry")}
        </button>
      </div>
    </Card>
  );
}

/**
 * Catches what a page throws, a failed chunk import included (a lazy route otherwise leaves the content area
 * blank). Keyed by the route, so another page starts clean. 重试: a chunk error reloads the window (the
 * failed module can't be imported again in place); anything else remounts the page.
 */
export class RouteBoundary extends Component<{ children: ReactNode; labels: { chunk: string; crash: string } }, { error: unknown }> {
  state = { error: null as unknown };
  static getDerivedStateFromError(error: unknown) {
    return { error };
  }
  componentDidCatch(error: unknown) {
    console.error("[Tokencup] page failed", error);
  }
  render() {
    const { error } = this.state;
    if (error == null) return this.props.children;
    const chunk = isChunkError(error);
    return (
      <div className="pt-4">
        <ErrorCard
          title={chunk ? this.props.labels.chunk : this.props.labels.crash}
          detail={error instanceof Error ? error.message : String(error)}
          onRetry={() => (chunk ? location.reload() : this.setState({ error: null }))}
        />
      </div>
    );
  }
}

/* ── failed reads: include stale results as well as initial failures ── */

const failed = (q: Query) => q.state.status === "error" && q.isActive();
function failedKey(): string {
  return queryClient
    .getQueryCache()
    .getAll()
    .filter(failed)
    .map((q) => `${q.queryHash}:${q.state.errorUpdateCount}`)
    .join("|");
}
const subscribe = (cb: () => void) => queryClient.getQueryCache().subscribe(cb);

/** Keys are internal identifiers. Never display raw backend error strings or paths. */
const namesByRead: Record<string, string> = {
  overview: "nav.overview", week: "nav.overview", series: "std.details", breakdown: "std.details", requests: "std.tabs.requests",
  project: "nav.projects", projects: "nav.projects", "project-rules": "nav.projects", "project-suggestions": "nav.projects",
  sessions: "nav.sessions", "live-sessions": "nav.sessions", models: "nav.models", quota: "nav.quotas",
  "quota-shares": "nav.quotas", "quota-weights": "nav.quotas", settings: "nav.settings", "desktop-status": "nav.settings", recap: "nav.recap",
  "history-sources": "history.title", live: "common.live", sync: "common.refresh", roi: "nav.payback", "sub-history": "nav.payback",
};

export function LoadErrors() {
  const { t } = useTranslation();
  const key = useSyncExternalStore(subscribe, failedKey);
  const retry = useCallback(() => void queryClient.refetchQueries({ predicate: failed }), []);
  const missingLanguage = useSyncExternalStore(languageFailure.subscribe, languageFailure.get);
  if (missingLanguage) return <ErrorCard title={t("pageStatus.languageFailed")} onRetry={() => setLanguage(missingLanguage)} />;
  if (!key) return null;
  const qs = queryClient.getQueryCache().getAll().filter(failed);
  const names = [...new Set(qs.map((q) => {
    const name = String(q.queryKey[0] === "usage" ? q.queryKey[1] : q.queryKey[0]);
    return t(namesByRead[name] ?? "std.details");
  }))].join(" · ");
  const stale = qs.some((q) => q.state.data !== undefined);
  return (
    <div className="pt-4">
      <ErrorCard title={t("pageStatus.loadFailed", { names })} detail={t(stale ? "pageStatus.stale" : "pageStatus.check")} onRetry={retry} />
    </div>
  );
}
