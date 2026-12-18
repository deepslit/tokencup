import { Download, X } from "lucide-react";
import { useCallback, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Toggle } from "@/components/ui/form";
import { Modal } from "@/components/ui/Modal";
import { usePngExport } from "@/components/ui/usePngExport";
import { cn } from "@/lib/cn";
import { drawPoster } from "./printPoster";
import { drawPageCard, WRAP_SIZE, type PosterSpec, type ShareSpec, type WrapFormat } from "./shareCard";

export type CardOf = { kind: "page"; spec: ShareSpec } | { kind: "poster"; spec: PosterSpec };

export function useCardExport(card: CardOf | null, year: number, id: string) {
  const { t } = useTranslation();
  const [format, setFormat] = useState<WrapFormat>("story");
  const draw = useCallback((canvas: HTMLCanvasElement) => {
    if (!card) throw new Error("Card unavailable");
    const chrome = { format, year, title: t("wrapped.title", { year }), footer: t("wrapped.share.footer") };
    if (card.kind === "poster") drawPoster(canvas, card.spec, chrome);
    else drawPageCard(canvas, card.spec, chrome);
  }, [card, format, year, t]);
  const name = `tokencup-wrapped-${year}-${id}-${format === "story" ? "9x16" : "1x1"}.png`;
  const png = usePngExport(draw, name);
  const { w, h } = WRAP_SIZE[format];
  return { ...png, poster: card?.kind === "poster", setFormat, format, aspectRatio: `${w} / ${h}` };
}

type Export = ReturnType<typeof useCardExport>;
type Redaction = { redact: boolean; setRedact: (v: boolean) => void };

export function ExportControls({ png, redact, setRedact, disabled, canRedact=true }: Redaction & { png: Export; disabled?: boolean; canRedact?: boolean }) {
  const { t } = useTranslation();
  return (
    <>
      <fieldset disabled={png.busy || disabled} className="flex min-w-0 flex-col gap-4">
        <div className="inline-flex self-start rounded-full bg-black/25 p-1 ring-1 ring-white/10">
          {(["story", "square"] as const).map((f) => (
            <button key={f} type="button" aria-pressed={png.format === f} onClick={() => png.setFormat(f)} className={cn("h-8 rounded-full px-4 text-[13px] font-semibold transition", png.format === f ? "bg-white text-[#221a3a]" : "text-white/80 hover:text-white")}>
              {f === "story" ? "9:16" : "1:1"}
            </button>
          ))}
        </div>
        {canRedact && <label className="flex items-center justify-between gap-3 text-[13.5px] text-white/90">
          {t(png.poster ? "wrapped.v2.poster.hide" : "wrapped.v2.redact")}
          <Toggle checked={redact} onChange={setRedact} label={t(png.poster ? "wrapped.v2.poster.hide" : "wrapped.v2.redact")} />
        </label>}
        <button type="button" disabled={!png.ready || png.busy} onClick={() => void png.save()} className="inline-flex h-11 items-center justify-center gap-2 rounded-full bg-white text-[14.5px] font-semibold text-[#221a3a] shadow-lg active:scale-[0.97] disabled:opacity-50">
          <Download size={16} /> {t(png.busy ? "recap.saving" : "wrapped.share.save")}
        </button>
      </fieldset>
      {png.saved && <div role="status" className="truncate text-[12px] text-[#9ff0c8]" title={png.saved}>{t("wrapped.share.saved", { path: png.saved })}</div>}
      {png.failed && <p role="alert" className="text-[12.5px] text-[#ffb3b3]">
        {t(png.failed === "draw" ? "recap.previewFailed" : "recap.saveFailed")}
        {png.failed === "draw" && <button className="ml-2 underline" type="button" onClick={png.retry}>{t("pageStatus.retry")}</button>}
      </p>}
    </>
  );
}

export function ShareSheet({ id, year, build, redact, setRedact, onClose }: Redaction & {
  id: string; year: number; build: (redact: boolean) => CardOf | null; onClose: () => void;
}) {
  const { t } = useTranslation();
  const card = useMemo(() => build(redact), [redact, build]);
  const png = useCardExport(card, year, id);
  return (
    <Modal label={t("wrapped.v2.sheetTitle")} onClose={() => !png.busy && onClose()} className="overflow-y-auto" style={{ background: "#17132a", color: "white" }}>
      <div data-stop className="flex max-w-full flex-col items-center gap-6 p-6 sm:flex-row">
        <canvas ref={png.ref} aria-label={t("wrapped.v2.sheetTitle")} className="max-w-full rounded-[20px] shadow-float"
          style={{ aspectRatio: png.aspectRatio, height: png.format === "story" ? "min(72vh, 52vw, 640px)" : "min(56vh, 42vw, 460px)" }} />
        <div className="flex w-[268px] max-w-full flex-col gap-4">
          <div className="flex items-center justify-between">
            <span className="font-display text-[20px]">{t("wrapped.v2.sheetTitle")}</span>
            <button type="button" data-initial-focus disabled={png.busy} aria-label={t("wrapped.v2.close")} onClick={onClose} className="flex size-8 items-center justify-center rounded-full bg-white/10 hover:bg-white/20">
              <X size={15} />
            </button>
          </div>
          <ExportControls canRedact={card?.kind !== "poster" || card.spec.canCompare} png={png} redact={redact} setRedact={setRedact} />
        </div>
      </div>
    </Modal>
  );
}
