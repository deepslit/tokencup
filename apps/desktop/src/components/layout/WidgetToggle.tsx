import { PanelTopOpen } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useSettings, useWidgetVisibility } from "@/data/queries";
import { cn } from "@/lib/cn";

/** Visibility commands persist the preference and publish the confirmed state. */
export function WidgetToggle() {
  const { t } = useTranslation();
  const settings = useSettings().data;
  const { busy, setVisible } = useWidgetVisibility();
  const on = settings?.widget.enabled ?? false;

  return (
    <button
      type="button"
      onClick={() => setVisible(!on)}
      disabled={!settings || busy}
      aria-pressed={on}
      aria-busy={busy}
      aria-label={on ? t("nav.widgetHide") : t("nav.widgetShow")}
      title={on ? t("nav.widgetHide") : t("nav.widgetShow")}
      className="tc-navigation-link tc-widget-toggle group relative flex w-full shrink-0 items-center gap-3 text-[13px] font-medium text-white/80 transition-colors hover:bg-white/10 hover:text-white disabled:opacity-60"
    >
      <PanelTopOpen size={18} strokeWidth={1.8} />
      <span className="tc-rail-label">{t("nav.widget")}</span>
      <span aria-hidden className="tc-nav-hint">{on ? t("nav.widgetHide") : t("nav.widgetShow")}</span>
      <span className={cn("tc-widget-status ml-auto flex items-center gap-1.5 text-[11.5px]", on ? "text-[#7fdfba]" : "text-white/65")}>
        <span className="size-1.5 rounded-full bg-current" />
        <span className="tc-rail-label">{on ? t("nav.widgetOn") : t("nav.widgetOff")}</span>
      </span>
    </button>
  );
}
