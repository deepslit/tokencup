import type { LiveSession, QuotaView } from "@tokencup/contract";
import { memo, useMemo } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { leftOf, lowTone, QuotaRings } from "@/components/ui/SlotRings";
import { compareLeft, LOW_LEFT } from "@/lib/quotaLeft";
import { VendorMark } from "@/components/ui/VendorMark";
import { useLiveSessions, useLiveStats, useSettings } from "@/data/queries";
import { useNow, useWindowActive } from "@/hooks";
import { accountId } from "@/lib/accounts";
import { countdown, shortModel } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { isActive, liveSpeed, outputSessions, rateText } from "@/lib/live";
import { shortLeft, useSubs, windowLabel, type Sub } from "@/lib/quotaSubs";
import type { FlatWindow } from "@/pages/overview/QuotaPanel";
import { BxCard, Rich, type Light } from "./parts";

const L_QUOTA: Light = { at: "100% 0%", at2: "0% 120%", hp: "50% 45%" };
const L_SPEED: Light = { at: "100% 100%", at2: "0% 0%", hp: "45% 40%" };
const L_SUBS: Light = { at: "100% 100%", at2: "0% 0%", hp: "50% 50%" };

/** Subscriptions shown on the page: all, or only the picked subscription's accounts. */
function useShownSubs(views: QuotaView[] | undefined) {
  const settings = useSettings().data;
  // a minute is enough for "41m 后重置"; useSubs itself rounds to the minute
  const now = useNow(60_000);
  const { subs, others } = useSubs(settings, now);
  const shown = useMemo(() => (views ? subs.filter((s) => views.some((v) => accountId(v.snapshot) === accountId(s.view.snapshot))) : subs), [subs, views]);
  return { shown, others: views ? 0 : others, now, loading: settings == null };
}

const toneOf = (f: FlatWindow) => lowTone(f) ?? "var(--ink)";

/* ---------- 额度还够吗 ---------- */

export const BxQuotaCard = memo(function BxQuotaCard({ views }: { views?: QuotaView[] }) {
  const { t } = useTranslation();
  const { shown, now, loading } = useShownSubs(views);
  const top = shown.slice(0, 3);
  let foot: string | null = null;
  const out = shown.filter((s) => s.runOut != null).sort((a, b) => a.runOut! - b.runOut!)[0];
  if (out) foot = t("beta.quota.footOut", { name: out.name, v: countdown(out.runOut! - now) });
  else if (shown.length) {
    const tight = shown.reduce((a, b) => (compareLeft(b.tight.win, a.tight.win) < 0 ? b : a));
    const p = Math.round(leftOf(tight.tight));
    const win = windowLabel(t, { ...tight.tight.win, scope: null });
    const reset = tight.tight.win.resetsAtMs;
    // low (or used up): say when it comes back, not "all fine"
    foot =
      p < LOW_LEFT && reset != null && reset > now
        ? t("beta.quota.footLow", { name: tight.name, win, p, v: countdown(reset - now) })
        : t("beta.quota.footOk", { name: tight.name, win, p });
  }
  return (
    <BxCard role="quota" span={3} light={L_QUOTA} q={t("beta.quota.q")} scope={t("beta.quota.scope")} foot={foot && <Rich text={foot} />}>
      {loading ? (
        <div className="skeleton mt-5 h-[110px]" />
      ) : top.length ? (
        <div className="mt-5 grid justify-items-center gap-1.5" style={{ gridTemplateColumns: `repeat(${top.length}, minmax(0, 1fr))` }}>
          {top.map((s) => (
            <QuotaTile key={accountId(s.view.snapshot)} s={s} now={now} />
          ))}
        </div>
      ) : (
        <Link to="/quotas" className="mt-5 text-[12.5px] text-ink-2 hover:text-ink">
          {t("std.strip.noQuota")}
        </Link>
      )}
    </BxCard>
  );
});

/**
 * One subscription: its rings, then the window that binds (the one whose reset it shows, lib/quotaLeft resetToShow)
 * as "周 41%" with "⟳2d4h" right after it.
 */
const QuotaTile = memo(function QuotaTile({ s, now }: { s: Sub; now: number }) {
  const { t } = useTranslation();
  const f = s.reset ?? s.tight;
  const reset = s.reset?.win.resetsAtMs ?? null;
  const label = windowLabel(t, { ...f.win, scope: null });
  return (
    <Link
      to="/quotas"
      className="flex min-w-0 flex-col items-center gap-2"
      title={[s.name, ...s.slots.map((x) => t("widget.slotLeft", { slot: windowLabel(t, x.win), n: Math.round(leftOf(x)) })), reset != null ? t("widget.slotReset", { slot: label, time: shortLeft(reset - now) }) : null].filter(Boolean).join(" · ")}
    >
      <QuotaRings slots={s.slots} color={s.color} stale={s.stale} size={64}>
        <VendorMark vendor={s.vendor} size={18} />
      </QuotaRings>
      {/* a third of the card is too narrow for "5h 43% ⟳1h47m" on one line: the reset sits right under its window */}
      <span className="flex flex-col items-center gap-1">
        <span className="num flex items-baseline gap-1 leading-none whitespace-nowrap">
          <span className="text-[11px] text-ink-2">{label}</span>
          <span className="font-display text-[17px]" style={{ color: toneOf(f) }}>
            {Math.round(leftOf(f))}
            <small className="text-[0.65em]">%</small>
          </span>
        </span>
        {reset != null && <span className="bx-meta whitespace-nowrap">⟳{shortLeft(reset - now)}</span>}
      </span>
    </Link>
  );
});

/* ---------- 现在跑得多快 (the only live card with the speed rows) ---------- */

/** A session's output speed over its current turn: output tokens / time since the turn started. */
function turnRate(s: LiveSession): number | null {
  if (!s.turnStartedMs || s.lastEventMs <= s.turnStartedMs || s.turnOutputTokens <= 0) return null;
  return s.turnOutputTokens / ((s.lastEventMs - s.turnStartedMs) / 1000);
}

export const BxSpeedCard = memo(function BxSpeedCard() {
  const { t } = useTranslation();
  const active = useWindowActive();
  const live = useLiveStats(active);
  const sessions = useLiveSessions(active);
  // every session's output together, 60 s (SPEED.md "Live")
  const big = liveSpeed(live.data);
  const contributors = outputSessions(live.data);
  const rows = useMemo(
    () =>
      (sessions.data ?? [])
        .filter((s) => isActive(s.activity))
        .map((s) => ({ s, rate: turnRate(s) }))
        .sort((a, b) => (b.rate ?? -1) - (a.rate ?? -1))
        .slice(0, 3),
    [sessions.data],
  );
  const running = (sessions.data ?? []).filter((s) => isActive(s.activity)).length;
  const max = Math.max(1, ...rows.map((r) => r.rate ?? 0));
  const name = (s: LiveSession) => s.title || s.projectName || harnessMeta(s.harness).name;
  const fastest = rows[0]?.rate != null ? rows[0] : null;
  return (
    <BxCard
      role="speed"
      span={3}
      light={L_SPEED}
      q={t("beta.speed.q")}
      scope={running ? t("beta.speed.scope", { n: running }) : t("std.strip.idle")}
      foot={fastest ? <Rich text={t("beta.speed.foot", { name: name(fastest.s), v: rateText(fastest.rate) })} /> : t("beta.speed.footIdle")}
    >
      <div className="bx-big">
        {rateText(big)}
        <small> tok/s</small>
      </div>
      <div className="bx-delta" title={t("live.speedHint")}>
        {live.isError ? t("live.failed") : !live.data ? "—" : !big ? t("beta.speed.none") : contributors ? t("beta.speed.total", { count: contributors }) : t("beta.speed.focus")}
      </div>
      <div className="mt-2">
        {rows.map(({ s, rate }, i) => (
          <div key={`${s.harness}/${s.sessionId}`} className="mt-2.5">
            <div className="flex justify-between gap-2 text-[12px]">
              <span className="min-w-0 truncate">{name(s)}</span>
              <span className="num shrink-0">
                {rateText(rate)} <span className="bx-meta">tok/s</span>
              </span>
            </div>
            <div className="mt-1 flex items-center gap-2">
              <div className="bx-track h-1 flex-1 overflow-hidden rounded-full">
                <div className="h-full origin-left rounded-full transition-transform duration-300" style={{ transform: `scaleX(${(rate ?? 0) / max})`, background: i ? "var(--c)" : "var(--bx-hi)" }} />
              </div>
              <span className="bx-meta w-[74px] truncate text-right">{s.model ? shortModel(s.model) : harnessMeta(s.harness).short}</span>
            </div>
          </div>
        ))}
      </div>
    </BxCard>
  );
});

/* ---------- 所有订阅 ---------- */

export const BxSubsCard = memo(function BxSubsCard({ views }: { views?: QuotaView[] }) {
  const { t } = useTranslation();
  const { shown, others, now, loading } = useShownSubs(views);
  let foot: string | null = null;
  if (shown.length) {
    // the long window (week) with the least left
    // the tightest window over every subscription, least left first (lib/quotaLeft compareLeft)
    const low = shown.map((s) => ({ s, f: s.tight })).sort((a, b) => compareLeft(a.f.win, b.f.win))[0];
    const p = Math.round(leftOf(low.f));
    const win = windowLabel(t, { ...low.f.win, scope: null });
    const reset = low.f.win.resetsAtMs;
    foot =
      p < LOW_LEFT && reset != null
        ? t("beta.subs.footLow", { name: low.s.name, win, p, v: countdown(reset - now) })
        : t("beta.subs.footOk", { name: low.s.name, win, p });
    if (others > 0) foot += t("beta.subs.others", { n: others });
  }
  return (
    <BxCard role="quota" span={6} light={L_SUBS} q={t("beta.subs.q")} scope={t("beta.subs.scope")} foot={foot && <Rich text={foot} />}>
      {loading ? (
        <div className="skeleton mt-4 h-[120px]" />
      ) : shown.length ? (
        <div className="mt-2">
          {shown.map((s) => (
            <SubRow key={accountId(s.view.snapshot)} s={s} now={now} />
          ))}
        </div>
      ) : (
        <Link to="/quotas" className="mt-4 text-[12.5px] text-ink-2 hover:text-ink">
          {t("std.strip.noQuota")}
        </Link>
      )}
    </BxCard>
  );
});

const SubRow = memo(function SubRow({ s, now }: { s: Sub; now: number }) {
  const { t } = useTranslation();
  return (
    <Link to="/quotas" className="bx-row min-h-[58px]" style={{ gridTemplateColumns: "44px minmax(0, 1fr) repeat(2, 104px)" }}>
      <QuotaRings slots={s.slots} color={s.color} stale={s.stale} size={42}>
        <VendorMark vendor={s.vendor} size={13} />
      </QuotaRings>
      <span className="min-w-0 truncate text-[13px]">{s.name}</span>
      {[0, 1].map((k) => {
        const f = s.slots[k];
        if (!f) return <span key={k} />;
        // one reset per subscription, on the window it belongs to
        const reset = f === s.reset ? f.win.resetsAtMs : null;
        return (
          <span key={k} className="leading-[1.3]">
            <span className="bx-meta block">{windowLabel(t, { ...f.win, scope: null })}</span>
            <span className="num block whitespace-nowrap">
              <span className="font-display text-[15px]" style={{ color: toneOf(f) }}>
                {Math.round(leftOf(f))}%
              </span>
              {reset != null && (
                <span className="bx-meta ml-1.5" title={t("beta.quota.resetIn", { v: shortLeft(reset - now) })}>
                  ⟳{shortLeft(reset - now)}
                </span>
              )}
            </span>
          </span>
        );
      })}
    </Link>
  );
});
