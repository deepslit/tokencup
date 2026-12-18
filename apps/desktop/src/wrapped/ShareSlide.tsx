import type { YearWrapped } from "@tokencup/contract";
import { RotateCcw, Trash2 } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ConfirmAction } from "@/components/ui/ConfirmAction";
import { ExportControls, useCardExport } from "./ShareSheet";
import { posterSpec } from "./slides";
import { useReducedMotion } from "@/lib/motionPref";
import { In, Kicker } from "./ui";

/** The tilt is preview-only. The PNG always uses a flat, full resolution canvas. */
export function ShareSlide({
  w,
  figure,
  ring,
  redact,
  setRedact,
  onAgain,
  onDelete,
  deleting,
  failed,
}: {
  w: YearWrapped;
  figure?: HTMLImageElement;
  ring?: number[] | null;
  redact: boolean;
  setRedact: (v: boolean) => void;
  onAgain: () => void;
  onDelete: () => void;
  deleting: boolean;
  failed: boolean;
}) {
  const { t } = useTranslation();
  const [confirm, setConfirm] = useState(false);
  const reduced = useReducedMotion();
  const card = useMemo(() => ({ kind: "poster" as const, spec: posterSpec(w, redact, t, ring, figure) }), [w, redact, t, ring, figure]);

  const png = useCardExport(card, w.year, "persona");


  return (
    <div className="mx-auto grid w-full max-w-[910px] items-center justify-center gap-9 md:grid-cols-[minmax(0,1.2fr)_minmax(264px,1fr)]">
      <In className="mx-auto">
        <div
          className="wb-foil"
          onPointerMove={(e) => {
            if (reduced || e.pointerType !== "mouse") return;
            const el = e.currentTarget;
            const box = el.getBoundingClientRect();
            const x = (e.clientX - box.left) / box.width;
            const y = (e.clientY - box.top) / box.height;
            el.style.setProperty("--tilt", "rotateX(" + (0.5 - y) * 9 + "deg) rotateY(" + (x - 0.5) * 10 + "deg)");
            el.style.setProperty("--shine", 100 * x + "% " + 100 * y + "%");
          }}
          onPointerLeave={(e) => e.currentTarget.style.removeProperty("--tilt")}
        >
          <canvas
            ref={png.ref}
            aria-label={[card.spec.title, card.spec.line, card.spec.number + card.spec.suffix + " " + card.spec.unit, card.spec.memento?.text]
              .filter(Boolean)
              .join(" · ")}
            style={{
              aspectRatio: png.aspectRatio,
              width: png.format === "story" ? "min(calc((100vh - 164px)*.5625), 69vw, 450px)" : "min(calc(100vh - 164px), 43vw, 490px)",
            }}
          />
        </div>
      </In>
      <div className="flex max-w-[380px] flex-col gap-5">
        <In i={1}>
          <Kicker>{t("wrapped.share.kicker")}</Kicker>
          <div className="mt-2 font-display text-[clamp(30px,4vw,54px)] leading-tight font-semibold">{card.spec.title}</div>
          <p className="mt-3 text-[16px] leading-relaxed text-white/80">{card.spec.line}</p>
        </In>
        <In i={2} className="flex flex-col gap-4">
          <ExportControls canRedact={card.spec.canCompare} png={png} redact={redact} setRedact={setRedact} disabled={deleting} />
          <button
            type="button"
            disabled={png.busy || deleting}
            onClick={onAgain}
            className="inline-flex h-10 items-center justify-center gap-2 rounded-full bg-white/10 text-[13.5px] ring-1 ring-white/15 hover:bg-white/15"
          >
            <RotateCcw size={14} /> {t("wrapped.share.again")}
          </button>
        </In>
        <In i={4} className="border-t border-white/10 pt-4">
          <button
            type="button"
            disabled={png.busy || deleting}
            onClick={() => setConfirm(true)}
            className="inline-flex items-center gap-1.5 text-[12.5px] text-white/80 hover:text-[#ffb3b3]"
          >
            <Trash2 size={13} /> {t("wrapped.share.delete")}
          </button>
          {failed && (
            <p role="alert" className="mt-2 text-[13px] text-[#ffb3b3]">
              {t("wrapped.share.deleteFailed")}
            </p>
          )}
          {confirm && (
            <ConfirmAction
              title={t("wrapped.share.delete")}
              confirm={t("wrapped.share.delete")}
              onCancel={() => setConfirm(false)}
              onConfirm={() => {
                setConfirm(false);
                onDelete();
              }}
            >
              {t("wrapped.share.deleteConfirm")}
            </ConfirmAction>
          )}
        </In>
      </div>
    </div>
  );
}
