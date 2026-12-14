import { ArrowDown, ArrowRight, MonitorCheck, X } from "lucide-react";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Modal } from "@/components/ui/Modal";
import { Logo } from "./Logo";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { VendorMark } from "@/components/ui/VendorMark";
import { historyKey, markHistorySeen } from "@/data/history";
import { useHistorySources, useProviders, useQuotas, useSettings, useSyncStatus, useUpdateSettings } from "@/data/queries";
import { HistoryLines } from "@/pages/overview/HistoryDiscovery";
import { accountId, accountName, displayNames, vendorOf } from "@/lib/accounts";
import { isStale } from "@/lib/accountKeys";
import { harnessMeta } from "@/lib/harness";

/**
 * First run (0.10.0, ACCOUNTS.md §5): once the first sync is done and `discoverySeen` isn't set, one
 * summary screen — "发现 N 个 harness · M 个订阅" with their marks — and a single "开始使用". No form:
 * everything was detected. The button stores `discoverySeen = true`; the screen never comes back.
 */
export function DiscoverySummary() {
  const settings = useSettings().data;
  const [dismissed, setDismissed] = useState(false);
  if (!settings || settings.discoverySeen || dismissed) return null;
  return <Discovery onClose={() => setDismissed(true)} />;
}

function Discovery({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  const settings = useSettings().data;
  const sync = useSyncStatus().data;
  const quotas = useQuotas().data;
  const providers = useProviders().data;
  const history = useHistorySources();
  const update = useUpdateSettings();

  const harnesses = useMemo(() => (sync?.sources ?? []).filter((s) => s.detected && s.harness !== "unknown"), [sync]);
  const subs = useMemo(() => {
    const seen = new Set<string>();
    // "已失效" accounts (0.25.0: dead keys, expired logins) are not counted
    return (quotas ?? []).filter((v) => {
      if (isStale(v)) return false;
      const id = accountId(v.snapshot);
      return !seen.has(id) && (seen.add(id), true);
    });
  }, [quotas]);
  // "Kimi For Coding · 2", numbered like the 订阅 page
  const names = useMemo(() => displayNames(quotas ?? [], settings, providers, t("quotas.inUse")), [quotas, settings, providers, t]);

  const region = useRef<HTMLDivElement>(null);
  const [more, setMore] = useState(false);
  useLayoutEffect(() => {
    const el = region.current;
    if (!el) return;
    const check = () => setMore(el.scrollHeight - el.scrollTop > el.clientHeight + 2);
    const observer = new ResizeObserver(check);
    observer.observe(el);
    el.addEventListener("scroll", check, { passive: true });
    check();
    return () => {
      observer.disconnect();
      el.removeEventListener("scroll", check);
    };
  }, [sync, quotas, history.data, providers]);
  if (!settings || !sync || sync.syncing || !quotas) return null;
  const start = () => {
    markHistorySeen(historyKey(history.data));
    update({ discoverySeen: true });
    onClose();
  };
  return (
    <Modal labelledBy="discovery-title" describedBy="discovery-description" onClose={onClose} backdrop={false} className="w-[636px]">
      <div className="flex max-h-[calc(100dvh-44px)] flex-col">
        <header className="relative shrink-0 overflow-hidden border-b border-hairline-2 px-6 pt-5 pb-4">
          <div aria-hidden className="pointer-events-none absolute -top-20 -right-14 size-64 rounded-full border-[30px] border-[var(--accent-soft)]" />
          <div className="relative flex items-center gap-2.5">
            <Logo className="size-8" />
            <span className="font-display text-[17px] font-semibold tracking-tight">Tokencup</span>
            <button type="button" className="ml-auto grid size-8 place-items-center rounded-full bg-[var(--surface-strong)] text-ink-2 hover:text-ink"
              title={t("common.close")} aria-label={t("common.close")} onClick={onClose}><X size={16} /></button>
          </div>
          <h2 id="discovery-title" tabIndex={-1} data-initial-focus className="relative mt-3 font-display text-[22px] leading-tight font-semibold tracking-tight text-ink outline-none">
            {t("discovery.title", { n: harnesses.length, m: subs.length })}
          </h2>
          <p id="discovery-description" className="relative mt-1.5 text-[13px] leading-relaxed text-ink-2">{t("discovery.desc")}</p>
        </header>
        <div ref={region} tabIndex={0} role="region" aria-labelledby="discovery-title" className="min-h-0 overflow-y-auto overscroll-contain px-6 py-4 focus-visible:outline-offset-[-3px]">
          <h3 className="mb-2 text-[13px] font-semibold text-ink-2">{t("discovery.harnesses")}</h3>
          {harnesses.length ? (
            <ul className="flex flex-wrap gap-1.5">
              {harnesses.map((s) => (
                <li key={s.harness} className="inline-flex h-8 items-center gap-2 rounded-full border border-hairline-2 bg-[var(--surface-strong)] pr-3 pl-2 text-[12.5px] text-ink">
                  <HarnessLogo harness={s.harness} size={18} />{harnessMeta(s.harness).name}
                </li>
              ))}
            </ul>
          ) : <p className="text-[13px] text-ink-2">{t("discovery.noTools")}</p>}
          <h3 className="mt-4 mb-2 text-[13px] font-semibold text-ink-2">{t("discovery.subscriptions")}</h3>
          {subs.length ? (
            <ul className="grid grid-cols-2 gap-x-4 gap-y-1">
              {subs.map((v) => {
                const name = names.get(accountId(v.snapshot)) ?? accountName(v.snapshot, settings, providers, v.aliases);
                return (
                  <li key={accountId(v.snapshot)} className="flex min-w-0 items-center gap-2.5 py-1 text-[13px]">
                    <VendorMark vendor={vendorOf(v)} size={20} />
                    <span title={name} className="min-w-0 truncate text-ink">{name}</span>
                    {v.loggedIn === false && <span className="shrink-0 rounded-full bg-[var(--surface-sunken)] px-2 py-1 text-[11px] text-ink-2">{t("quotas.signedOutNow")}</span>}
                  </li>
                );
              })}
            </ul>
          ) : (
            <p className="text-[13px] text-ink-2">{t("discovery.noSubs")}</p>
          )}
          {history.data && (
            <HistoryLines list={history.data} title={t("history.discovery")} className="mt-4 rounded-[16px] bg-[var(--surface-sunken)] px-3.5 py-3" />
          )}
        </div>
        <footer className="flex shrink-0 items-center justify-between gap-4 border-t border-hairline-2 px-6 py-3.5">
          <span className="flex items-center gap-2 text-[12px] text-ink-2"><MonitorCheck size={16} />{t("discovery.local")}</span>
          <button type="button" hidden={!more} onClick={() => {
            region.current?.scrollBy({ top: region.current.clientHeight * 0.8 });
            region.current?.focus({ preventScroll: true });
          }} className="inline-flex h-8 items-center gap-1 rounded-full px-2 text-[12px] text-ink-2 hover:bg-[var(--hairline-2)]">
            <ArrowDown size={13} />{t("discovery.more")}
          </button>
          <button type="button" onClick={start} className="inline-flex h-10 shrink-0 items-center gap-2 rounded-full bg-capsule px-5 text-[13px] font-medium text-on-ink shadow-pill">
            {t("discovery.start")} <ArrowRight size={15} />
          </button>
        </footer>
      </div>
    </Modal>
  );
}
