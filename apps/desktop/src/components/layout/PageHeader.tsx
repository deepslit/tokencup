import { AlertCircle, Moon, RefreshCw, Search, Sun, SunMoon } from "lucide-react";
import { openPalette } from "./CommandPalette";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useSyncNow, useUpdateSettings } from "@/data/queries";
import { useTheme } from "@/hooks/theme";
import { when } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { cn } from "@/lib/cn";
import { shortcutLabel } from "@/lib/shortcuts";
import { IconButton } from "@/components/ui/misc";

export function PageHeader({ title, subtitle, children }: { title: ReactNode; subtitle?: ReactNode; children?: ReactNode }) {
  const { t } = useTranslation();
  return (
    <header className="tc-page-header px-1 pt-2 pb-4">
      <div className="flex min-h-[44px] items-center justify-between gap-4">
        <div className="min-w-0">
          <h1 className="pl-page-title font-display text-[26px] leading-tight text-ink">{title}</h1>
          {subtitle && <div className="pl-page-sub mt-1 min-h-[19px] text-[12.5px] leading-[19px]">{subtitle}</div>}
        </div>
        <div className="tc-page-actions flex shrink-0 items-center gap-1.5">
          <button
            type="button"
            onClick={openPalette}
            title={t("palette.placeholder")}
            aria-label={t("palette.placeholder")}
            aria-haspopup="dialog"
            aria-keyshortcuts="Control+K Meta+K"
            className="glass-strong flex h-8 items-center gap-2 rounded-full pr-2 pl-2.5 text-[11.5px] text-ink-2 transition-colors hover:text-ink"
          >
            <Search size={14} />
            <kbd className="rounded-md border border-hairline-2 px-1.5 py-0.5 font-sans text-[10px] font-medium leading-tight">{shortcutLabel("CmdOrCtrl+K", undefined, " ")}</kbd>
          </button>
          <SyncPill />
          <LangButton />
          <ThemeButton />
        </div>
      </div>
      {children && <div className="tc-filters mt-3 flex flex-wrap items-center gap-2 empty:hidden">{children}</div>}
    </header>
  );
}

function SyncPill() {
  const { t } = useTranslation();
  const sync = useSyncNow();
  const sources = sync.data?.sources ?? [];
  const failures = sources.filter((s) => s.lastError);
  const successes = sources.filter((s) => !s.lastError && s.detected && s.lastSyncMs);
  const last = successes.reduce((m, s) => Math.max(m, s.lastSyncMs ?? 0), 0);
  const busy = sync.isPending;
  const failed = sync.isError || failures.length > 0;
  const partial = !sync.isError && failures.length > 0 && !!last;
  const label = busy ? t("common.syncing")
    : failed ? t(partial ? "sync.partial" : "sync.failed")
    : last ? t("common.synced") : t("common.refresh");
  const detail = [
    label,
    failures.length > 0 && failures.map((s) => harnessMeta(s.harness).name).join(" · "),
    last > 0 && t("sync.lastSuccess", { time: when(last) }),
    !busy && t(failed ? "pageStatus.retry" : "common.refresh"),
  ].filter(Boolean).join(" · ");
  return (
    <button
      type="button"
      onClick={() => void sync.mutate()}
      disabled={busy}
      aria-busy={busy}
      aria-label={detail}
      className={cn("glass-strong flex h-8 items-center gap-1.5 rounded-full px-2.5 text-[12px] transition disabled:cursor-wait",
        failed && !busy ? "text-bad" : "text-ink-2 hover:text-ink")}
      title={detail}
    >
      {busy ? <RefreshCw className="ccp-spin" size={13} />
        : failed ? <AlertCircle size={14} />
        : last ? <span className="size-1.5 rounded-full bg-[var(--good)]" /> : <RefreshCw size={13} />}
      <span className="num" role="status">{label}</span>
    </button>
  );
}

function ThemeButton() {
  const { pref } = useTheme();
  const update = useUpdateSettings();
  const { t } = useTranslation();
  const next = pref === "system" ? "light" : pref === "light" ? "dark" : "system";
  const Icon = pref === "system" ? SunMoon : pref === "light" ? Sun : Moon;
  return (
    <IconButton onClick={() => update({ theme: next })} title={t("nav.nextTheme", { current: t(`theme.${pref}`), next: t(`theme.${next}`) })} small>
      <Icon size={14} />
    </IconButton>
  );
}

function LangButton() {
  const { i18n } = useTranslation();
  const update = useUpdateSettings();
  const zh = i18n.language.startsWith("zh");
  const next = zh ? "en" : "zh-CN";
  return (
    <IconButton onClick={() => update({ language: next })} title={zh ? "Switch to English" : "切换为简体中文"} aria-label={zh ? "Switch to English" : "切换为简体中文"} small className="text-[11px] font-semibold">
      {zh ? "EN" : "中"}
    </IconButton>
  );
}
