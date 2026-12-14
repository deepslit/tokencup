import type { AppSettings, Harness, ManualPrice, ManualPriceInput, PriceStatus, UnlistedModel } from "@tokencup/contract";
import { Pencil, Plus, RefreshCw, Trash2 } from "lucide-react";
import { useState, type FormEvent } from "react";
import { useTranslation } from "react-i18next";
import { usePageShown } from "@/components/layout/KeptPages";
import { BillingModel } from "@/components/ui/BillingModel";
import { ConfirmAction } from "@/components/ui/ConfirmAction";
import { Modal } from "@/components/ui/Modal";
import { Card, CardHeader } from "@/components/ui/Card";
import { Field, TextField, Toggle } from "@/components/ui/form";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { usePriceStatus, usePriceActions, useSettingsStatus } from "@/data/queries";
import { cn } from "@/lib/cn";
import { int, relative } from "@/lib/format";
import { splitModelTier, tierLabels, type ServiceTier } from "@/lib/modelTier";
import { parsePrice, validPriceModel } from "@/lib/price";

type P = { s: AppSettings; update: (p: Partial<AppSettings>) => void; index: number };
/** The model whose price is being typed: `harness` null = every harness; `price` when one is already set. */
type Draft = { model: string; harness: Harness | null; price: ManualPriceInput | null };

/**
 * Settings → 价格表 (0.29.0, docs/design/PRICES.md): where prices come from and how fresh they are, the models the
 * table doesn't have yet, and prices the user typed. The status is read when the page is opened, never polled; an older
 * backend has no status and the section is hidden.
 */
export function PriceSettings({ s, update, index }: P) {
  const { t } = useTranslation();
  const status = useSettingsStatus();
  const { data } = usePriceStatus(usePageShown());
  const action = usePriceActions();
  const [removing, setRemoving] = useState<ManualPrice | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  if (!data) return null;
  const online = s.pricesOnline !== false;
  return (
    <Card index={index} id="prices">
      <CardHeader title={t("prices.title")} />
      <p className="-mt-1 mb-2 text-[12px] leading-relaxed text-ink-3">{t("prices.desc")}</p>
      <Field label={<Updated st={data} />} desc={<Problem st={data} online={online} failed={action.failed} />}>
        <button
          type="button"
          disabled={!online || status.saving || action.busy}
          onClick={() => action.apply({ kind: "refresh" })}
          className="inline-flex h-8 items-center gap-1.5 rounded-full bg-capsule px-3.5 text-[12.5px] text-on-ink shadow-pill active:scale-[0.97] disabled:opacity-40"
        >
          <RefreshCw size={13} className={action.refreshing ? "ccp-spin" : ""} /> {t(action.refreshing ? "prices.updating" : "prices.updateNow")}
        </button>
      </Field>
      <Field label={t("prices.online")} desc={t("prices.onlineDesc")}>
        <Toggle disabled={action.busy} checked={online} onChange={(v) => update({ pricesOnline: v })} label={t("prices.online")} />
      </Field>

      {data.unlisted.length > 0 && (
        <div className="border-b border-hairline-2 py-3.5">
          <div className="text-[13.5px] text-ink">{t("prices.unlisted")}</div>
          <p className="mt-0.5 text-[12px] leading-relaxed text-ink-3">{t("prices.unlistedDesc")}</p>
          <ul className="mt-1.5 flex flex-col">
            {data.unlisted.map((u) => (
              <UnlistedRow key={`${u.harness}:${u.model}`} u={u} disabled={action.busy} onPrice={() => setDraft({ model: u.model, harness: null, price: null })} />
            ))}
          </ul>
        </div>
      )}

      <div className="pt-3.5">
        <div className="flex items-center justify-between gap-3">
          <div className="text-[13.5px] text-ink">{t("prices.manual")}</div>
          {!draft && (
            <button type="button" disabled={action.busy} onClick={() => setDraft({ model: "", harness: null, price: null })} className="inline-flex h-8 items-center gap-1.5 rounded-full px-3 text-[12.5px] text-ink-2 hover:bg-[var(--hairline-2)] hover:text-ink">
              <Plus size={13} /> {t("prices.add")}
            </button>
          )}
        </div>
        <p className="mt-0.5 text-[12px] leading-relaxed text-ink-3">{t("prices.manualDesc")}</p>
        {data.manual.length > 0 && (
          <ul className="mt-1.5 flex flex-col">
            {data.manual.map((m) => (
              <ManualRow key={`${m.harness ?? ""}:${m.model}`} m={m} disabled={action.busy} onRemove={() => setRemoving(m)} onEdit={() => setDraft({ model: m.model, harness: m.harness ?? null, price: m })} />
            ))}
          </ul>
        )}
        {/* keyed, so picking another model starts from that model's values */}
        {draft && <Editor key={`${draft.harness ?? ""}:${draft.model}`} draft={draft} manual={data.manual} action={action} onDone={() => setDraft(null)} />}
        {removing && (
          <ConfirmAction title={t("prices.removeModel", { model: removing.model })} confirm={t("prices.remove")}
            onCancel={() => setRemoving(null)} onConfirm={() => {
              setRemoving(null);
              action.apply({ kind: "manual", model: removing.model, harness: removing.harness ?? null, price: null });
            }}>
            {t("prices.removeHint")}
          </ConfirmAction>
        )}
      </div>
    </Card>
  );
}

/** "2 小时前更新 · models.dev" */
function Updated({ st }: { st: PriceStatus }) {
  const { t } = useTranslation();
  const src = st.source && t(`prices.source.${st.source}`);
  if (!st.updatedMs) return <>{src ?? t("prices.source.bundled")}</>;
  return <span className="num">{[t("prices.updated", { time: relative(st.updatedMs) }), src].filter(Boolean).join(" · ")}</span>;
}

/** Why the last update didn't work; nothing when it did. Off is the user's choice, so it isn't drawn as a fault. */
function Problem({ st, online, failed }: { st: PriceStatus; online: boolean; failed: boolean }) {
  const { t } = useTranslation();
  if (!online || st.lastError === "disabled") return <>{t("prices.error.disabled")}</>;
  if (st.lastError)
    return (
      <span className="text-warn">
        {t(`prices.error.${st.lastError}`)}
        {st.lastAttemptMs ? ` · ${t("prices.attempted", { time: relative(st.lastAttemptMs) })}` : ""}
      </span>
    );
  return failed ? <span className="text-warn">{t("prices.failed")}</span> : null;
}

const rowBtn = "inline-flex h-7 shrink-0 items-center gap-1 rounded-full px-2.5 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink disabled:opacity-40";

function UnlistedRow({ u, disabled, onPrice }: { u: UnlistedModel; disabled: boolean; onPrice: () => void }) {
  const { t } = useTranslation();
  return (
    <li className="flex items-center gap-3 border-b border-hairline-2 py-2 last:border-0">
      <HarnessLogo harness={u.harness} size={22} />
      <div className="min-w-0 flex-1">
        <BillingModel full model={u.model} className="max-w-full text-[13px] text-ink" />
        <div className="num text-[11.5px] leading-[1.5] text-ink-3">
          {[t("prices.requests", { n: int(u.requests) }), t("prices.firstSeen", { time: relative(u.firstSeenMs) }), u.priceFrom ? t("prices.basedOn", { model: u.priceFrom }) : t("prices.none")].join(" · ")}
        </div>
      </div>
      <button type="button" disabled={disabled} onClick={onPrice} className={rowBtn}>
        <Pencil size={12} /> {t("prices.setPrice")}
      </button>
    </li>
  );
}

function ManualRow({ m, disabled, onEdit, onRemove }: { m: ManualPrice; disabled: boolean; onEdit: () => void; onRemove: () => void }) {
  const { t } = useTranslation();
  const parts = [
    `${t("prices.input")} $${m.inputPerM}`,
    `${t("prices.output")} $${m.outputPerM}`,
    m.cacheReadPerM != null && `${t("prices.cacheRead")} $${m.cacheReadPerM}`,
    m.cacheWritePerM != null && `${t("prices.cacheWrite")} $${m.cacheWritePerM}`,
  ].filter(Boolean);
  return (
    <li className="flex items-center gap-1 border-b border-hairline-2 py-2 last:border-0">
      {m.harness && <HarnessLogo harness={m.harness} size={22} />}
      <div className="min-w-0 flex-1">
        <BillingModel full model={m.model} className="max-w-full text-[13px] text-ink" />
        <div className="num text-[11.5px] leading-[1.5] text-ink-3">{parts.join(" · ")}</div>
      </div>
      <button type="button" disabled={disabled} onClick={onEdit} className={rowBtn}>
        <Pencil size={12} /> {t("prices.edit")}
      </button>
      <button type="button" disabled={disabled} onClick={onRemove} className={rowBtn} title={t("prices.removeHint")}>
        <Trash2 size={12} /> {t("prices.remove")}
      </button>
    </li>
  );
}

const FIELDS = ["input", "output", "cacheRead", "cacheWrite"] as const;

/** Four prices, USD per 1M tokens. Input and output are required; the backend counts an empty cache price as 0. */
function Editor({ draft, manual, action, onDone }: {
  draft: Draft;
  manual: ManualPrice[];
  action: ReturnType<typeof usePriceActions>;
  onDone: () => void;
}) {
  const { t } = useTranslation();
  const p = draft.price;
  const [failed, setFailed] = useState(false);
  const [input, setInput] = useState(draft.model);
  const [tier, setTier] = useState<ServiceTier | "">("");
  const selected = splitModelTier(input.trim());
  const model = input.trim() + (tier && !selected.tier ? ` [${tierLabels[tier]}]` : "");
  const invalidModel = !!input.trim() && !validPriceModel(model);
  const duplicate = !draft.price && manual.some((m) =>
    (m.harness ?? null) === draft.harness && m.model.trim().toLowerCase() === model.toLowerCase());
  const [text, setText] = useState(() => ({ input: str(p?.inputPerM), output: str(p?.outputPerM), cacheRead: str(p?.cacheReadPerM), cacheWrite: str(p?.cacheWritePerM) }));
  const v = { input: parsePrice(text.input), output: parsePrice(text.output), cacheRead: parsePrice(text.cacheRead), cacheWrite: parsePrice(text.cacheWrite) };
  const bad = FIELDS.some((f) => v[f] === undefined);
  const ok = !bad && !invalidModel && !duplicate && v.input != null && v.output != null && !!input.trim();
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!ok || action.busy) return;
    setFailed(false);
    action.apply(
      { kind: "manual", model, harness: draft.harness, price: { inputPerM: v.input!, outputPerM: v.output!, cacheReadPerM: v.cacheRead ?? undefined, cacheWritePerM: v.cacheWrite ?? undefined } },
      onDone, () => setFailed(true),
    );
  };
  const problem = invalidModel ? t("prices.invalidModel") : duplicate ? t("prices.duplicate") : bad ? t("prices.invalid") : failed ? t("prices.saveFailed") : "";
  const title = t(p ? "prices.editTitle" : "prices.setPrice");
  return (
    <Modal label={title} onClose={() => !action.busy && onDone()} backdrop={false} className="w-[570px] overflow-y-auto p-6">
      <form onSubmit={submit} aria-busy={action.busy} className="flex flex-col gap-3">
        <h2 className="font-display text-[17px] font-semibold text-ink">{title}</h2>
        {draft.model ? (
          <BillingModel full model={draft.model} className="max-w-full text-[13px] font-medium text-ink" />
        ) : (
          <div className="flex min-w-0 gap-2">
            <TextField data-initial-focus disabled={action.busy} aria-invalid={invalidModel || duplicate} className="min-w-0 flex-1" value={input} onChange={(e) => { setInput(e.target.value); setFailed(false); }} placeholder={t("prices.modelPlaceholder")} aria-label={t("prices.model")} spellCheck={false} />
            {!selected.tier && (
              <select aria-label={t("tier.title")} value={tier} onChange={(e) => setTier(e.target.value as ServiceTier | "")} disabled={action.busy}
                className="sunken max-w-[40%] rounded-xl px-3 text-[13px] text-ink">
                <option value="">{t("prices.baseRate")}</option>
                {(["standard", "fast", "ultrafast", "flex"] as const).map((key) => <option key={key} value={key}>{tierLabels[key]}</option>)}
              </select>
            )}
          </div>
        )}
        {(selected.tier || tier) && <p className="text-[12px] leading-relaxed text-ink-2">{t("prices.tierNote", { model })}</p>}
        <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
          {FIELDS.map((f) => (
            <div key={f} className="min-w-0">
              <div className="mb-1 pl-1 text-[11.5px] text-ink-3">{t(`prices.${f}`)}</div>
              <TextField
                icon="$"
                inputMode="decimal"
                data-initial-focus={f === "input" && draft.model ? "" : undefined}
                disabled={action.busy}
                value={text[f]}
                placeholder={f === "input" || f === "output" ? "" : t("prices.optional")}
                aria-label={t(`prices.${f}`)}
                aria-invalid={v[f] === undefined}
                className={v[f] === undefined ? "ring-1 ring-[var(--bad)]" : undefined}
                onChange={(e) => { setText({ ...text, [f]: e.target.value }); setFailed(false); }}
              />
            </div>
          ))}
        </div>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span role="status" className={cn("text-[12px]", problem ? "text-bad" : "text-ink-3")}>{problem || t("prices.unit")}</span>
          <div className="flex gap-1.5">
            <button type="button" disabled={action.busy} onClick={onDone} className="h-8 rounded-full px-3 text-[12.5px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
              {t("prices.cancel")}
            </button>
            <button type="submit" disabled={!ok || action.busy} className="h-8 rounded-full bg-capsule px-4 text-[12.5px] text-on-ink shadow-pill active:scale-[0.97] disabled:opacity-40">
              {t(action.busy ? "settings.saving" : "prices.save")}
            </button>
          </div>
        </div>
      </form>
    </Modal>
  );
}

const str = (v: number | null | undefined) => (v == null ? "" : String(v));
