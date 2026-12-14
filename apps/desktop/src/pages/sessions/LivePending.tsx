import type { LiveSession } from "@tokencup/contract";
import { Info, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { cn } from "@/lib/cn";
import { clock, shortModel, tokens } from "@/lib/format";
import { contextPct } from "@/lib/live";
import { Detail } from "./SessionDetail";

/**
 * A live session picked in 实时会话 that has no row in the list yet: the usage sync hasn't read it (a stuck or
 * slow sync, B42), or the range / filters hide it. Shows what the live data knows; the page swaps in the normal
 * row once `usage://updated` brings it in. `hidden`: the current filters would hide it even when synced.
 */
export function LivePending({ s, hidden, onClear, onClose }: { s: LiveSession; hidden: boolean; onClear: () => void; onClose: () => void }) {
  const { t } = useTranslation();
  const ctx = contextPct(s);
  return (
    <div id="live-pending" className="glass-strong pl-enter mx-2 mb-2 rounded-[18px] px-3 pt-2.5 pb-3">
      <div className="flex items-center gap-3">
        <HarnessLogo harness={s.harness} size={22} />
        <span className="min-w-0 flex-1">
          <span className="block truncate text-[13px] text-ink">{s.title ?? s.sessionId}</span>
          <span className="block truncate text-[11.5px] text-ink-3">{s.projectName ?? t("projects.none")}</span>
        </span>
        <span className="text-[11.5px] text-ink-3">{t(`live.${s.activity}`)}</span>
        <button type="button" onClick={onClose} aria-label={t("common.close")} title={t("common.close")} className="flex size-7 items-center justify-center rounded-full text-ink-4 hover:bg-[var(--hairline-2)] hover:text-ink">
          <X size={14} />
        </button>
      </div>
      <div className="mt-2.5 grid grid-cols-2 gap-x-8 gap-y-2 pl-[34px] text-[12px] md:grid-cols-4">
        <Detail label={t("sessions.models")} value={s.model ? shortModel(s.model) : "—"} />
        <Detail label={t("sessions.turn")} value={s.turnOutputTokens > 0 ? tokens(s.turnOutputTokens) : "—"} />
        <Detail label={t("widget.context")} value={ctx != null ? `${Math.round(ctx)}%` : "—"} />
        <Detail label={t("sessions.started")} value={clock(s.startedMs)} />
        {s.cwd && (
          <div className="col-span-2 md:col-span-4">
            <Detail label={t("sessions.cwd")} value={<span className="font-mono text-[11px] select-text break-all">{s.cwd}</span>} />
          </div>
        )}
      </div>
      <div className={cn("mt-3 ml-[34px] flex flex-wrap items-center gap-2 rounded-[12px] px-2.5 py-1.5 text-[12px]", hidden ? "bg-accent-soft text-ink-2" : "bg-[var(--hairline-2)] text-ink-3")}>
        <Info size={13} className="shrink-0" />
        <span className="min-w-0 flex-1">{hidden ? t("sessions.pendingHidden") : t("sessions.pendingSync")}</span>
        {hidden && (
          <button type="button" onClick={onClear} className="h-7 shrink-0 rounded-full bg-capsule px-3 text-[12px] text-on-ink shadow-pill active:scale-[0.97]">
            {t("sessions.clearFilters")}
          </button>
        )}
      </div>
    </div>
  );
}
