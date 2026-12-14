import type { RecapReport } from "@tokencup/contract";
import { Download, X } from "lucide-react";
import { motion } from "motion/react";
import { useCallback, useState } from "react";
import { periodLabel, toDateInput } from "./period";
import { useTranslation } from "react-i18next";
import { Toggle } from "@/components/ui/form";
import { Segmented } from "@/components/ui/Segmented";
import { useSettings } from "@/data/queries";
import { Modal } from "@/components/ui/Modal";
import { usePngExport } from "@/components/ui/usePngExport";
import { spring } from "@/lib/motion";
import { personaText, tokenEquivalenceText } from "@/lib/recapText";
import { drawShareCard, SHARE_SIZE, type ShareFormat } from "./shareCard";

export function ShareDialog({ report, onClose }: { report: RecapReport; onClose: () => void }) {
  const { t, i18n } = useTranslation();
  const festive = report.period === "year";
  const label = periodLabel(report.period, report.range, i18n.language);
  const settings = useSettings();
  const [format, setFormat] = useState<ShareFormat>("story");
  const [redact, setRedact] = useState(settings.data?.redactProjectsInShare ?? true);
  const draw = useCallback((canvas: HTMLCanvasElement) => {
    drawShareCard(canvas, report, {
      format,
      festive,
      redact,
      text: {
        personaTitle: personaText(report.persona, t).title,
        personaDesc: personaText(report.persona, t).description,
        equivalence: tokenEquivalenceText(report, t),
        kicker: festive ? t("recap.card.kickerYear") : t("recap.card.kicker"),
        label,
        apiValue: t("recap.apiValue"),
        noPrice: t("prices.none"),
        activeDays: t("recap.activeDays"),
        streak: t("recap.card.streak"),
        sessions: t("common.sessions"),
        topModel: t("recap.card.topModel"),
        topProject: t("recap.topProject"),
        latestNight: t("recap.latestNight"),
        footer: t("recap.card.footer"),
        incompleteHours: t("overview.incompleteHours"),
        redacted: t("recap.card.redacted"),
      },
    });
  }, [report, format, festive, redact, label, t]);
  const name = `tokencup-recap-${report.period}-${toDateInput(report.range.fromMs)}-${format === "story" ? "9x16" : "1x1"}.png`;
  const { ref, busy, ready, saved, failed, save, retry } = usePngExport(draw, name);

  const { w, h } = SHARE_SIZE[format];
  const ph = format === "story" ? 560 : 420;

  return (
    <Modal label={t("recap.share")} onClose={() => !busy && onClose()} className="overflow-y-auto">
      <motion.div
        className="flex flex-col items-center gap-6 p-5 sm:flex-row sm:items-stretch"
        initial={{ opacity: 0, scale: 0.96, y: 10 }}
        animate={{ opacity: 1, scale: 1, y: 0 }}
        transition={spring.smooth}
        onClick={(e) => e.stopPropagation()}
      >
        <canvas key={`${format}-${redact}`} ref={ref} className="rounded-[22px] shadow-float" style={{ height: `min(${ph}px, 100dvh - 88px, ${format === "story" ? 64 : 41}vw)`, width: "auto", aspectRatio: `${w}/${h}` }} />
        <div className="flex w-[240px] flex-col gap-4">
          <div className="flex items-center justify-between">
            <span className="font-display text-[17px] text-ink">{t("recap.share")}</span>
            <button type="button" disabled={busy} data-initial-focus aria-label={t("recap.close")} onClick={onClose} className="flex size-8 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
              <X size={15} />
            </button>
          </div>
          <fieldset disabled={busy} className="flex flex-col gap-4">
            <Segmented<ShareFormat>
              size="sm"
              value={format}
              onChange={setFormat}
              options={[
                { value: "story", label: "9:16" },
                { value: "square", label: "1:1" },
              ]}
            />
            <label className="flex items-center justify-between gap-3 text-[12.5px] text-ink-2">
              {t("recap.redact")}
              <Toggle checked={redact} onChange={setRedact} label={t("recap.redact")} />
            </label>
          </fieldset>
          <p className="text-[11.5px] leading-relaxed text-ink-3">{t("recap.shareHint")}</p>
          <button type="button" onClick={save} disabled={!ready || busy} className="mt-auto disabled:opacity-50 inline-flex h-10 items-center justify-center gap-1.5 rounded-full bg-capsule text-[13px] text-on-ink shadow-pill active:scale-[0.97]">
            <Download size={14} /> {busy ? t("recap.saving") : t("recap.savePng")}
          </button>
          {failed && <p role="alert" className="text-[12px] text-bad">
            {t(failed === "draw" ? "recap.previewFailed" : "recap.saveFailed")}
            {failed === "draw" && <button type="button" onClick={retry} className="ml-2 underline">{t("pageStatus.retry")}</button>}
          </p>}
          {saved && <div role="status" title={saved} className="truncate text-center text-[11px] text-good">{t("recap.saved", { path: saved })}</div>}
        </div>
      </motion.div>
    </Modal>
  );
}
