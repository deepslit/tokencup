import { AlertTriangle, X } from "lucide-react";
import { useEffect, useState } from "react";
import { Link, useLocation } from "react-router";
import { useTranslation } from "react-i18next";
import { settingsWriter, useDesktopStatus, useSettingsStatus } from "@/data/queries";

/** Visible on every dashboard route, including when a write finishes after navigation. */
export function SettingsNotice() {
  const { t } = useTranslation();
  const { saving, failed } = useSettingsStatus();
  const [slow, setSlow] = useState(false);
  const { data } = useDesktopStatus();
  const { pathname } = useLocation();
  const [dismissed, dismiss] = useState<typeof data>();
  const warning = data && data !== dismissed && (data.hotkeyFailed || data.startupFailed);
  useEffect(() => {
    if (!saving) {
      setSlow(false);
      return;
    }
    const id = window.setTimeout(() => setSlow(true), 500);
    return () => window.clearTimeout(id);
  }, [saving]);
  if (!failed && !(slow && saving)) {
    if (!warning || pathname === "/settings") return null;
    return (
      <div className="glass-strong fixed right-7 bottom-7 z-[80] flex max-w-[min(430px,90vw)] items-center gap-3 rounded-[20px] px-3 py-2 text-[13px] text-ink shadow-float" role="status">
        <AlertTriangle className="shrink-0 text-warn" size={17} />
        <Link to={data.hotkeyFailed ? "/settings#desktop-hotkey" : "/settings#desktop-startup"} className="underline underline-offset-4">
          {t("settings.desktopWarning")}
        </Link>
        <button type="button" onClick={() => dismiss(data)} aria-label={t("common.close")} className="grid size-8 shrink-0 place-items-center rounded-full text-ink-3 hover:text-ink">
          <X size={15} />
        </button>
      </div>
    );
  }
  return (
    <div className="glass-strong fixed right-7 bottom-7 z-[80] flex max-w-[min(430px,90vw)] items-center gap-3 rounded-[20px] p-3 pl-4 text-[13px] text-ink shadow-float"
      role={failed ? "alert" : "status"}>
      {failed ? (
        <>
          <AlertTriangle className="shrink-0 text-bad" size={17} />
          <span>{t("settings.saveFailed")}</span>
          <button type="button" onClick={settingsWriter.retry} disabled={saving} className="shrink-0 rounded-full bg-capsule px-3 py-2 text-on-ink disabled:opacity-50">
            {t("pageStatus.retry")}
          </button>
          <button type="button" onClick={settingsWriter.dismiss} aria-label={t("common.close")} className="grid size-8 shrink-0 place-items-center rounded-full text-ink-3 hover:text-ink">
            <X size={15} />
          </button>
        </>
      ) : t("settings.saving")}
    </div>
  );
}
