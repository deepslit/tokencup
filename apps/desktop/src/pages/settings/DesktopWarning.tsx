import { useIsMutating, useMutation, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle } from "lucide-react";
import { useTranslation } from "react-i18next";
import { qk, useDesktopStatus, useSettingsStatus } from "@/data/queries";
import { source } from "@/data/source";
import { shortcutLabel } from "@/lib/shortcuts";

const retryKey = ["desktop-settings-retry"];

/** Saved preferences and operating-system registrations can differ. Keep both visible. */
export function DesktopWarning({ kind }: { kind: "hotkey" | "startup" }) {
  const { t } = useTranslation();
  const { data, isFetching } = useDesktopStatus();
  const { saving } = useSettingsStatus();
  const qc = useQueryClient();
  const busy = useIsMutating({ mutationKey: retryKey }) > 0;
  const retry = useMutation({
    mutationKey: retryKey,
    mutationFn: async () => {
      await source().retryDesktopSettings?.();
      await qc.invalidateQueries({ queryKey: qk.desktopStatus });
    },
  });
  if (!data || !(kind === "hotkey" ? data.hotkeyFailed : data.startupFailed)) return null;
  const state = data.activeStartup === null ? "statusUnknown" : data.activeStartup ? "startupOn" : "startupOff";
  return (
    <div id={`desktop-${kind}`} role="alert" className="mt-2 flex items-center gap-2 rounded-2xl bg-accent-soft p-3 text-[12.5px] leading-relaxed text-ink-2">
      <AlertTriangle className="shrink-0 text-warn" size={16} />
      <span className="min-w-0 flex-1">
        {kind === "hotkey"
          ? data.hotkeyUnsupported
            ? t("settings.hotkeyUnsupported")
            : t("settings.hotkeyFailed", { key: data.activeHotkey ? shortcutLabel(data.activeHotkey) : t("settings.noHotkey") })
          : t("settings.startupFailed", { state: t(`settings.${state}`) })}
        {(retry.isError || retry.isSuccess) && <span className="block">{t("settings.retryFailed")}</span>}
      </span>
      {source().retryDesktopSettings && !(kind === "hotkey" && data.hotkeyUnsupported) && (
        <button type="button" disabled={busy || saving || isFetching} className="glass-strong shrink-0 rounded-full px-3 py-1.5 disabled:opacity-50" onClick={() => retry.mutate()}>
          {t("pageStatus.retry")}
        </button>
      )}
    </div>
  );
}
