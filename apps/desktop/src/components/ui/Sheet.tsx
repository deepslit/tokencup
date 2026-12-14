import { X } from "lucide-react";
import { useId, type ReactNode } from "react";
import { Modal } from "./Modal";

/**
 * Centred dialog over a dimmed page (merge picker, merge suggestions). Esc or a click outside closes it.
 * The body scrolls; header and footer stay. Mounted only while open, so it costs nothing when closed.
 */
export function Sheet({
  open,
  onClose,
  title,
  children,
  footer,
  width = 520,
  label,
}: {
  open: boolean;
  onClose: () => void;
  title: ReactNode;
  children: ReactNode;
  footer?: ReactNode;
  width?: number;
  /** close button's label */
  label: string;
}) {
  const id = useId();
  if (!open) return null;
  return (
    <Modal labelledBy={id} onClose={onClose} style={{ width }}>
      <div className="flex max-h-[min(680px,86dvh)] flex-col">
        <header className="flex shrink-0 items-start gap-3 px-5 pt-4 pb-2">
          <div id={id} className="min-w-0 flex-1 font-display text-[16px] [overflow-wrap:anywhere] font-medium tracking-tight text-ink">{title}</div>
          <button type="button" aria-label={label} title={label} onClick={onClose} className="-mt-0.5 -mr-1.5 flex size-8 shrink-0 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
            <X size={15} />
          </button>
        </header>
        <div data-sheet-body className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 pb-2">{children}</div>
        {footer && <footer className="shrink-0 border-t border-hairline-2 px-5 py-3">{footer}</footer>}
      </div>
    </Modal>
  );
}
