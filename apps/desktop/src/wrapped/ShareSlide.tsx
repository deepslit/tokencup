import type { YearWrapped } from "@tokencup/contract";
import { RotateCcw, Trash2 } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ConfirmAction } from "@/components/ui/ConfirmAction";
import { ExportControls, useCardExport } from "./ShareSheet";
import { posterSpec } from "./slides";
import { useYearRing } from "./story";
import { In, Kicker } from "./ui";

/** The finale: the year poster (tokens, value, 4 tiles, persona badge), save as 9:16 or 1:1, watch again, delete the data. */
export function ShareSlide({ w, redact, setRedact, onAgain, onDelete, deleting, failed }: { w: YearWrapped; redact: boolean; setRedact: (v: boolean) => void; onAgain: () => void; onDelete: () => void; deleting: boolean; failed: boolean }) {
  const { t } = useTranslation();
  const [confirm, setConfirm] = useState(false);
  const ring = useYearRing(w.year);
  const card = useMemo(() => ({ kind: "poster" as const, spec: posterSpec(w, redact, t, ring) }), [w, redact, t, ring]);

  const png = useCardExport(card, w.year, "persona");

  return (
    <div className="grid w-full items-center gap-10 md:grid-cols-[auto_1fr]">
      <In className="mx-auto">
        <canvas ref={png.ref} aria-label={t("wrapped.v2.sheetTitle")} className="max-w-full rounded-[24px] shadow-float"
          style={{ aspectRatio: png.aspectRatio, height: png.format === "story" ? "min(62vh, 68vw, 600px)" : "min(48vh, 44vw, 440px)" }} />
      </In>
      <div className="flex max-w-[380px] flex-col gap-5">
        <In i={1}>
          <Kicker>{t("wrapped.share.kicker")}</Kicker>
          <div className="mt-2 font-display text-[30px] leading-tight font-light">{w.personaV2 ? t("wrapped.v2.persona.poster") : t("wrapped.v2.poster.finale", { year: w.year })}</div>
          {!w.personaV2 && <p className="mt-2 text-[13px] leading-relaxed text-white/60">{t("wrapped.v2.poster.finaleSub")}</p>}
        </In>
        <In i={2} className="flex flex-col gap-4">
          <ExportControls png={png} redact={redact} setRedact={setRedact} disabled={deleting} />
          <button type="button" disabled={png.busy || deleting} onClick={onAgain} className="inline-flex h-10 items-center justify-center gap-2 rounded-full bg-white/10 text-[13.5px] ring-1 ring-white/15 hover:bg-white/15">
            <RotateCcw size={14} /> {t("wrapped.share.again")}
          </button>
        </In>
        <In i={4} className="border-t border-white/10 pt-4">
          <button type="button" disabled={png.busy || deleting} onClick={() => setConfirm(true)} className="inline-flex items-center gap-1.5 text-[12.5px] text-white/80 hover:text-[#ffb3b3]">
            <Trash2 size={13} /> {t("wrapped.share.delete")}
          </button>
          {failed && <p role="alert" className="mt-2 text-[13px] text-[#ffb3b3]">{t("wrapped.share.deleteFailed")}</p>}
          {confirm && (
            <ConfirmAction title={t("wrapped.share.delete")} confirm={t("wrapped.share.delete")}
              onCancel={() => setConfirm(false)} onConfirm={() => { setConfirm(false); onDelete(); }}>
              {t("wrapped.share.deleteConfirm")}
            </ConfirmAction>
          )}
        </In>
      </div>
    </div>
  );
}
