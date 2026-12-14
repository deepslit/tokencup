import { useLayoutEffect, useRef, useState } from "react";
import { source } from "@/data/source";

/** Publish only a fully drawn preview of the current inputs. In particular,
 * pending fonts must never leave an unredacted frame available to Save. */
export function usePngExport(draw: (canvas: HTMLCanvasElement) => void, suggestedName: string) {
  const ref = useRef<HTMLCanvasElement>(null);
  const rendered = useRef(false);
  const revision = useRef(0);
  const saving = useRef(false);
  const [attempt, setAttempt] = useState(0);
  const [ready, setReady] = useState(false);
  const [saved, setSaved] = useState<string | null>(null);
  const [failed, setFailed] = useState<"draw" | "save" | null>(null);
  const [busy, setBusy] = useState(false);

  useLayoutEffect(() => {
    const canvas = ref.current!;
    revision.current++;
    let current = true;
    rendered.current = false;
    setReady(false);
    setFailed(null);
    setSaved(null);
    // Clear the bitmap before the next paint, including when fonts are slow.
    canvas.width = canvas.height = 1;
    void document.fonts.ready.then(() => {
      if (!current) return;
      draw(canvas);
      if (canvas.width <= 1 || canvas.height <= 1) throw new Error("Empty preview");
      rendered.current = true;
      setReady(true);
    }).catch(() => {
      if (!current) return;
      canvas.width = canvas.height = 1;
      setFailed("draw");
    });
    return () => { current = false; rendered.current = false; };
  }, [draw, attempt]);

  const save = async () => {
    const canvas = ref.current;
    if (!canvas || !rendered.current || saving.current) return;
    const savedRevision = revision.current;
    saving.current = true;
    setBusy(true);
    setSaved(null);
    setFailed(null);
    try {
      const dataUrl = canvas.toDataURL("image/png");
      if (!dataUrl.startsWith("data:image/png;base64,")) throw new Error("Invalid preview");
      const path = await source().savePng({ dataUrl, suggestedName });
      if (path && canvas === ref.current && revision.current === savedRevision) setSaved(path);
    } catch {
      if (canvas === ref.current && revision.current === savedRevision) setFailed("save");
    } finally {
      saving.current = false;
      setBusy(false);
    }
  };
  return { ref, save, busy, ready, saved, failed, retry: () => setAttempt((v) => v + 1) };
}
