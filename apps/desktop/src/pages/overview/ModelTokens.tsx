import type { DeviceScope, Overview, TimeRange } from "@tokencup/contract";
import { ChevronRight, Search } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { TextField } from "@/components/ui/form";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { Sheet } from "@/components/ui/Sheet";
import { Skeleton } from "@/components/ui/misc";
import { useModelStats } from "@/data/queries";
import { int, shortModel, tokens } from "@/lib/format";
import { modelColor } from "@/lib/harness";
import { groupModels } from "@/lib/modelFamily";
import { modelTokens, type ModelUsage } from "@/lib/modelTokens";
import type { RangeKey } from "@/lib/range";

type Scope = { range: TimeRange; scope: DeviceScope | null };

/** The preview only reads the existing overview. Full stats are needed only
 * when the user opens a period with models folded into the cost-based tail. */
export function ModelTokens({ overview, range, rangeKey, scope }: Scope & {
  overview?: Overview; rangeKey: RangeKey;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const rows = overview?.byModel;
  const preview = useMemo(() => modelTokens(rows ?? []).matches.slice(0, 3), [rows]);
  if (!rows) return <Skeleton className="mb-4 h-11 rounded-2xl" />;
  if (!rows.length) return null;
  const title = `${t(`range.${rangeKey}`)} · ${t("overview.modelTokens")}`;
  return (
    <>
      <button
        type="button"
        aria-haspopup="dialog"
        onClick={() => setOpen(true)}
        className="glass-strong mb-4 flex min-h-11 w-full items-center gap-4 rounded-2xl px-4 py-2 text-[12.5px] text-ink-2 hover:text-ink"
      >
        <span className="shrink-0 font-medium">{title}</span>
        <span className="flex min-w-0 flex-1 items-center gap-5">
          {preview.map((r, i) => (
            <span key={r.key} title={`${r.key} · ${int(r.total)}`}
              className={`min-w-0 items-center gap-2 ${i === 2 ? "hidden xl:flex" : i === 1 ? "hidden lg:flex" : "flex"}`}>
              <span className="size-2 shrink-0 rounded-full" style={{ background: modelColor(r.key) }} />
              <span className="truncate">{shortModel(r.key)}</span>
              <span className="num shrink-0 font-semibold text-ink">{tokens(r.total)}</span>
            </span>
          ))}
        </span>
        <span className="inline-flex shrink-0 items-center gap-1 text-accent-ink">
          {t("overview.allModels")} <ChevronRight size={14} />
        </span>
      </button>
      {open && (
        <Sheet open title={title} width={820} label={t("common.close")} onClose={() => setOpen(false)}>
          {rows.some((r) => r.key === "__other__")
            ? <AllModels range={range} scope={scope} />
            : <TokenTable rows={rows} />}
        </Sheet>
      )}
    </>
  );
}

function AllModels({ range, scope }: Scope) {
  const q = useModelStats(range, scope);
  const rows = useMemo(() => q.data && groupModels(q.data, false)
    .map(({ key, stats }) => ({ key, tokens: stats.tokens })), [q.data]);
  if (q.isError && !rows) return <ReadFailed retry={() => q.refetch()} busy={q.isFetching} />;
  return <TokenTable rows={rows} />;
}

function TokenTable({ rows }: { rows?: ModelUsage[] }) {
  const { t } = useTranslation();
  const [search, setSearch] = useState("");
  const { matches, total } = useMemo(() => modelTokens(rows ?? [], search), [rows, search]);
  return (
    <div className="px-2 pb-2">
      <div className="sticky top-0 z-10 flex flex-wrap items-center justify-between gap-2 bg-[var(--widget-bg)] py-3">
        <TextField data-initial-focus type="search" icon={<Search size={14} />}
          aria-label={t("models.search")} placeholder={t("models.search")}
          value={search} onChange={(e) => setSearch(e.target.value)} />
        {rows && <span className="text-[12px] text-ink-3">
          {search.trim() ? t("overview.matchedTokens") : t("std.total")}
          <strong className="num ml-2 text-[15px] text-ink">{int(total)} {t("common.tokens")}</strong>
        </span>}
      </div>
      {!rows ? <Skeleton className="h-28 rounded-xl" /> : !matches.length ? (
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
