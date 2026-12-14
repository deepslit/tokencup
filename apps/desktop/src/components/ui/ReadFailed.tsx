import { useTranslation } from "react-i18next";

/** A scoped retry, useful below the fold where the window-wide notice is out of view. */
export function ReadFailed({ retry, busy }: { retry: () => unknown; busy?: boolean }) {
  const { t } = useTranslation();
  return (
    <div role="alert" className="flex items-center justify-center gap-3 px-3 py-8 text-[13px] text-ink-2">
      {t("pageStatus.readFailed")}
      <button type="button" disabled={busy} onClick={() => void retry()} className="sunken rounded-full px-3 py-1.5 text-ink hover:text-accent disabled:opacity-60">
        {t("pageStatus.retry")}
      </button>
    </div>
  );
}
