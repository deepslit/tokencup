import { useLayoutEffect, useRef, type CSSProperties, type ReactNode } from "react";
import { cn } from "@/lib/cn";

type Name = { label: string; labelledBy?: never } | { label?: never; labelledBy: string };

/** The browser owns Tab containment, background inertness and focus restoration.
 * Mount only while open. Use data-initial-focus on a heading or input to start there. */
export function Modal({
  label, labelledBy, describedBy, children, className, style, onClose, backdrop = true,
}: Name & {
  describedBy?: string;
  children: ReactNode;
  className?: string;
  style?: CSSProperties;
  onClose: () => void;
  backdrop?: boolean;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = ref.current!;
    const focus = dialog.querySelector<HTMLElement>("[data-initial-focus]");
    focus?.setAttribute("autofocus", "");
    dialog.showModal();
    focus?.focus({ preventScroll: true });
    return () => dialog.close();
  }, []);
  return (
    <dialog
      ref={ref}
      aria-modal="true"
      aria-label={label}
      aria-labelledby={labelledBy}
      aria-describedby={describedBy}
      className={cn("tc-modal m-auto max-h-[calc(100dvh-40px)] max-w-[calc(100vw-40px)] overflow-hidden rounded-[26px] border border-hairline bg-[var(--widget-bg)] p-0 text-ink shadow-float backdrop:bg-[#10131c]/45", className)}
      style={style}
      onCancel={(e) => { e.preventDefault(); onClose(); }}
      onKeyDown={(e) => {
        if (e.key !== "Tab" || e.defaultPrevented || e.nativeEvent.isComposing) return;
        // Keep Tab in the app even in hosts which move it to the browser chrome
        // after the last item in a modal dialog.
        const items = Array.from(e.currentTarget.querySelectorAll<HTMLElement>(
          'button, a[href], input, textarea, select, [tabindex], [contenteditable="true"]',
        )).filter((el) => el.tabIndex >= 0 && !el.matches(":disabled") && !el.closest("[inert]") && el.getClientRects().length);
        const first = items[0];
        const last = items.at(-1);
        if (first && last && (e.shiftKey ? e.target === first : e.target === last)) {
          e.preventDefault();
          (e.shiftKey ? last : first).focus();
        }
      }}
      onClick={(e) => { if (backdrop && e.target === e.currentTarget) onClose(); }}
    >
      {children}
    </dialog>
  );
}
