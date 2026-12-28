import { History } from "lucide-react";
import type { CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import { useHistorySources } from "@/data/queries";

/**
 * "导入" on a session that came from another tracker (`SessionSummary.importedFrom`, 0.16.0): its harness logs are
 * gone, so it has no project and estimated timing. The tooltip names the source.
 */
export function ImportedBadge({ from }: { from: string }) {
  const { t } = useTranslation();
  const name = useHistorySources().data?.find((s) => s.id === from)?.name ?? from;
  if (from === "claude-otel" || from === "codex-otel") {
    return <span className="pl-badge shrink-0 text-ink-3" title={t(from === "codex-otel" ? "settings.codexCollection" : "settings.claudeCollection")}>OTel</span>;
  }
  return (
    <span className="pl-badge shrink-0" style={{ "--badge": "var(--ink-3)" } as CSSProperties} title={t("history.markerHint", { name })}>
      <History size={10} />
      {t("history.marker")}
    </span>
  );
}
