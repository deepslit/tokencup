import type { HistorySource } from "@tokencup/contract";
import { ChevronDown, History } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";
import { historyKey, historySeen, markHistorySeen } from "@/data/history";
import { useHistorySources, useSettings } from "@/data/queries";
import { locale } from "@/lib/format";
import { historyLine } from "@/lib/historyText";

/** What the discovery notices list: sources that brought rows, then the tools that only re-read the logs. */
function pick(list: HistorySource[] | null | undefined) {
  const detected = (list ?? []).filter((s) => s.detected);
  return {
    imports: detected.filter((s) => s.status === "imported" || s.status === "importing").sort((a, b) => a.rank - b.rank),
    logsOnly: detected.filter((s) => s.status === "nothing_to_import"),
  };
}

/**
 * "识别到 cc-switch：10/01 起 5.2 万条记录，已导入 1,250 个会话，与本机日志重复的 80 个已跳过", one line per source
 * that brought rows (at most 4), then "识别到 ccusage、tokscale：直接读取本机日志，无需导入". Errors and unsupported
 * versions are left to Settings → 数据来源. Null when there is nothing to tell.
 */
export function HistoryLines({ list, title, className }: { list: HistorySource[] | null | undefined; title?: string; className?: string }) {
  const { t } = useTranslation();
  const { imports, logsOnly } = pick(list);
  if (!imports.length && !logsOnly.length) return null;
  return (
    <div className={className}>
      {title && (
        <div className="mb-1 text-[12.5px] text-ink">
          {title} <span className="text-ink-3">· {t("history.discoveryNote")}</span>
        </div>
      )}
      <ul className="num flex flex-col gap-0.5 text-[12px] leading-[1.55] text-ink-2">
        {imports.slice(0, 4).map((s) => (
          <li key={s.id}>{historyLine(t, s, true)}</li>
        ))}
        {logsOnly.length > 0 && <li className="text-ink-3">{t("history.foundLogsOnly", { names: new Intl.ListFormat(locale(), { type: "conjunction" }).format(logsOnly.map((s) => s.name)) })}</li>}
      </ul>
    </div>
  );
}

/**
 * Overview notice (HISTORY-SOURCES.md "Telling the user", "让他们放心") for a tracker found after the first-run
 * screen, or for an install that passed it before 0.16.0. The first-run screen lists the same and marks it seen,
 * so the two never repeat each other. Dismissed per set of detected sources: a newly found tool shows it again.
 */
export function HistoryDiscovery() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data } = useHistorySources();
  const firstRunDone = useSettings().data?.discoverySeen === true;
  const [expanded, setExpanded] = useState(false);
  const details = useId();
  const [, rerender] = useState(0);
  const key = historyKey(data);
  const { imports, logsOnly } = pick(data);
  if (!firstRunDone || !key || historySeen(key) || (!imports.length && !logsOnly.length)) return null;
  const dismiss = () => {
    markHistorySeen(key);
    rerender((n) => n + 1);
  };
  const running = imports.filter((s) => s.status === "importing").length;
  return (
    <div className="pl-enter col-span-12 rounded-2xl border border-hairline-2 bg-surface px-3 py-2">
      <div className="flex items-center gap-2">
        <History size={16} className="ml-1 shrink-0 text-accent-ink" />
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 text-[12.5px] text-ink">
          <span className="font-semibold">
            {running ? t("history.inProgress", { n: running }) : t("history.sourcesFound", { n: imports.length + logsOnly.length })}
          </span>
          <span className="text-ink-3">{t("history.discoveryNote")}</span>
        </div>
        <button type="button" onClick={() => setExpanded(!expanded)} aria-expanded={expanded} aria-controls={details}
          className="flex h-8 items-center gap-1 rounded-full px-2 text-[12px] text-ink-2 hover:bg-hairline-2 hover:text-ink">
          {t("history.showDetails")} <ChevronDown size={14} className={expanded ? "rotate-180" : undefined} />
        </button>
        <button type="button" onClick={() => navigate("/settings#history-sources")} className="h-8 rounded-full px-2 text-[12px] text-ink-2 hover:bg-hairline-2 hover:text-ink">
          {t("history.manage")}
        </button>
        <button type="button" onClick={dismiss} className="h-8 rounded-full bg-capsule px-3.5 text-[12px] text-on-ink shadow-pill active:scale-[0.97]">
          {t("history.gotIt")}
        </button>
      </div>
      <div id={details} hidden={!expanded}>
        {expanded && <HistoryLines list={data} className="mt-2 mb-1 border-t border-hairline-2 pt-2 pl-7" />}
      </div>
    </div>
  );
}
