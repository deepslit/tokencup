import { reportDate } from "../../lib/reportTime.ts";
import type { Harness, QuotaView, QuotaWindow, SubscriptionUsage } from "@tokencup/contract";
import { AlertTriangle, ArrowUpRight, ChevronDown, Eye, EyeOff, LayoutDashboard, Pencil, Pin, PinOff, RefreshCw, ShieldCheck, Wifi, WifiOff, X } from "lucide-react";
import { Fragment, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { AreaChart } from "@/components/charts/AreaChart";
import { PageHeader } from "@/components/layout/PageHeader";
import { Card } from "@/components/ui/Card";
import { Toggle } from "@/components/ui/form";
import { IconButton, Skeleton } from "@/components/ui/misc";
import { Ring } from "@/components/ui/Ring";
import { useProviders, useQuotas, useQuotasPageOpened, useRefreshQuotas, useSettings, useTogglePin, useUpdateSettings } from "@/data/queries";
import { VendorMark } from "@/components/ui/VendorMark";
import { isNonUsdBalance } from "@/lib/switching";
import { accountId, accountName, displayNames, entryApp, groupByVendor, isLoggedOut, lastUsedOf, orderAccounts, snapshotMode, splitMain, tightestAccount, tightestWindow, usedBy, vendorMeta, vendorOf, type VendorGroup } from "@/lib/accounts";
import { useNow } from "@/hooks";
import { ago, clock, countdown, relative, tokens, usd, when } from "@/lib/format";
import { cn } from "@/lib/cn";
import { overviewFor } from "@/lib/subscriptionView";
import { accountIds, isStale, isViewHidden, isViewPinned, keyHarnesses, withHidden, withLabel } from "@/lib/accountKeys";
import { usePageShown } from "@/components/layout/KeptPages";
import { harnessMeta } from "@/lib/harness";
import { ProviderForm } from "@/components/providers/ProviderForm";
import { CcSwitchTag, KeyAccountCard, KeyButtons, keyAccounts, useKeyActions, type KeyAccount } from "./KeyAccounts";
import { ForecastLine, earliestRunOut, earliestRunOutTone, forecastFor, poolOf, useScopeLabel, useWindowLabel, windowTone } from "@/pages/overview/QuotaPanel";
import { isOut, leftOf, leftShown, markColor, tensionColor } from "@/lib/quotaLeft";
import { useRouteReady } from "@/perf/marks";

export function QuotasPage() {
  const { t } = useTranslation();
  const { data } = useQuotas();
  useRouteReady(!!data);
  const settings = useSettings();
  const providers = useProviders();
  const refresh = useRefreshQuotas();
  const st = settings.data;
  const networkOn = (h: Harness) => (st ? (st.quotaNetworkAuto ? !st.quotaNetworkDisabled.includes(h) : st.quotaNetworkEnabled.includes(h)) : true);
  const offline = st ? !st.quotaNetworkAuto : false;
  const [showHidden, setShowHidden] = useState(false);
  const [showRest, setShowRest] = useState(false);
  const [showStale, setShowStale] = useState(false);

  const { groups, rest, restGroups, hidden, stale, names } = useMemo(() => {
    // hidden: every key of the view hidden (lib/accountKeys); stale (0.25.0 "已失效"): folded at the bottom, out of
    // the count
    const isHidden = (v: QuotaView) => isViewHidden(v, st?.hiddenAccounts);
    const all = data ?? [];
    // numbered over every account (hidden too) so "· 2" doesn't change when one is hidden
    const names = displayNames(all, st, providers.data, t("quotas.inUse"));
    // backend order: pinned → frequent → rest, the current login of a harness first; only pinned + frequent are shown up front
    const { main, rest } = splitMain(orderAccounts(all.filter((v) => !isHidden(v) && !isStale(v))));
    return {
      groups: groupByVendor(main),
      rest,
      restGroups: groupByVendor(rest),
      hidden: all.filter(isHidden),
      stale: all.filter((v) => !isHidden(v) && isStale(v)),
      names,
    };
  }, [data, st, providers.data, t]);
  const nameOf = (v: QuotaView) => names.get(accountId(v.snapshot)) ?? accountName(v.snapshot, st, providers.data, v.aliases);
  // keys without a quota snapshot yet are accounts too. No quota and no recorded usage → occasional:
  // they sit with the other occasional accounts, merged into their vendor's group there
  const keys = useMemo(() => keyAccounts(providers.data, data), [providers.data, data]);
  const restVendors = useMemo(() => {
    const m = new Map<string, { group: VendorGroup | null; keys: KeyAccount[] }>();
    for (const g of restGroups) m.set(g.vendor, { group: g, keys: [] });
    for (const k of keys) {
      const e = m.get(k.vendor) ?? { group: null, keys: [] };
      e.keys.push(k);
      m.set(k.vendor, e);
    }
    return [...m.entries()];
  }, [restGroups, keys]);
  const vendorName = (v: string) => (v === "other" ? t("models.otherVendor") : vendorMeta(v).name);
  const groupHead = (vendor: string, count: number) => (
    <div className="tc-group-head col-span-12 mt-2 flex items-center gap-2.5 px-1">
      <VendorMark vendor={vendor} size={22} />
      <span className="font-display text-[15px] text-ink">{vendorName(vendor)}</span>
      <span className="text-[12px] text-ink-3">{t("quotas.accounts", { count })}</span>
    </div>
  );
  const group = (vendor: string, accounts: QuotaView[], extra: KeyAccount[]) => (
    <Fragment key={vendor}>
      {groupHead(vendor, accounts.length + extra.length)}
      {accounts.map((v) => (
        <AccountCard key={accountId(v.snapshot)} v={v} title={names.get(accountId(v.snapshot))} index={i++} network={networkOn(v.snapshot.harness)} />
      ))}
      {extra.map((k) => (
        <KeyAccountCard key={k.id} a={k} index={i++} />
      ))}
    </Fragment>
  );

  let i = 1;
  return (
    <div className="px-2 pb-6">
      <Opened />
      <PageHeader title={t("nav.quotas")} subtitle={data ? `${t("quotas.subtitle", { count: data.length - hidden.length - stale.length + keys.length })} · ${t("quotas.leftNote")}` : " "}>
        <IconButton onClick={() => refresh.mutate()} title={t("palette.refreshQuotas")} aria-label={t(refresh.busy ? "quotas.refreshing" : "palette.refreshQuotas")} disabled={refresh.busy}>
          <span className={refresh.busy ? "ccp-spin" : "inline-flex"}>
            <RefreshCw size={15} />
          </span>
        </IconButton>
      </PageHeader>

      <div className="grid grid-cols-12 gap-4">
        {offline && (
          <Card index={0} className="col-span-12" glow={[{ tone: "cyan", className: "-left-16 -top-20", size: 240 }]}>
            <div className="flex items-start gap-4">
              <span className="sunken flex size-11 shrink-0 items-center justify-center rounded-full text-good">
                <ShieldCheck size={19} />
              </span>
              <div className="min-w-0 flex-1">
                <div className="text-[14px] text-ink">{t("quotas.privacyTitle")}</div>
                <p className="mt-1 max-w-[760px] text-[12.5px] leading-relaxed text-ink-3">{t("quotas.privacyBody")}</p>
              </div>
              <Link to="/settings#quota" className="glass-strong inline-flex h-9 shrink-0 items-center rounded-full px-4 text-[12.5px] text-ink hover:shadow-pill">
                {t("quotas.openSettings")}
              </Link>
            </div>
          </Card>
        )}
        {!data &&
          [0, 1, 2, 3].map((k) => (
            <Card key={k} index={k} className="col-span-12 lg:col-span-6">
              <Skeleton className="h-[300px]" />
            </Card>
          ))}
        {groups.map((g) => group(g.vendor, g.accounts, []))}
        {rest.length + keys.length > 0 && (
          <button
            type="button"
            onClick={() => setShowRest((x) => !x)}
            aria-expanded={showRest}
            className="glass col-span-12 mt-2 flex items-center gap-3 rounded-[22px] px-4 py-3 text-left text-[13px] text-ink-2 hover:text-ink"
          >
            <span className="flex shrink-0 -space-x-1.5">
              {restVendors.slice(0, 4).map(([vendor]) => (
                <VendorMark key={vendor} vendor={vendor} size={20} />
              ))}
            </span>
            <span className="min-w-0 flex-1 truncate">
              <OthersLine rest={rest} keys={keys.length} name={nameOf} />
            </span>
            <ChevronDown size={15} className={cn("shrink-0 transition-transform", showRest && "rotate-180")} />
          </button>
        )}
        {showRest && restVendors.map(([vendor, e]) => group(vendor, e.group?.accounts ?? [], e.keys))}
        {data && (
          <div className="col-span-12 mt-2 flex flex-wrap items-center gap-3 px-1">
            {stale.length > 0 && (
              <button
                type="button"
                onClick={() => setShowStale((x) => !x)}
                aria-expanded={showStale}
                title={t("quotas.staleHint")}
                className="inline-flex items-center gap-1.5 text-[12.5px] text-ink-3 hover:text-ink"
              >
                <ChevronDown size={14} className={cn("transition-transform", showStale && "rotate-180")} />
                {t("quotas.staleSection", { count: stale.length })}
              </button>
            )}
            {hidden.length > 0 && (
              <button type="button" onClick={() => setShowHidden((x) => !x)} className="inline-flex items-center gap-1.5 text-[12.5px] text-ink-3 hover:text-ink">
                <ChevronDown size={14} className={cn("transition-transform", showHidden && "rotate-180")} />
                {t("quotas.hiddenSection", { count: hidden.length })}
              </button>
            )}
            <span className="flex-1" />
            <Link to="/harness" className="inline-flex items-center gap-1 text-[12.5px] text-ink-3 hover:text-ink">
              {t("quotas.manageTools")} <ArrowUpRight size={13} />
            </Link>
          </div>
        )}
        {showStale && stale.map((v) => <AccountCard key={accountId(v.snapshot)} v={v} title={names.get(accountId(v.snapshot))} index={i++} network={networkOn(v.snapshot.harness)} />)}
        {showHidden && hidden.map((v) => <AccountCard key={accountId(v.snapshot)} v={v} title={names.get(accountId(v.snapshot))} index={i++} network={networkOn(v.snapshot.harness)} hidden />)}
      </div>
    </div>
  );
}

/** Tells the backend the page is open (contract 0.16.1), on each visit while it is on screen. Its own component, so a
 *  visit (PageShown) re-renders only this, not the page. */
function Opened() {
  useQuotasPageOpened(usePageShown());
  return null;
}

type RefreshNote = { kind: "error"; text: string } | { kind: "same" };

/** What the last refresh click did, inline under the card header. */
function RefreshNoteLine({
  t,
  note,
  onClose,
}: {
  t: ReturnType<typeof useTranslation>["t"];
  note: RefreshNote;
  onClose: () => void;
}) {
  const warn = note.kind !== "same";
  return (
    <div
      role="status"
      className={cn(
        "mt-3 flex items-start gap-2 rounded-2xl px-3 py-2 text-[12px] leading-relaxed text-ink-2",
        warn ? "bg-[color-mix(in_oklab,var(--warn)_14%,transparent)]" : "sunken",
      )}
    >
      {warn && <AlertTriangle size={13} className="mt-0.5 shrink-0 text-warn" />}
      <span className="min-w-0 flex-1">
        {note.kind === "error" ? t("quotas.refreshFailed", { error: note.text }) : t("quotas.refreshSame")}
      </span>
      <button type="button" onClick={onClose} aria-label={t("common.close")} className="shrink-0 text-ink-3 hover:text-ink">
        <X size={13} />
      </button>
    </div>
  );
}

export function AccountCard({ v, title, index, network, hidden = false }: { v: QuotaView; title?: string; index: number; network: boolean; hidden?: boolean }) {
  const { t } = useTranslation();
  // countdowns show minutes at best: one tick a minute
  const now = useNow(60_000);
  const label = useWindowLabel();
  const settings = useSettings().data;
  const providers = useProviders().data;
  const update = useUpdateSettings();
  const s = v.snapshot;
  const h = harnessMeta(s.harness);
  const id = accountId(s);
  const pin = useTogglePin();
  // a pin on any key of a merged view counts (lib/accountKeys)
  const pinned = settings ? isViewPinned(v, settings.pinnedAccounts) : v.pinned;
  /** name without the "· 2" suffix — what the rename field starts from */
  const name = accountName(s, settings, providers, v.aliases);
  const shown = title ?? name;
  const users = usedBy(s, providers, v.aliases);
  const stale = isStale(v);
  // 0.17.0: an account that is a subscription (on any of its keys) links to its usage on the Overview
  const subId = settings?.subscriptions.find((x) => accountIds(v).includes(x.id))?.id;
  // "用于：Claude Code、Claude 桌面版"; an entry's own name only when it differs from the account's
  // official logins: the harness itself ("用于：Codex"); Claude's login is shared with the desktop app
  // 0.25.0: a merged view adds the harnesses of its other keys ("用于：Kimi Code、Claude Code")
  const usedIn = [
    ...new Set([
      ...(s.providerId
        ? users.map((p) => entryApp(p, t("quotas.claudeDesktop")) + (p.app && p.name !== name ? `（${p.name}）` : ""))
        : s.harness === "claude"
          ? [h.name, t("quotas.claudeDesktop")]
          : [h.name]),
      ...keyHarnesses(v)
        .slice(1)
        .map((x) => harnessMeta(x as Harness).name),
    ]),
  ];
  // 0.10.0: the harness now uses another login (loggedIn false): the last quota stays, greyed, no forecast.
  // Older backends don't say; a long-stale automatic login is the guess there.
  const signedOut = v.loggedIn === false;
  const loggedOut = signedOut || (v.loggedIn == null && isLoggedOut(s, now, settings));
  // CNY-only balances arrive as an error string; it is a fact about the plan, not a failure
  const nonUsd = isNonUsdBalance(s.error);
  // the newest fetch failed (0.8.2 lastError; older backends blank the snapshot with error): the bars stay
  const failure = v.lastError ?? (nonUsd ? null : s.error);
  const refreshAll = useRefreshQuotas();
  const mode = snapshotMode(s, settings, providers);
  // API-key accounts: re-check just this plan; official logins: the global refresh
  const keyActs = useKeyActions(users);
  // Targeted sync opts its IDs into automatic polling. Never include an
  // alias with the switch turned off, even when its sibling is enabled.
  const syncIds = s.providerId ? keyActs.refreshIds : null;
  const disabledPlan = syncIds?.length === 0;
  const [feedback, setFeedback] = useState<{ at: number; note: RefreshNote } | null>(null);
  const note = feedback?.at === s.fetchedMs ? feedback.note : null;
  const refresh = () => {
    if (disabledPlan) return;
    setFeedback(null);
    refreshAll.mutate(syncIds ?? undefined, (result) => {
      if ("providers" in result) {
        const error = result.providers.find((p) => syncIds?.includes(p.id) && p.lastError)?.lastError;
        if (error && !isNonUsdBalance(error)) setFeedback({ at: s.fetchedMs, note: { kind: "error", text: error } });
        return;
      }
      const next = result.views.find((x) => accountId(x.snapshot) === id);
      const error = next?.lastError ?? next?.snapshot.error;
      if (error && !isNonUsdBalance(error)) setFeedback({ at: next?.snapshot.fetchedMs ?? s.fetchedMs, note: { kind: "error", text: error } });
      else if (!next || next.snapshot.fetchedMs === s.fetchedMs) setFeedback({ at: s.fetchedMs, note: { kind: "same" } });
    });
  };
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const editor = keyActs.manuals.find((p) => p.id === editingKey);
  const [renaming, setRenaming] = useState(false);
  const rename = (value: string) => {
    setRenaming(false);
    if (!settings) return;
    // on the view's own key; a merged view's other keys drop theirs (lib/accountKeys)
    update({ accountLabels: withLabel(settings.accountLabels, v, value, s.accountLabel) });
  };
  const scopeLabel = useScopeLabel();
  /** windows by model pool (`scope`), in first-seen order; null scope = no pool */
  const pools = useMemo(() => {
    const m = new Map<string | null, Array<[QuotaWindow, number]>>();
    // older agy snapshots have no scope: pool from the label ("Gemini 5h"), so the pools still group
    s.windows.forEach((w, i) => {
      const pool = poolOf(w);
      m.set(pool, [...(m.get(pool) ?? []), [w, i]]);
    });
    return [...m.entries()].map(([scope, windows]) => ({ scope, windows }));
  }, [s.windows]);
  const ring = (w: QuotaWindow, i: number, bare: boolean) => {
    const f = forecastFor(v, w, i);
    // lit arc and number = what is left; vendor colour, the tension colour once low (lib/quotaLeft)
    const low = windowTone(w);
    return (
      <div key={`${w.scope ?? ""}:${w.kind}:${w.label}`} className="flex flex-col items-center text-center">
        <Ring value={leftOf(w)} size={bare ? 84 : 92} stroke={7} ticks color={markColor(leftOf(w), vendorMeta(vendorOf(v)).color)} label={t("quota.leftAria", { name: `${shown} ${label(w)}`, n: leftShown(w) })}>
          <span className="num text-[20px] leading-none font-light text-ink" style={{ color: low ?? undefined }}>
            {leftShown(w)}
            <span className="pl-unit">%</span>
          </span>
        </Ring>
        <div className="mt-2 text-[12.5px] text-ink">{label(w, { bare })}</div>
        <div className="num text-[11px] text-ink-3" title={w.resetsAtMs ? t("quota.resetsIn", { time: countdown(w.resetsAtMs - now) }) : undefined}>
          {w.resetsAtMs ? `⟳ ${countdown(w.resetsAtMs - now)}` : "—"}
        </div>
        {f && !loggedOut && !isOut(w) && (
          <div className="num mt-0.5 text-[10.5px] text-ink-4" title={t("quota.rateHint")}>
            {t("quota.rate", { rate: f.ratePctPerHour.toFixed(1) })}
          </div>
        )}
      </div>
    );
  };
  const history = useMemo(() => holdSeries(v.history, now), [v.history, now]);
  const toggleHidden = () => {
    if (!settings) return;
    // every key of a merged view at once
    update({ hiddenAccounts: withHidden(settings.hiddenAccounts, v, !hidden) });
  };
  return (
    <Card eager={index <= 2} index={index} className={cn("tc-account col-span-12 lg:col-span-6", (hidden || stale) && "opacity-70", signedOut && "[filter:saturate(0.4)_opacity(0.72)]")} glow={[{ tone: index % 2 ? "coral" : "violet", className: "-right-20 -top-24", size: 300 }]}>
      {/* the buttons wrap below the name on a narrow card instead of squeezing it to nothing */}
      <header className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <VendorMark vendor={vendorOf(v)} size={40} />
        <div className="min-w-[240px] flex-1">
          <div className="flex items-center gap-2">
            {renaming ? (
              <input
                autoFocus
                defaultValue={name}
                placeholder={s.accountLabel ?? h.name}
                onBlur={(e) => rename(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") rename(e.currentTarget.value);
                  if (e.key === "Escape") setRenaming(false);
                }}
                className="sunken h-8 min-w-0 flex-1 rounded-full px-3 font-display text-[15px] text-ink outline-none"
              />
            ) : (
              <button
                type="button"
                onClick={() => setRenaming(true)}
                title={t("quotas.renameHint")}
                className="group/name inline-flex min-w-0 items-center gap-1.5 text-left"
              >
                <span className="truncate font-display text-[17px] text-ink">{shown}</span>
                <Pencil size={12} className="hidden shrink-0 text-ink-4 group-hover/name:inline" />
              </button>
            )}
            {!renaming && s.plan && <span className="sunken max-w-[45%] shrink truncate rounded-full px-2 py-0.5 font-mono text-[10.5px] text-ink-2" title={s.plan}>{s.plan}</span>}
            {!renaming && users.some((p) => p.origin === "cc_switch") && <CcSwitchTag />}
          </div>
          <div className="mt-0.5 flex min-w-0 flex-wrap items-center gap-x-2 text-[11.5px] text-ink-3">
            <span className="inline-flex items-center gap-1">
              {s.source === "api" ? network || s.providerId ? <Wifi size={11} /> : <WifiOff size={11} /> : null}
              {t(`quota.source.${s.source}`)}
            </span>
            ·
            {signedOut ? (
              <span className="text-ink-2">{t("quotas.signedOut", { time: ago(lastUsedOf(v), now) })}</span>
            ) : loggedOut ? (
              <span className="text-warn">{t("quotas.loggedOut", { time: relative(s.fetchedMs, now) })}</span>
            ) : (
              <span>{t("quotas.fetched", { time: relative(s.fetchedMs, now) })}</span>
            )}
          </div>
          {usedIn.length > 0 && <div className="mt-0.5 truncate text-[11.5px] text-ink-3">{t("quotas.usedBy", { names: usedIn.join("、") })}</div>}
          <UsageLine usage={v.usage} estimated={!!v.usageEstimated} />
        </div>
        {s.creditsUsd != null && <span className="num shrink-0 rounded-full bg-accent-soft px-2.5 py-1 text-[12px] text-accent">{t("quotas.credits", { amount: usd(s.creditsUsd) })}</span>}
        <span className="flex max-w-full flex-wrap items-center">
          {s.providerId && keyActs.canToggle ? (
            // a key's quota lookups: on / off right here (Settings no longer lists keys)
            <span className="mr-1.5 hidden items-center sm:inline-flex" title={t("providers.quotaSwitch", { name })}>
              <Toggle disabled={keyActs.act.busy || refreshAll.busy || !!editor} checked={keyActs.quotaOn} onChange={keyActs.setQuota} label={t("providers.quotaSwitch", { name })} />
            </span>
          ) : (
            <span
              className={cn("mr-1 hidden rounded-full px-2 py-0.5 text-[11px] sm:inline", mode === "auto" ? "text-ink-3" : "bg-[var(--ring-track)] text-ink-2")}
              title={t(`quotas.modeHint.${mode}`)}
            >
              {s.source === "session_log" ? t("quotas.offline") : t(`providers.mode.${mode}`)}
            </span>
          )}
          {/* 0.17.0: this account is a subscription → its usage on the Overview */}
          {subId && (
            <Link
              to={overviewFor(subId)}
              title={t("subView.open")}
              aria-label={t("subView.open")}
              className="glass-strong inline-flex size-9 items-center justify-center rounded-full text-ink-2 transition hover:text-ink active:scale-95"
            >
              <LayoutDashboard size={13} />
            </Link>
          )}
          <IconButton
            onClick={refresh}
            disabled={refreshAll.busy || disabledPlan || keyActs.act.busy || !!editor}
            title={disabledPlan ? t("providers.quotaOffShort") : syncIds ? t("quotas.refreshPlan") : t("quotas.refreshOne")}
            aria-label={syncIds ? t("quotas.refreshPlan") : t("quotas.refreshOne")}
          >
            <RefreshCw size={13} className={cn(refreshAll.isPending && "ccp-spin")} />
          </IconButton>
          <IconButton
            onClick={() => pin.mutate(v)}
            disabled={pin.isPending}
            aria-pressed={pinned}
            title={pinned ? t("quotas.unpin") : t("quotas.pin")}
            aria-label={pinned ? t("quotas.unpin") : t("quotas.pin")}
            className={cn(pinned && "text-accent")}
          >
            {pinned ? <PinOff size={13} /> : <Pin size={13} />}
          </IconButton>
          <IconButton onClick={() => setRenaming(true)} title={t("quotas.rename")} aria-label={t("quotas.rename")}>
            <Pencil size={13} />
          </IconButton>
          <KeyButtons actions={keyActs} editing={editor?.id ?? null} onEdit={setEditingKey} />
          <IconButton onClick={toggleHidden} title={hidden ? t("quotas.unhide") : t("quotas.hide")} aria-label={hidden ? t("quotas.unhide") : t("quotas.hide")}>
            {hidden ? <Eye size={14} /> : <EyeOff size={14} />}
          </IconButton>
        </span>
      </header>

      {editor && <ProviderForm key={editor.id} initial={editor} onDone={() => setEditingKey(null)} />}

      {/* the failure line below already says it: one line, not two */}
      {note && !(note.kind === "error" && note.text === failure) && <RefreshNoteLine t={t} note={note} onClose={() => setFeedback(null)} />}

      {nonUsd && <p className="mt-4 text-[12.5px] text-ink-3">{t("quotas.nonUsdBalance")}</p>}

      {failure && (
        <div className="mt-3 flex items-start gap-2 rounded-2xl bg-[color-mix(in_oklab,var(--warn)_14%,transparent)] px-3 py-2 text-[12px] leading-relaxed text-ink-2">
          <AlertTriangle size={13} className="mt-0.5 shrink-0 text-warn" />
          <span>
            {t("quotas.refreshFailed", { error: failure })}
            {s.windows.length > 0 && <span className="text-ink-3"> · {t("quotas.stale", { time: when(s.fetchedMs, now) })}</span>}
          </span>
        </div>
      )}

      {s.windows.length === 0 && !s.error && (
        <p className="mt-4 text-[12.5px] text-ink-3">{s.creditsUsd != null ? t("quotas.balanceOnly") : t("quotas.noWindows")}</p>
      )}

      <div className={cn("mt-5", (s.error || loggedOut) && "opacity-55", s.windows.length === 0 && "hidden")}>
        {pools.length > 1 || pools[0]?.scope ? (
          // model pools (agy: "Gemini" / "Claude and GPT"): one group per pool, so 5h + weekly twice don't read as duplicates
          <div className="grid gap-x-4 gap-y-5 sm:grid-cols-2">
            {pools.map((pool) => (
              <div key={pool.scope ?? ""} className="sunken rounded-[18px] px-2 pt-2.5 pb-3">
                {pool.scope && <div className="mb-2 text-center text-[11.5px] tracking-wide text-ink-2">{scopeLabel(pool.scope)}</div>}
                <div className="grid grid-cols-2 gap-x-2 gap-y-4">{pool.windows.map(([w, i]) => ring(w, i, true))}</div>
              </div>
            ))}
          </div>
        ) : (
          <div className="tc-rings grid grid-cols-2 gap-x-4 gap-y-5 sm:grid-cols-4">{s.windows.map((w, i) => ring(w, i, false))}</div>
        )}
      </div>

      {history.points.length > 1 && (
      <div className="mt-5 border-t border-hairline-2 pt-3">
        <div className="mb-1 flex items-center justify-between">
          <span className="hud">{history.full ? t("quotas.history") : t("quotas.historySince", { time: history.since })}</span>
          {!loggedOut && <ForecastLine at={earliestRunOut(v)} now={now} tone={earliestRunOutTone(v)} className="text-[11.5px]" />}
        </div>
        {/* what is left over time: each cycle runs down from 100 % and jumps back to the top at its reset */}
        <AreaChart
          data={history.points}
          label={`${name} · ${t("overview.quotaLeft")}`}
          describe={(p) => `${leftOf(p).toFixed(1)}%`}
          height={96}
          value={(p) => leftOf(p)}
          max={100}
          nowMs={now}
          formatX={(ms, i) => (i % history.labelEvery === 0 ? clock(ms) : null)}
          formatY={(x) => `${Math.round(x)}%`}
          tooltip={(p) => (
            <div className="w-[90px]">
              <div className="text-[11px] text-ink-3">{clock(p.tsMs)}</div>
              <div className="num text-[15px] text-ink" style={{ color: tensionColor(leftOf(p)) ?? undefined }}>
                {leftOf(p).toFixed(1)}%
              </div>
            </div>
          )}
        />
      </div>
      )}
    </Card>
  );
}

const HISTORY_SPAN = 12 * 3_600_000;

/**
 * The quota history on an even time grid up to now. The backend stores a point only when the value
 * changes, so each step holds the last known value (flat to now, not a gap); the chart spaces points
 * by index, so irregular points would also distort time. Title: "最近 12 小时" only when the data
 * reaches back that far, else "13:31 起".
 */
function holdSeries(history: QuotaView["history"], now: number) {
  const pts = [...history].filter((p) => p.tsMs <= now).sort((a, b) => a.tsMs - b.tsMs);
  if (pts.length === 0) return { points: [], full: false, since: "", labelEvery: 1 };
  const from = Math.max(pts[0].tsMs, now - HISTORY_SPAN);
  const step = Math.max(5 * 60_000, (now - from) / 72);
  const points: QuotaView["history"] = [];
  let j = 0;
  let last = pts[0].usedPercent;
  for (let ts = from; ts < now + step / 2; ts += step) {
    const at = Math.min(ts, now);
    while (j < pts.length && pts[j].tsMs <= at) last = pts[j++].usedPercent;
    points.push({ tsMs: at, usedPercent: last });
  }
  const sameDay = reportDate(from).toDateString() === reportDate(now).toDateString();
  return {
    points,
    full: from <= now - HISTORY_SPAN + 15 * 60_000,
    since: sameDay ? clock(from) : when(from, now),
    labelEvery: Math.max(1, Math.ceil(points.length / 6)),
  };
}

/**
 * "近 7 天 1.2k 次请求" — how much this subscription is actually used. No cost here. "推测" when part of it
 * predates the login timeline and went to this account by the fallback rule (0.10.0 usageEstimated).
 */
function UsageLine({ usage, estimated }: { usage: SubscriptionUsage; estimated: boolean }) {
  const { t } = useTranslation();
  const n = usage.requests7d;
  return (
    <div className="num mt-0.5 flex min-w-0 items-center gap-1.5 text-[11.5px] text-ink-3">
      <span className="truncate" title={n > 0 ? t("quotas.usageTokens", { tokens: tokens(usage.tokens7d) }) : undefined}>
        {n > 0 ? t("quotas.usage7d", { n: tokens(n).replace("K", "k") }) : t("quotas.unused7d")}
      </span>
      {estimated && n > 0 && (
        <span className="shrink-0 rounded-full border border-dashed border-[var(--ink-4)] px-1.5 text-[10px] leading-[15px] text-ink-3" title={t("quotas.estimatedHint")}>
          {t("quotas.estimated")}
        </span>
      )}
    </div>
  );
}

/** "其他 3 个订阅 · 最紧：Kimi For Coding 12%" (what is left, tension-coloured) */
function OthersLine({ rest, keys, name }: { rest: QuotaView[]; keys: number; name: (v: QuotaView) => string }) {
  const { t } = useTranslation();
  const top = tightestAccount(rest.filter((v) => !v.snapshot.error && v.snapshot.windows.length > 0));
  const w = top && tightestWindow(top);
  if (!top || !w) return <>{t("quotas.others", { count: rest.length + keys })}</>;
  return (
    <>
      {t("quotas.others", { count: rest.length + keys })}
      <span className="text-ink-3">
        {" · "}
        {t("quotas.othersTightest", { name: name(top) })} <span style={{ color: windowTone(w) ?? undefined }}>{leftShown(w)}%</span>
      </span>
    </>
  );
}
