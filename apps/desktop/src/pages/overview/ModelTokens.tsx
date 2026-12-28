import { Search } from "lucide-react";
import { useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { TextField } from "@/components/ui/form";
import { Sheet } from "@/components/ui/Sheet";
import { int } from "@/lib/format";
import { modelTokens, type ModelUsage } from "@/lib/modelTokens";
import type { RangeKey } from "@/lib/range";

/** Search the existing scoped breakdown before pagination or the Beta top-five cut. */
export function ModelTokens({ rows, rangeKey }: { rows: ModelUsage[]; rangeKey: RangeKey }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const title = `${t(`range.${rangeKey}`)} · ${t("overview.modelTokens")}`;
  return (
    <>
      <button
        type="button"
        aria-haspopup="dialog"
        aria-label={title}
        title={t("models.search")}
        onClick={() => setOpen(true)}
        className="inline-flex items-center gap-1 whitespace-nowrap font-medium text-accent-ink hover:underline"
      >
        {t("overview.tokens")} <Search aria-hidden size={12} />
      </button>
      {open && createPortal(
        <Sheet open title={title} width={820} label={t("common.close")} onClose={() => setOpen(false)}>
          <TokenTable rows={rows} />
        </Sheet>,
        document.body,
      )}
    </>
  );
}

function TokenTable({ rows }: { rows: ModelUsage[] }) {
  const { t } = useTranslation();
  const [search, setSearch] = useState("");
  const { matches, total } = useMemo(() => modelTokens(rows, search), [rows, search]);
  return (
    <div className="px-2 pb-2">
      <div className="sticky top-0 z-10 flex flex-wrap items-center justify-between gap-2 bg-[var(--widget-bg)] py-3">
        <TextField data-initial-focus type="search" icon={<Search size={14} />}
          aria-label={t("models.search")} placeholder={t("models.search")}
          value={search} onChange={(e) => setSearch(e.target.value)} />
        <span className="text-[12px] text-ink-3">
          {search.trim() ? t("overview.matchedTokens") : t("std.total")}
          <strong className="num ml-2 text-[15px] text-ink">{int(total)} {t("common.tokens")}</strong>
        </span>
      </div>
      {!matches.length ? (
        <p className="py-8 text-center text-[13px] text-ink-3">{t("models.noMatch")}</p>
      ) : (
        <table className="w-full text-right text-[12px]">
          <thead className="text-[11px] text-ink-3">
            <tr>
              <th className="py-2 text-left font-medium">{t("models.model")}</th>
              {(["tokens", "freshInput", "output", "cacheRead", "cacheWrite"] as const).map((k) => (
                <th key={k} className="pl-3 font-medium">{t(`overview.${k}`)}</th>
              ))}
            </tr>
          </thead>
          <tbody className="num">
            {matches.map(({ key, total, tokens: counts }) => (
              <tr key={key} className="border-t border-hairline-2 text-ink-2">
                <th scope="row" className="max-w-48 py-3 text-left font-medium text-ink [overflow-wrap:anywhere]">{key}</th>
                <td className="pl-3 font-semibold text-ink">{int(total)}</td>
                <td className="pl-3">{int(counts.input)}</td>
                <td className="pl-3">{int(counts.output)}</td>
                <td className="pl-3">{int(counts.cacheRead)}</td>
                <td className="pl-3">{int(counts.cacheWrite + counts.cacheWrite1h)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}
