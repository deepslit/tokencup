import type { Harness, ProviderConfig, ProviderInput } from "@tokencup/contract";
import { KeyRound, X } from "lucide-react";
import { useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { useTranslation } from "react-i18next";
import { TextField } from "@/components/ui/form";
import { Segmented } from "@/components/ui/Segmented";
import { isProviderUrl, sameProviderOrigin } from "@/lib/providerInput";
import { saveManualProvider } from "@/data/queries";
import { detectKind, kindInfo } from "@/lib/accounts";
import { harnessMeta } from "@/lib/harness";
import { OFFICIAL_APPS } from "@/lib/switching";

/* ───────────────────── 3. add / edit ───────────────────── */

/** which harness uses this key: attribution only, nothing is written to its config (0.10.0) */
const FORM_APPS: Array<Harness | "none"> = [...OFFICIAL_APPS, "none"];

/**
 * Add / edit a manual provider. The key goes straight to `saveProvider` (→ OS
 * keychain) and is dropped from state right after; it is never read back.
 */
export function ProviderForm({ initial, app: app0 = null, onDone, onSaved }: { initial?: ProviderConfig; app?: Harness | null; onDone: () => void; onSaved?: () => void }) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? "");
  const [url, setUrl] = useState(initial?.baseUrl ?? "");
  const secret = useRef<HTMLInputElement>(null);
  const pending = useRef(false);
  const [saving, setSaving] = useState(false);
  const [hasInput, setHasInput] = useState(false);
  const [problem, setProblem] = useState<"failed" | "misplaced" | "noKeyStore" | null>(null);
  useLayoutEffect(() => {
    const field = secret.current;
    return () => {
      // A hidden React Activity keeps its DOM. Do not keep a draft key there.
      if (field) field.value = "";
      setHasInput(false);
    };
  }, []);
  const [app, setApp] = useState<Harness | "none">(initial ? (initial.app ?? "none") : (app0 ?? "claude"));
  const info = kindInfo(detectKind(url));
  const validUrl = isProviderUrl(url);
  const keepKey = !!initial?.hasKey && sameProviderOrigin(initial.baseUrl, url);
  const newOrigin = !!initial?.hasKey && validUrl && !keepKey;
  const valid = name.trim() && validUrl && (keepKey || hasInput);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!valid || pending.current) return;
    const key = secret.current?.value.trim() ?? "";
    if (!key && !keepKey) return;
    if (secret.current) secret.current.value = "";
    setHasInput(false);
    if (key && (name.includes(key) || url.includes(key))) {
      setProblem("misplaced");
      return;
    }
    setProblem(null);
    pending.current = true;
    setSaving(true);
    const input: ProviderInput = {
      id: initial?.id ?? null,
      name: name.trim(),
      baseUrl: url.trim(),
      // null on edit = keep the stored key
      apiKey: key || null,
      app: app === "none" ? null : app,
      // models were only for switching (removed in 0.10.0); keep what an edited entry had
      model: initial?.model ?? null,
      fastModel: initial?.fastModel ?? null,
    };
    void saveManualProvider(input).then(
      () => { onSaved?.(); onDone(); },
      // The backend names a missing or locked Linux Secret Service (quota NO_SECRET_SERVICE).
      (error: unknown) => setProblem(String(error).includes("Secret Service") ? "noKeyStore" : "failed"),
    ).finally(() => {
      pending.current = false;
      setSaving(false);
    });
  };
  return (
    <form autoComplete="off" aria-busy={saving} onSubmit={submit} className="sunken my-2 flex flex-col gap-2.5 rounded-[18px] p-3.5">
      <div className="flex items-center justify-between">
        <span className="text-[13px] text-ink">{initial ? t("providers.editTitle") : t("providers.addTitle")}</span>
        <button type="button" disabled={saving} onClick={onDone} className="grid size-7 place-items-center rounded-full text-ink-3 hover:text-ink" aria-label={t("common.cancel")}>
          <X size={14} />
        </button>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-[12px] text-ink-3">{t("providers.harness")}</span>
        <Segmented<Harness | "none">
          label={t("providers.harness")}
          size="sm"
          value={app}
          onChange={(v) => !pending.current && setApp(v)}
          options={FORM_APPS.map((a) => ({ value: a, label: a === "none" ? t("providers.quotaOnly") : harnessMeta(a).short }))}
        />
      </div>
      <TextField disabled={saving} aria-label={t("providers.name")} placeholder={t("providers.name")} value={name} onChange={(e) => setName(e.target.value)} autoFocus />
      <TextField disabled={saving} aria-label={t("providers.address")} aria-invalid={!!url && !validUrl} placeholder="https://api.kimi.com/coding/" value={url} onChange={(e) => setUrl(e.target.value)} spellCheck={false} />
      <TextField
        ref={secret}
        disabled={saving}
        aria-label={t("providers.key")}
        icon={<KeyRound size={13} />}
        type="password"
        autoComplete="off"
        spellCheck={false}
        placeholder={keepKey ? t("providers.keyKept") : t("providers.key")}
        onChange={(e) => { setHasInput(!!e.target.value.trim()); setProblem(null); }}
      />
      <div className="text-[12px] text-ink-3">
        {!url.trim() ? t("providers.urlHint") : !validUrl ? <span className="text-bad">{t("providers.invalidAddress")}</span> :
          info ? t("providers.detected", { plan: info.plan }) : t("providers.unknownUrl")}
      </div>
      {newOrigin && <p role="status" className="text-[12px] text-ink-2">{t("providers.newOrigin")}</p>}
      {problem && <div role="alert" className="text-[12px] text-bad">{t(problem === "misplaced" ? "providers.misplaced" : problem === "noKeyStore" ? "providers.noKeyStore" : "providers.saveFailed")}</div>}
      <div className="flex justify-end gap-2">
        <button type="button" disabled={saving} onClick={onDone} className="h-8 rounded-full px-3.5 text-[12.5px] text-ink-2 hover:text-ink">
          {t("common.cancel")}
        </button>
        <button type="submit" disabled={!valid || saving} className="h-8 rounded-full bg-capsule px-4 text-[12.5px] text-on-ink disabled:opacity-50">
          {t(saving ? "settings.saving" : "common.save")}
        </button>
      </div>
    </form>
  );
}
