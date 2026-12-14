import { useId, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Modal } from "./Modal";

/** Keep the safe choice focused, including when opened by pressing Enter on a switch. */
export function ConfirmAction({ title, children, confirm, onCancel, onConfirm }: {
  title: string;
  children: ReactNode;
  confirm: string;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation();
  const heading = useId();
  const description = useId();
  return (
    <Modal labelledBy={heading} describedBy={description} onClose={onCancel} className="w-[420px] overflow-y-auto p-6">
      <h2 id={heading} className="font-display text-[17px] font-semibold tracking-tight text-ink [overflow-wrap:anywhere]">{title}</h2>
      <div id={description} className="mt-2 text-[13px] leading-relaxed text-ink-2 [overflow-wrap:anywhere]">{children}</div>
      <div className="mt-5 flex flex-wrap justify-end gap-2">
        <button type="button" data-initial-focus onClick={onCancel} className="h-9 rounded-full px-4 text-[13px] text-ink-2 hover:bg-[var(--hairline-2)]">
          {t("common.cancel")}
        </button>
        <button type="button" onClick={onConfirm} className="min-h-9 rounded-full bg-[color-mix(in_oklab,var(--bad)_12%,transparent)] px-4 text-[13px] font-medium text-bad hover:underline">
          {confirm}
        </button>
      </div>
    </Modal>
  );
}
