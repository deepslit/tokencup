import { Modal } from "@/components/ui/Modal";
import {
  Boxes,
  CornerDownLeft,
  FolderGit2,
  Gift,
  Gauge,
  Languages,
  LayoutDashboard,
  MessagesSquare,
  PanelTopOpen,
  PiggyBank,
  RefreshCw,
  Search,
  Settings,
  Sparkles,
  SunMoon,
  Trophy,
  Wrench,
  type LucideIcon,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";
import { HarnessStack } from "@/components/ui/HarnessLogo";
import { useProjects, useRefreshQuotas, useSyncNow, useUpdateSettings, useWidgetVisibility } from "@/data/queries";
import { useTheme } from "@/hooks/theme";
import { cn } from "@/lib/cn";
import { RowCost } from "@/components/ui/Cost";
import { lastDays } from "@/lib/range";
import { searchProjects } from "@/lib/projectSearch";
import { useScope } from "@/lib/subscriptionView";
import { inSeason, setWrappedHidden, wrappedYear } from "@/wrapped/season";

interface Item {
  id: string;
  group: string;
  label: string;
  path?: string;
  hint?: ReactNode;
  icon: LucideIcon;
  run: () => void;
  disabled?: boolean;
  keywords?: string;
}

/** Ctrl/⌘ + K: jump to pages and projects, search sessions, run actions. */
export function CommandPalette() {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const blocked = () => !!document.querySelector('dialog[open], [role="dialog"]');
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.repeat || e.altKey) return;
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        if (open) setOpen(false);
        else if (!blocked()) setOpen(true);
      }
    };
    const onOpen = () => { if (!blocked()) setOpen(true); };
    window.addEventListener("keydown", onKey);
    window.addEventListener("tokencup:palette", onOpen);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("tokencup:palette", onOpen);
    };
  }, [open]);
  return open ? <Palette onClose={() => setOpen(false)} /> : null;
}

export const openPalette = () => window.dispatchEvent(new Event("tokencup:palette"));

function Palette({ onClose }: { onClose: () => void }) {
  const { t, i18n } = useTranslation();
  const nav = useNavigate();
  const [q, setQ] = useState("");
  const [sel, setSel] = useState(0);
  const listRef = useRef<HTMLUListElement>(null);
  const [wide, setWide] = useState(false);
  const scope = useScope();
  const projects = useProjects(lastDays(wide ? 365 : 30), scope);
  const matches = useMemo(() => searchProjects(projects.data ?? [], q, q.trim() ? 30 : 5), [projects.data, q]);
  const sync = useSyncNow();
  const refresh = useRefreshQuotas();
  const widget = useWidgetVisibility();
  const update = useUpdateSettings();
  const { pref } = useTheme();

  const items: Item[] = useMemo(() => {
    const go = (to: string) => () => nav(to);
    const pages: Item[] = [
      { id: "p-overview", group: t("palette.pages"), label: t("nav.overview"), icon: LayoutDashboard, run: go("/"), keywords: "overview home today" },
      { id: "p-projects", group: t("palette.pages"), label: t("nav.projects"), icon: Boxes, run: go("/projects"), keywords: "projects" },
      { id: "p-sessions", group: t("palette.pages"), label: t("nav.sessions"), icon: MessagesSquare, run: go("/sessions"), keywords: "sessions" },
      { id: "p-models", group: t("palette.pages"), label: t("nav.models"), icon: Trophy, run: go("/models"), keywords: "models leaderboard" },
      { id: "p-quotas", group: t("palette.pages"), label: t("nav.quotas"), icon: Gauge, run: go("/quotas"), keywords: "quota limits subscriptions accounts dingyue" },
      { id: "p-tools", group: t("palette.pages"), label: t("nav.tools"), icon: Wrench, run: go("/harness"), keywords: "harness tools provider switch account gongju" },
      { id: "p-payback", group: t("palette.pages"), label: t("nav.payback"), icon: PiggyBank, run: go("/payback"), keywords: "payback subscription roi huiben" },
      ...(inSeason()
        ? [{ id: "p-wrapped", group: t("palette.pages"), label: t("wrapped.title", { year: wrappedYear() }), icon: Gift, run: () => (setWrappedHidden(wrappedYear(), false), nav("/wrapped")), keywords: "wrapped year nianzhong zongjie easter egg" }]
        : []),
      { id: "p-recap", group: t("palette.pages"), label: t("nav.recap"), icon: Sparkles, run: go("/recap"), keywords: "recap wrapped week month year review zongjie" },
      { id: "p-settings", group: t("palette.pages"), label: t("nav.settings"), icon: Settings, run: go("/settings"), keywords: "settings preferences" },
    ];
    const nextTheme = pref === "dark" ? "light" : "dark";
    const actions: Item[] = [
      { id: "a-theme", group: t("palette.actions"), label: t("palette.toggleTheme"), icon: SunMoon, run: () => update({ theme: nextTheme }), keywords: "theme dark light" },
      {
        id: "a-lang",
        group: t("palette.actions"),
        label: t("palette.toggleLanguage"),
        icon: Languages,
        run: () => {
          const l = i18n.language.startsWith("zh") ? "en" : "zh-CN";
          update({ language: l });
        },
        keywords: "language 语言",
      },
      { id: "a-sync", group: t("palette.actions"), label: t(sync.isPending ? "common.syncing" : "palette.syncNow"), disabled: sync.isPending, icon: RefreshCw, run: () => void sync.mutate(), keywords: "sync refresh" },
      { id: "a-quota", group: t("palette.actions"), label: t(refresh.busy ? "quotas.refreshing" : "palette.refreshQuotas"), disabled: refresh.busy, icon: Gauge, run: () => refresh.mutate(), keywords: "quota refresh" },
      { id: "a-widget", group: t("palette.actions"), label: t("palette.showWidget"), disabled: widget.busy, icon: PanelTopOpen, run: () => widget.setVisible(true), keywords: "widget float" },
    ];
    const projs: Item[] = matches.map((p) => ({
      id: "pr-" + p.id,
      group: t(wide ? "palette.projectsYear" : "palette.projectsMonth"),
      label: p.name,
      path: p.rootPath,
      hint: (
        <span className="flex items-center gap-2">
          <HarnessStack harnesses={p.harnesses} size={14} />
          <span className="num">
            <RowCost row={p} />
          </span>
        </span>
      ),
      icon: FolderGit2,
      run: () => {
        const params = new URLSearchParams({ p: p.id, span: wide ? "365d" : "30d" });
        if (scope?.subscription) params.set("sub", scope.subscription);
        nav("/projects?" + params, { state: { lookup: Date.now() } });
      },
    }));
    return [...pages, ...actions, ...projs];
  }, [t, i18n.language, nav, matches, wide, scope, pref, update, sync, refresh, widget]);

  const filtered = useMemo(() => {
    const s = q.trim().toLowerCase();
    const base = s ? items.filter((i) => i.id.startsWith("pr-") || (i.label + " " + (i.keywords ?? "")).toLowerCase().includes(s)) : [...items];
    if (s)
      base.push({
        id: "search-sessions",
        group: t("nav.sessions"),
        label: t("palette.searchSessions", { q: q.trim() }),
        icon: Search,
        run: () => nav(`/sessions?q=${encodeURIComponent(q.trim())}`),
      });
    return base;
  }, [items, q, nav, t]);

  useEffect(() => setSel(0), [q, wide]);
  useEffect(() => {
    listRef.current?.querySelector(`[data-i="${sel}"]`)?.scrollIntoView({ block: "nearest" });
  }, [sel]);

  const run = (i: Item | undefined) => {
    if (!i || i.disabled) return;
    i.run();
    onClose();
  };

  let lastGroup = "";
  return (
    <Modal label={t("palette.placeholder")} className="mt-[12vh] w-[600px]" onClose={onClose}>
      <div className="flex max-h-[80dvh] flex-col">
        <div className="flex shrink-0 items-center gap-3 border-b border-hairline-2 px-5 py-4">
          <Search size={17} className="text-ink-3" />
          <input
            data-initial-focus
            role="combobox"
            aria-autocomplete="list"
            aria-expanded="true"
            aria-controls="palette-results"
            aria-activedescendant={filtered[sel] ? `palette-item-${sel}` : undefined}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing) return;
              if (e.key === "ArrowDown") (e.preventDefault(), setSel((s) => Math.min(filtered.length - 1, s + 1)));
              else if (e.key === "ArrowUp") (e.preventDefault(), setSel((s) => Math.max(0, s - 1)));
              else if (e.key === "Enter") run(filtered[sel]);
            }}
            aria-label={t("palette.placeholder")}
            placeholder={t("palette.placeholder")}
            className="flex-1 bg-transparent text-[15px] text-ink outline-none placeholder:text-ink-4"
          />
          <kbd className="sunken rounded-[8px] px-1.5 py-0.5 font-mono text-[10.5px] text-ink-3">Esc</kbd>
        </div>
        <ul id="palette-results" role="listbox" aria-label={t("palette.placeholder")} ref={listRef} className="min-h-0 max-h-[50vh] overflow-y-auto overscroll-contain p-2">
          {filtered.map((it, i) => {
            const head = it.group !== lastGroup ? it.group : null;
            lastGroup = it.group;
            const Icon = it.icon;
            return (
              <li key={it.id} role="presentation">
                {head && <div aria-hidden className="hud px-3 pt-2.5 pb-1">{head}</div>}
                <button
                  type="button"
                  id={`palette-item-${i}`}
                  role="option"
                  tabIndex={-1}
                  aria-selected={i === sel}
                  disabled={it.disabled}
                  data-i={i}
                  onMouseEnter={() => setSel(i)}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => run(it)}
                  className={cn("relative flex w-full items-center gap-3 disabled:opacity-60 rounded-[16px] px-3 py-2.5 text-left text-[13.5px]", i === sel ? "bg-[var(--hairline-2)] text-ink ring-1 ring-[var(--hairline)]" : "text-ink-2")}
                >
                  <span className="sunken relative flex size-8 items-center justify-center rounded-[11px] text-ink-2">
                    <Icon size={15} />
                  </span>
                  <span className="relative min-w-0 flex-1 truncate">
                    <span>{it.label}</span>
                    {it.path && <span className="mt-0.5 block truncate text-[11.5px] text-ink-3" title={it.path}>{it.path}</span>}
                  </span>
                  {it.hint && <span className="relative text-[11.5px] text-ink-3">{it.hint}</span>}
                  {i === sel && <CornerDownLeft size={13} className="relative text-ink-3" />}
                </button>
              </li>
            );
          })}
        </ul>
        <div className="flex shrink-0 items-center justify-between gap-3 border-t border-hairline-2 px-5 py-2.5 text-[12px] text-ink-3">
          <span>{t("palette.hint")}</span>
          <button type="button" className="sunken rounded-full px-3 py-1.5 text-ink-2" aria-pressed={wide} onClick={() => setWide(!wide)}>
            {t(wide ? "palette.projectsMonth" : "palette.projectsYear")}
          </button>
        </div>
      </div>
    </Modal>
  );
}
