import type { ReactNode } from "react";

/** One empty / no-match shape for lists and tables — an icon in a soft disc, a line of ink-3, an optional action. */
export function EmptyState({ icon, text, action }: { icon: ReactNode; text: ReactNode; action?: ReactNode }) {
  return (
    <div className="pl-empty">
      <span className="pl-empty-icon">{icon}</span>
      <span className="text-[13px]">{text}</span>
      {action}
    </div>
  );
}
