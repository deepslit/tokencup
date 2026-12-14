import type { HistorySource, HistorySourceStatus } from "@tokencup/contract";
import { History, LoaderCircle } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { useLocation } from "react-router";
import { usePageShown } from "@/components/layout/pageReady";
import { useTranslation } from "react-i18next";
import { ConfirmAction } from "@/components/ui/ConfirmAction";
import { HarnessStack } from "@/components/ui/HarnessLogo";
import { Toggle } from "@/components/ui/form";
import { importsRows } from "@/data/history";
import { useSetHistorySource } from "@/data/queries";
import { cn } from "@/lib/cn";
import { locale } from "@/lib/format";
import { historyCost, historyLine } from "@/lib/historyText";

const TONE: Record<HistorySourceStatus, string> = {
  imported: "var(--good)",
  importing: "var(--accent)",
  nothing_to_import: "var(--ink-3)",
  unsupported: "var(--warn)",
  off: "var(--ink-4)",
  error: "var(--bad)",
};

/**
 * Settings → 数据来源, below the harness logs: other trackers found on this device (HISTORY-SOURCES.md, 0.16.0).
 * One row per detected source: status, span, imported / duplicate counts, cost, and its switch (sources that only
 * re-read the harness logs or that are unsupported have none). cc-switch's switch is `readCcSwitch` too.
 */
export function HistorySources({ list }: { list: HistorySource[] }) {
  const { t } = useTranslation();
  const { change, busy } = useSetHistorySource();
  const [turnOff, setTurnOff] = useState<string>();
  const candidate = list.find((s) => s.id === turnOff && s.enabled);
  const request = (source: HistorySource, enabled: boolean) => {
    if (busy) return;
    if (!enabled) setTurnOff(source.id);
    else change.mutate({ id: source.id, enabled });
  };
  const marker = useRef<HTMLDivElement>(null);
  const { hash } = useLocation();
  const shown = usePageShown();
  useEffect(() => {
    if (!shown || hash !== "#history-sources") return;
    const id = requestAnimationFrame(() => marker.current?.scrollIntoView({ block: "start" }));
    return () => cancelAnimationFrame(id);
  }, [shown, hash]);
  // Removing an external tracker must not hide controls for already imported rows.
  const managed = (s: HistorySource) => s.detected || s.importedEvents > 0 || !s.enabled;
  const found = list.filter(managed).sort((a, b) => a.rank - b.rank || b.importedUnits - a.importedUnits);
  const missing = list.filter((s) => !managed(s));
  return (
    <div ref={marker} id="history-sources" className="mt-4 scroll-mt-4 border-t border-hairline-2 pt-3.5">
      <div className="text-[13px] font-medium text-ink">{t("history.title")}</div>
      <p className="mt-0.5 max-w-[60ch] text-[11.5px] leading-[1.55] text-ink-3">{t("history.desc")}</p>
      {found.length > 0 && (
        <ul className="mt-2 flex flex-col">
          {found.map((s) => {
            const cost = historyCost(t, s);
            const pending = busy === s.id;
            const failed = change.isError && change.variables.id === s.id;
            return (
              <li key={s.id} className="flex items-start gap-3 border-b border-hairline-2 py-2.5 last:border-0">
                <span className="sunken mt-0.5 flex size-7 shrink-0 items-center justify-center rounded-full text-ink-3">
                  <History size={14} />
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="text-[13px] text-ink">{s.name}</span>
                    <span className="pl-badge inline-flex items-center gap-1" style={{ "--badge": TONE[s.status] } as CSSProperties}>
                      {s.status === "importing" && <LoaderCircle size={10} className="animate-spin" />}
                      {t(`history.status.${s.status}`)}
                    </span>
                    {s.harnesses.length > 0 && <HarnessStack harnesses={s.harnesses.slice(0, 4)} size={12} />}
                  </div>
                  <div className={cn("num mt-0.5 text-[11.5px] leading-[1.5]", s.status === "error" ? "text-bad" : "text-ink-3")}>{historyLine(t, s)}</div>
                  {(cost || s.id === "cc-switch") && (
                    <div className="num text-[11px] leading-[1.5] text-ink-4">{[cost, s.id === "cc-switch" ? t("history.ccSwitchBoth") : null].filter(Boolean).join(" · ")}</div>
                  )}
                  {failed && <p role="alert" className="mt-1 text-[12px] text-bad">{t("history.changeFailed")}</p>}
                </div>
                {(importsRows(s) || s.importedEvents > 0 || s.id === "cc-switch") && (
                  <span className="mt-0.5 flex shrink-0 items-center gap-2" title={s.enabled ? t("history.switchHint") : undefined}>
                    {pending && <LoaderCircle size={14} className="ccp-spin text-ink-3" role="status" aria-label={t("settings.saving")} />}
                    <Toggle checked={s.enabled} disabled={!!busy} onChange={(enabled) => request(s, enabled)} label={s.name} />
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {candidate && (
        <ConfirmAction
          title={t("history.turnOff", { name: candidate.name })}
          confirm={t("history.remove")}
          onCancel={() => setTurnOff(undefined)}
          onConfirm={() => {
            setTurnOff(undefined);
            if (!busy) change.mutate({ id: candidate.id, enabled: false });
          }}
        >
          <p>{t("history.consequence", { name: candidate.name })}</p>
          {candidate.id === "cc-switch" && <p className="mt-2">{t("history.ccStop")}</p>}
        </ConfirmAction>
      )}
      {missing.length > 0 && <p className="mt-1 text-[11px] text-ink-4">{t("history.alsoKnown", { names: new Intl.ListFormat(locale(), { type: "conjunction" }).format(missing.map((s) => s.name)) })}</p>}
    </div>
  );
}
