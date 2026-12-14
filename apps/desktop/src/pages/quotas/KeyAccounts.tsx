import type { ProviderConfig, QuotaView } from "@tokencup/contract";
import { AlertTriangle, KeyRound, RefreshCw, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ProviderForm } from "@/components/providers/ProviderForm";
import { ConfirmAction } from "@/components/ui/ConfirmAction";
import { Card } from "@/components/ui/Card";
import { Toggle } from "@/components/ui/form";
import { IconButton } from "@/components/ui/misc";
import { VendorMark } from "@/components/ui/VendorMark";
import { useProviderActions, useRefreshQuotas } from "@/data/queries";
import { BALANCE_KINDS, entryApp, kindInfo, usedBy } from "@/lib/accounts";
import { cn } from "@/lib/cn";
import { relative } from "@/lib/format";
import { providerMode } from "@/lib/quotaMode";
import { isOfficialEntry, isOfficialLike } from "@/lib/switching";

/**
 * An account that is only a key so far: provider entries with a key and no quota snapshot yet (no quota
 * API, not synced, or quota off). Entries with the same `accountKey` — one key configured in several
 * harnesses — are one account (PROVIDERS.md, "Information architecture").
 */
export interface KeyAccount {
  id: string;
  vendor: string;
  entries: ProviderConfig[];
}

export function keyAccounts(providers: ProviderConfig[] | undefined, views: QuotaView[] | undefined): KeyAccount[] {
  if (!providers) return [];
  // keys merged into a view (0.25.0 aliases) are that account, not one of their own
  const covered = new Set((views ?? []).flatMap((v) => usedBy(v.snapshot, providers, v.aliases).map((p) => p.id)));
  const by = new Map<string, ProviderConfig[]>();
  for (const p of providers) {
    if (!p.hasKey || isOfficialLike(p) || covered.has(p.id)) continue;
    const k = p.accountKey ?? `id:${p.id}`;
    by.set(k, [...(by.get(k) ?? []), p]);
  }
  return [...by.entries()].map(([id, entries]) => ({ id, vendor: kindInfo(entries[0].kind)?.vendor ?? "other", entries }));
}

/** "用于：Claude Code、Codex" — the harnesses an account's entries are configured in. */
export function usedInText(entries: ProviderConfig[], desktop: string): string[] {
  return [...new Set(entries.map((p) => entryApp(p, desktop)))];
}

/** Small "cc-switch" tag: entries read from cc-switch (a data source, nothing more). */
export function CcSwitchTag() {
  return (
    <span className="pl-badge shrink-0 rounded-full bg-[var(--ring-track)] px-1.5 py-px text-[10.5px] text-ink-3" style={{ ["--badge" as string]: "var(--ink-3)" }}>
      cc-switch
    </span>
  );
}

/**
 * Key actions on an account (subscription card or key-only card): quota on/off, and for a manually added
 * key edit (→ keychain, never read back) and delete. cc-switch entries are read-only here.
 */
export function useKeyActions(entries: ProviderConfig[]) {
  const act = useProviderActions();
  const manuals = entries.filter((p) => p.origin === "manual" && !isOfficialEntry(p));
  const quota = entries.filter((p) => p.quotaSupported && p.hasKey);
  return {
    act,
    manuals,
    refreshIds: quota.filter((p) => p.quotaEnabled).map((p) => p.id),
    quotaOn: quota.some((p) => p.quotaEnabled),
    canToggle: quota.length > 0,
    setQuota: (enabled: boolean) => act.apply({ ids: quota.filter((p) => p.quotaEnabled !== enabled).map((p) => p.id), enabled }),
  };
}

export function KeyButtons({ actions, editing, onEdit }: {
  actions: ReturnType<typeof useKeyActions>;
  editing: string | null;
  onEdit: (id: string) => void;
}) {
  const { t } = useTranslation();
  const { act, manuals } = actions;
  const [confirm, setConfirm] = useState<string | null>(null);
  const [target, setTarget] = useState<string>();
  const manual = manuals.find((p) => p.id === (editing ?? target)) ?? manuals[0];
  if (!manual) return null;
  const disabled = act.busy || editing != null;
  return (
    <>
      {manuals.length > 1 && (
        <select aria-label={t("providers.chooseEntry")} disabled={disabled} value={manual.id}
          className="max-w-32 rounded-lg bg-surface px-1 py-1.5 text-[12px] text-ink"
          onChange={(e) => setTarget(e.target.value)}>
          {manuals.map((p, i) => <option key={p.id} value={p.id}>{i + 1} · {p.name}</option>)}
        </select>
      )}
      <IconButton disabled={disabled} onClick={() => onEdit(manual.id)} title={t("providers.editKey")} aria-label={t("providers.editKey")}>
        <KeyRound size={13} />
      </IconButton>
      <IconButton disabled={disabled} onClick={() => setConfirm(manual.id)} title={t("providers.delete")} aria-label={t("providers.deleteEntry", { name: manual.name })}>
        <Trash2 size={13} />
      </IconButton>
      {confirm === manual.id && !disabled && (
        <ConfirmAction title={t("providers.deleteEntry", { name: manual.name })} confirm={t("providers.confirmDelete")}
          onCancel={() => setConfirm(null)}
          onConfirm={() => { setConfirm(null); act.apply({ remove: manual.id }); }}>
          {t("providers.deleteBody")}
        </ConfirmAction>
      )}
    </>
  );
}

/** A key-only account on 订阅: name, plan, where it is used, quota status and the key actions. */
export function KeyAccountCard({ a, index }: { a: KeyAccount; index: number }) {
  const { t } = useTranslation();
  const [editing, setEditing] = useState<string | null>(null);
  const k = useKeyActions(a.entries);
  const editor = k.manuals.find((p) => p.id === editing);
  const p = a.entries[0];
  const info = kindInfo(p.kind);
  const mode = providerMode(p);
  const error = a.entries.find((x) => x.lastError)?.lastError ?? null;
  const synced = Math.max(0, ...a.entries.map((x) => x.lastSyncMs ?? 0));
  const refresh = useRefreshQuotas();
  const status = !p.quotaSupported
    ? t("providers.noQuotaApi")
    : !k.quotaOn
      ? t("providers.quotaOffShort")
      : synced
        ? t("providers.lastSync", { time: relative(synced) })
        : mode === "refresh"
          ? t("providers.notSynced")
          : t(`providers.mode.${mode}`);
  return (
    <Card index={index} className="col-span-12 lg:col-span-6">
      <header className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <VendorMark vendor={a.vendor} size={40} />
        <div className="min-w-[240px] flex-1">
          <div className="flex min-w-0 items-center gap-2">
            <span className="truncate font-display text-[17px] text-ink">{p.name}</span>
            {info && <span className="sunken shrink-0 rounded-full px-2 py-0.5 font-mono text-[10.5px] text-ink-2">{info.plan}</span>}
            {a.entries.some((x) => x.origin === "cc_switch") && <CcSwitchTag />}
          </div>
          <div className="mt-0.5 truncate text-[11.5px] text-ink-3">{t("quotas.usedBy", { names: usedInText(a.entries, t("quotas.claudeDesktop")).join("、") })}</div>
          <div className="mt-0.5 text-[11.5px] text-ink-3">
            {status}
            {BALANCE_KINDS.has(p.kind ?? "") && ` · ${t("providers.balanceOnly")}`}
          </div>
        </div>
        <span className="flex max-w-full flex-wrap items-center gap-1">
          {p.quotaSupported && k.quotaOn && (
            <IconButton onClick={() => refresh.mutate(k.refreshIds)} disabled={refresh.busy || k.act.busy || !!editor} title={t("quotas.refreshPlan")} aria-label={t("quotas.refreshPlan")}>
              <RefreshCw size={13} className={cn(refresh.isPending && "ccp-spin")} />
            </IconButton>
          )}
          {k.canToggle && <Toggle disabled={k.act.busy || refresh.busy || !!editor} checked={k.quotaOn} onChange={k.setQuota} label={t("providers.quotaSwitch", { name: p.name })} />}
          <KeyButtons actions={k} editing={editor?.id ?? null} onEdit={setEditing} />
        </span>
      </header>
      {error && (
        <div className="mt-3 flex items-start gap-2 rounded-2xl bg-[color-mix(in_oklab,var(--warn)_14%,transparent)] px-3 py-2 text-[12px] leading-relaxed text-ink-2">
          <AlertTriangle size={13} className="mt-0.5 shrink-0 text-warn" />
          <span>{error}</span>
        </div>
      )}
      {editor && <ProviderForm key={editor.id} initial={editor} onDone={() => setEditing(null)} />}
    </Card>
  );
}
