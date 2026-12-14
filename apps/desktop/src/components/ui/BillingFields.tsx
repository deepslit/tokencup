import { useId, useRef, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { fromDateInput, parseMonthlyUsd, toDateInput } from "@/lib/plans";

/** Keep keyboard edits local. A partially typed date can report an empty
 * value or a temporary year, and must never disable automatic detection. */
function useDraft(value: string, commit: (text: string) => boolean) {
  const [draft, setDraft] = useState<string | null>(null);
  const [invalid, setInvalid] = useState(false);
  const cancel = useRef(false);
  const id = useId();
  return {
    id, invalid,
    input: {
      value: draft ?? value,
      "aria-invalid": invalid || undefined,
      "aria-describedby": invalid ? id : undefined,
      onFocus() { cancel.current = false; setInvalid(false); },
      onChange(e: React.ChangeEvent<HTMLInputElement>) {
        setDraft(e.currentTarget.value);
        setInvalid(false);
      },
      onKeyDown(e: KeyboardEvent<HTMLInputElement>) {
        if (e.nativeEvent.isComposing || (e.key !== "Enter" && e.key !== "Escape")) return;
        e.preventDefault();
        e.stopPropagation();
        cancel.current = e.key === "Escape";
        e.currentTarget.blur();
      },
      onBlur(e: React.FocusEvent<HTMLInputElement>) {
        setDraft(null);
        if (cancel.current) return;
        if (e.currentTarget.validity.badInput) {
          setInvalid(true);
          return;
        }
        if (draft === null || draft === value) return;
        setInvalid(!commit(draft));
      },
    },
  };
}

export function BillingDate({ sinceMs, onSave, className }: {
  sinceMs: number | null;
  onSave: (ms: number | null) => void;
  className: string;
}) {
  const { t } = useTranslation();
  const { id, invalid, input } = useDraft(toDateInput(sinceMs), (value) => {
    const date = fromDateInput(value);
    if (date === null && value !== "") return false;
    onSave(date);
    return true;
  });
  return (
    <span className="flex flex-col gap-1">
      <input type="date" max="9999-12-31" {...input} className={className} />
      {invalid && <span id={id} role="alert" className="max-w-48 text-xs text-bad">{t("settings.dateInvalid")}</span>}
    </span>
  );
}

/** Payback has a full editor and a price-only prompt. Both follow the same
 * validation, reset on failed saves, and persist once on Enter or blur. */
export function MonthlyPrice({ value, label, onSave, prompt = false }: {
  value: number; label: string; onSave: (value: number) => void; prompt?: boolean;
}) {
  const { t } = useTranslation();
  const { id, invalid, input } = useDraft(value ? String(value) : "", (text) => {
    const amount = parseMonthlyUsd(text);
    if (amount == null) return false;
    if (amount !== value) onSave(amount);
    return true;
  });
  return (
    <span className="inline-flex flex-col gap-1">
      <span className={`num inline-flex h-7 items-center rounded-full bg-surface-strong px-2 text-[12px] text-ink shadow-pill ${prompt ? "ring-2 ring-[color-mix(in_oklab,var(--warn)_55%,transparent)]" : ""}`}>
        $
        <input
          {...input}
          inputMode="decimal"
          autoFocus={!prompt && value === 0}
          placeholder="0"
          aria-label={label}
          className="num w-14 bg-transparent px-1 outline-none placeholder:text-ink-4"
        />
        <span className="text-ink-3">{t("settings.perMonth")}</span>
      </span>
      {invalid && <span id={id} role="alert" className="max-w-44 whitespace-normal text-xs text-bad">{t("settings.priceInvalid")}</span>}
    </span>
  );
}
