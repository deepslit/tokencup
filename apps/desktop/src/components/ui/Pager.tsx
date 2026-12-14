import { ChevronLeft, ChevronRight, ChevronsLeft } from "lucide-react";
import { useTranslation } from "react-i18next";
import { int } from "@/lib/format";

interface Props {
  page: number;
  total?: number;
  onFirst: () => void;
  onPrev: () => void;
  onNext: () => void;
  hasNext: boolean;
  busy?: boolean;
}

const button = "grid size-8 shrink-0 place-items-center rounded-full text-ink-2 transition-colors enabled:hover:bg-[var(--surface-strong)] disabled:opacity-35";

/** Keeps the controls in place while a different page is loading. Page indices start at zero. */
export function Pager({ page, total, onFirst, onPrev, onNext, hasNext, busy }: Props) {
  const { t } = useTranslation();
  return (
    <div role="group" aria-label={t("pager.label")} className="sunken inline-flex items-center gap-0.5 rounded-full p-0.5">
      <button type="button" className={button} disabled={page === 0 || busy} title={t("pager.first")} aria-label={t("pager.first")} onClick={onFirst}>
        <ChevronsLeft size={15} />
      </button>
      <button type="button" className={button} disabled={page === 0 || busy} title={t("pager.previous")} aria-label={t("pager.previous")} onClick={onPrev}>
        <ChevronLeft size={15} />
      </button>
      <span className="num px-2 text-[12px] whitespace-nowrap text-ink-2" aria-live="polite" aria-atomic="true" aria-busy={busy}>
        {t("pager.page", { n: int(page + 1) })}
        {total != null && <span className="text-ink-3"> · {t("pager.total", { n: int(total) })}</span>}
      </span>
      <button type="button" className={button} disabled={!hasNext || busy} title={t("pager.next")} aria-label={t("pager.next")} onClick={onNext}>
        <ChevronRight size={15} />
      </button>
    </div>
  );
}
