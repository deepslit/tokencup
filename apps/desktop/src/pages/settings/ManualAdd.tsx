import { useTranslation } from "react-i18next";
import { ProviderForm } from "@/components/providers/ProviderForm";

/**
 * Settings → 高级 · 手动添加 (0.10.0, ACCOUNTS.md §5): an API key / coding plan nothing on this machine
 * reveals. Official logins are never typed in; they are detected. The key goes to the OS keychain and is
 * cleared from the form after save, never read back.
 */
export function ManualAdd({ onDone }: { onDone: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="mt-2">
      <p className="mb-1 text-[12px] leading-relaxed text-ink-3">{t("quotas.addAccountDesc")}</p>
      {/* a new key has no quota or usage yet: it shows among the occasional accounts on 订阅 */}
      <ProviderForm onDone={onDone} />
    </div>
  );
}
