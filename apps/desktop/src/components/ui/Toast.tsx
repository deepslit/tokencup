import { AnimatePresence, motion } from "motion/react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { spring } from "@/lib/motion";

export interface ToastData {
  id: number;
  text: ReactNode;
  duration: number;
  action?: { label: string; run: () => void };
}

/**
 * One toast at a time, gone after `ms` (a single timeout, nothing ticks while it shows).
 * `show` replaces the current one.
 */
export function useToast(ms = 6000) {
  const [toast, setToast] = useState<ToastData | null>(null);
  const nextId = useRef(0);
  const show = useCallback((text: ReactNode, action?: ToastData["action"]) => {
    setToast({ id: ++nextId.current, text, action, duration: ms });
  }, [ms]);
  const dismiss = useCallback(() => setToast(null), []);
  return { toast, show, dismiss };
}

/** Dark capsule at the bottom centre ("已隐藏 X · 撤销"). Portalled: page transitions transform their root. */
export function Toast({ toast, onDismiss }: { toast: ToastData | null; onDismiss: () => void }) {
  const [hover, setHover] = useState<number | null>(null);
  const [focus, setFocus] = useState<number | null>(null);
  const paused = toast?.id === hover || toast?.id === focus;
  useEffect(() => {
    if (!toast || paused) return;
    const timer = window.setTimeout(onDismiss, toast.duration);
    return () => window.clearTimeout(timer);
  }, [toast, paused, onDismiss]);
  return createPortal(
    <div className="pointer-events-none fixed inset-x-0 bottom-6 z-50 flex justify-center">
      <AnimatePresence>
        {toast && (
          <motion.div
            key={toast.id}
            role="status"
            onPointerEnter={(e) => { if (e.pointerType === "mouse") setHover(toast.id); }}
            onPointerLeave={() => setHover(null)}
            onFocus={() => setFocus(toast.id)}
            onBlur={() => setFocus(null)}
            initial={{ opacity: 0, y: 12 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 8 }}
            transition={spring.smooth}
            className={`flex max-w-[94vw] items-center gap-3 rounded-full bg-capsule py-2 pl-4 text-[12.5px] text-on-ink shadow-[var(--shadow-card)] ${toast.action ? "pointer-events-auto pr-2" : "pointer-events-none pr-4"}`}
          >
            <span className="line-clamp-3 min-w-0 max-w-[440px] [overflow-wrap:anywhere]" title={typeof toast.text === "string" ? toast.text : undefined}>{toast.text}</span>
            {toast.action && (
              <button
                type="button"
                onClick={(event) => {
                  event.currentTarget.disabled = true;
                  toast.action!.run();
                  onDismiss();
                }}
                className="shrink-0 rounded-full bg-[color-mix(in_oklab,currentColor_14%,transparent)] px-3 py-1 font-medium hover:bg-[color-mix(in_oklab,currentColor_24%,transparent)]"
              >
                {toast.action.label}
              </button>
            )}
          </motion.div>
        )}
      </AnimatePresence>
    </div>,
    document.body,
  );
}
