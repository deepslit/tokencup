import { useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { TextField } from "@/components/ui/form";
import { cn } from "@/lib/cn";
import { parseMonthlyUsd } from "@/lib/plans";

/** Text and money are drafts until blur or Enter. The saved value stays authoritative after a rollback. */
export function EditField({ value, label, onCommit, money = false, allowEmpty = false, suffix, className, plain = false, placeholder }: {
  value: string;
  label: string;
  onCommit: (v: string) => void;
  money?: boolean;
  allowEmpty?: boolean;
  suffix?: string;
  className?: string;
  plain?: boolean;
  placeholder?: string;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState<string | null>(null);
  const [invalid, setInvalid] = useState(false);
  const cancel = useRef(false);
  const errorId = useId();

  const input = {
    "aria-label": label,
    "aria-describedby": invalid ? errorId : undefined,
    "aria-invalid": invalid || undefined,
    placeholder,
    value: draft ?? value,
    onFocus: () => { cancel.current = false; setInvalid(false); },
    onChange: (e: React.ChangeEvent<HTMLInputElement>) => { setDraft(e.target.value); setInvalid(false); },
    onKeyDown: (e: React.KeyboardEvent<HTMLInputElement>) => {
      if (e.nativeEvent.isComposing || (e.key !== "Enter" && e.key !== "Escape")) return;
      e.preventDefault();
      e.stopPropagation();
      cancel.current = e.key === "Escape";
      e.currentTarget.blur();
    },
    onBlur: () => {
      setDraft(null);
      if (cancel.current || draft === null) return;
      const next = draft.trim();
      if (next === value) return;
      if (!next && allowEmpty) return onCommit("");
      if (!next || (money && parseMonthlyUsd(next) == null)) {
        setInvalid(true);
        return;
      }
      onCommit(next);
    },
  };
  return (
    <div className={cn("min-w-0", className)}>
      {plain ? (
        <input {...input} className="h-8 w-full min-w-0 rounded-lg bg-transparent px-1 text-[13.5px] font-medium text-ink focus:bg-surface-strong" />
      ) : (
        <TextField {...input} inputMode={money ? "decimal" : "text"} icon={money ? "$" : undefined} suffix={suffix} className="w-full !bg-surface-strong" />
      )}
      {invalid && (
        <div id={errorId} role="alert" className="mt-1.5 max-w-48 text-[12px] leading-snug text-bad">
          {t(money ? "settings.priceInvalid" : "settings.labelInvalid")}
        </div>
      )}
    </div>
  );
}
