import { useCallback, useEffect, useLayoutEffect, useState } from "react";
import type { Harness } from "@tokencup/contract";

interface View {
  projectId: string | null;
  search: string;
  harness: Harness | null;
  cursor: { scope: string; page: number; open: string | null };
  monitor: boolean;
}

// Keep just the last visit in this window. A search can include private project
// names, so never persist it in settings or localStorage.
let lastVisit: View | undefined;
const empty = { scope: "", page: 0, open: null };
export function useSessionView(projectId: string | null, urlQ: string | null, linked: string | null, scope: string) {
  const newVisit = (): View => ({
    projectId,
    search: urlQ ?? "",
    harness: null,
    cursor: empty,
    monitor: lastVisit?.monitor ?? false,
  });
  const [view, set] = useState(() =>
    lastVisit?.projectId === projectId && urlQ == null && !linked ? lastVisit : newVisit(),
  );
  const [incoming, setIncoming] = useState(urlQ);
  const [previousLink, setPreviousLink] = useState(linked);
  if (projectId !== view.projectId || incoming !== urlQ || previousLink !== linked) {
    setIncoming(urlQ);
    setPreviousLink(linked);
    if (projectId !== view.projectId || (incoming !== urlQ && urlQ != null) || (previousLink !== linked && linked)) set(newVisit());
  }
  const [search, setSearch] = useState(() => view.search.trim());
  const searching = search !== view.search.trim();
  // Avoid a backend aggregation per keystroke. The old results are hidden immediately.
  useEffect(() => {
    if (!searching) return;
    const timer = setTimeout(() => setSearch(view.search.trim()), 160);
    return () => clearTimeout(timer);
  }, [view.search, searching]);
  const cursor = view.cursor.scope === scope ? view.cursor : { ...empty, scope };
  if (view.cursor !== cursor) set({ ...view, cursor });
  useLayoutEffect(() => {
    // Activity disconnects layout effects for hidden and preloaded pages.
    lastVisit = view;
  }, [view]);
  return {
    search,
    searching,
    input: view.search,
    harness: view.harness,
    ...cursor,
    monitor: view.monitor,
    showMonitor: () => set({ ...view, monitor: !view.monitor }),
    filter: (search: string, harness: Harness | null) => set({ ...view, search, harness, cursor: { ...empty, scope } }),
    turn: (page: number) => set({ ...view, cursor: { scope, page, open: null } }),
    select: useCallback((open: string | null) => set((v) => ({ ...v, cursor: { ...v.cursor, open } })), []),
  };
}
