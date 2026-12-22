import { reportFormatter } from "./reportTime.ts";
import type { HistorySource } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { int, locale, tokens, usd } from "./format";

/** "5.2 万" / "52.4K"; small counts in full ("1,250"). */
function records(n: number): string {
  if (n < 10_000) return int(n);
  if (locale() === "zh-CN") return `${(n / 1e4).toFixed(n < 1e6 ? 1 : 0).replace(/\.0$/, "")} 万`;
  return tokens(n);
}

const day = (ms: number) => reportFormatter(locale(), { month: "numeric", day: "numeric" }).format(ms);

/**
 * What a source brought, in one sentence (HISTORY-SOURCES.md "Telling the user"):
 * "10/01 起 5.2 万条记录，已导入 1,250 个会话，与本机日志重复的 80 个已跳过". `found` prefixes "识别到 cc-switch：".
 */
export function historyLine(t: TFunction, s: HistorySource, found = false): string {
  const sep = locale() === "zh-CN" ? "，" : ", ";
  let body: string;
  switch (s.status) {
    case "nothing_to_import":
      body = s.note ? `${t("history.nothingToImport")} · ${s.note}` : t("history.nothingToImport");
      break;
    case "unsupported":
      body = s.note ?? t("history.unsupported");
      break;
    case "error":
      body = s.note ? `${t("history.error")}：${s.note}` : t("history.error");
      break;
    case "off":
      body = t("history.off");
      break;
    default: {
      const bucket = s.unit === "bucket";
      const parts = [
        [s.fromMs != null ? t("history.since", { from: day(s.fromMs) }) : null, !bucket && s.importedEvents > 0 ? t("history.records", { n: records(s.importedEvents) }) : null]
          .filter(Boolean)
          .join(locale() === "zh-CN" ? " " : " · "),
        t(bucket ? "history.buckets" : "history.sessions", { n: int(s.importedUnits) }),
        s.duplicateUnits > 0 ? t(bucket ? "history.bucketsDup" : "history.sessionsDup", { n: int(s.duplicateUnits) }) : null,
      ].filter(Boolean);
      body = (s.status === "importing" ? `${t("history.importing")}${locale() === "zh-CN" ? "：" : ": "}` : "") + parts.join(sep);
    }
  }
  return found ? `${t("history.found", { name: s.name })}${locale() === "zh-CN" ? "：" : ": "}${body}` : body;
}

/** "按 Tokencup 价格约 $2,357" when it added cost. */
export const historyCost = (t: TFunction, s: HistorySource) => (s.importedCostUsd > 0 ? t("history.cost", { cost: usd(s.importedCostUsd, { decimals: 0 }) }) : null);
