import type { Harness, YearWrapped } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { Bot, Hand, Hourglass, PiggyBank, User, Zap } from "lucide-react";
import { motion } from "motion/react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { cn } from "@/lib/cn";
import { int, pct, shortModel, tokens, totalTokens, usd } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { spring } from "@/lib/motion";
import { useWrappedHeatmap } from "./hooks";
import { capturedLate, debuts, multiDevice, perDay, ringRays, shares, staffPicks, topModels, type StaffRole, shortSpan } from "./model";
import type { ShareSpec, Tone } from "./shareCard";
import { Chip, CountUp, fmtDate, fmtDay, hm, In, Kicker, lang, Tile } from "./ui";
import { YearRing } from "./visuals";

/**
 * Year Wrapped v2.1 pages (docs/design/YEAR-WRAPPED.md "v2.1"). Each page has a slide and a share card builder; both
 * read `redact` ("hide money and project names"). All-device numbers (recap, money, models, busiest week) and
 * this-device capture numbers (tools, lines, autonomy, waiting, words, persona axes) never share one number.
 */

export interface PageProps {
  w: YearWrapped;
  redact: boolean;
}

export const TONES = {
  open: ["#ff6ba6", "#7b5cff", "#ffb547"],
  money: ["#2fd3a0", "#1f7a5c", "#ffd166"],
  team: ["#3a63ff", "#2fd3c7", "#8f7bff"],
  work: ["#ff9f5a", "#c2405a", "#5ce1e6"],
  code: ["#a06bff", "#ff6ba6", "#5ce1a6"],
  mountain: ["#c2702a", "#7a4a22", "#ffb547"],
  words: ["#ff9f5a", "#ff3d7f", "#a06bff"],
  wait: ["#6bb8ff", "#ff7aa8", "#8f7bff"],
  rhythm: ["#4b3cff", "#1b2a6b", "#a06bff"],
  persona: ["#a06bff", "#ffb547", "#ff6ba6"],
  agent: ["#5a4bff", "#ff6ba6", "#2fd3c7"],
} satisfies Record<string, Tone>;
export type PageId = keyof typeof TONES;

/** Slide background from a page tone (dark base, three soft glows). */
export const bgOf = (t: Tone) =>
  `radial-gradient(110% 85% at 8% 0%, ${t[0]} 0%, transparent 55%), radial-gradient(90% 80% at 100% 100%, ${t[1]} 0%, transparent 60%), radial-gradient(70% 60% at 40% 115%, ${t[2]}66 0%, transparent 60%), linear-gradient(160deg, #160d28, #07050d)`;

export const RAINBOW = ["#ff7aa8", "#ffd166", "#5ce1e6", "#a99bff", "#5ce1a6", "#ff9f5a", "#6bb8ff", "#e07bff", "#c9c3b8"];

const HIDDEN = "•••";
/** Money, or dots when "hide money and project names" is on. */
export const money = (v: number, redact: boolean, compact = false) => (redact ? `$${HIDDEN}` : usd(v, { decimals: v >= 100 ? 0 : 2, compact }));
export const projectName = (name: string | null | undefined, redact: boolean, t: TFunction) => (redact ? t("recap.card.redacted") : (name ?? t("projects.none")));
export const clock = (ms: number) => new Date(ms).toLocaleTimeString(lang(), { hour: "2-digit", minute: "2-digit", hour12: false });
const yearTokens = (w: YearWrapped) => totalTokens(w.recap.tokens);

/**
 * Scope note for a page built from this device's capture: "本机" when paired devices are counted elsewhere, and
 * "自 X 起" when capture started after Jan 1. Null when neither applies.
 */
export function localNote(w: YearWrapped, t: TFunction): string | null {
  const late = capturedLate(w.captureSinceMs, w.year) && w.captureSinceMs ? fmtDate(w.captureSinceMs) : null;
  if (multiDevice(w.devices)) return late ? t("wrapped.v2.localSince", { date: late }) : t("wrapped.v2.local");
  return late ? t("wrapped.v2.since", { date: late }) : null;
}
/**
 * A page whose data comes from the background transcript scan (0.26.2) while it is still running: a quiet note in
 * place of the numbers; the page fills in when `wrapped://updated` arrives. Static (no spinner).
 */
export function ScanPending({ w, kicker }: { w: YearWrapped; kicker: string }) {
  const { t } = useTranslation();
  return (
    <div className="flex w-full flex-col gap-7">
      <In>
        <Kicker>
          {kicker}
          <LocalChip w={w} />
        </Kicker>
      </In>
      <In i={1} className="flex max-w-[560px] items-start gap-4 rounded-[22px] bg-white/[0.06] px-6 py-5 ring-1 ring-white/10">
        <Glyph icon={Hourglass} tint="#c9c3ff" />
        <div>
          <div className="text-[20px] leading-snug">{t("wrapped.v2.pending.title", { context: spanOf(w, true) })}</div>
          <div className="mt-1.5 text-[13.5px] leading-relaxed text-white/60">{t("wrapped.v2.pending.sub")}</div>
        </div>
      </In>
    </div>
  );
}

export function LocalChip({ w }: { w: YearWrapped }) {
  const { t } = useTranslation();
  const s = localNote(w, t);
  return s ? (
    <span title={multiDevice(w.devices) ? t("wrapped.v2.localHint") : undefined}>
      <Chip>{s}</Chip>
    </span>
  ) : null;
}
/**
 * i18next context for the span the numbers cover: "short" when the data starts late in the year, so the copy says
 * "这段时间" / "so far" instead of "这一年". `local` = this device's capture (it may start later than the history).
 */
export const spanOf = (w: YearWrapped, local = false) => (shortSpan(local ? (w.captureSinceMs ?? w.recap.firstEventMs) : w.recap.firstEventMs, w.year) ? "short" : undefined);
/** False when every model was unpriced (no public price): money pages count tokens, never a "$0" hero. */
export const priced = (w: YearWrapped) => (w.money?.apiEquivalentUsd ?? w.recap.costUsd) > 0;
/** The day with the most tokens, for the token view of the money page: money's priciest day, else the recap's. */
function busiestDay(w: YearWrapped): { date: string; tokens: number; project: string | null } | null {
  const p = w.money?.priciestDay;
  if (p && p.tokens > 0) return { date: p.date, tokens: p.tokens, project: w.money?.priciestDayProject ?? null };
  const b = w.recap.busiestDay;
  return b && b.tokens > 0 ? { date: b.date, tokens: b.tokens, project: null } : null;
}

/** A tile label for a this-device number on a card that also shows all-device numbers: "… · 本机". */
export const localLabel = (w: YearWrapped, label: string, t: TFunction) => (multiDevice(w.devices) ? `${label} · ${t("wrapped.v2.local")}` : label);
const devicesNote = (w: YearWrapped, t: TFunction) => (multiDevice(w.devices) ? t("wrapped.v2.devices", { n: w.devices }) : null);

export function Big({ children, className }: { children: React.ReactNode; className?: string }) {
  return <span className={cn("font-display text-[clamp(64px,11vw,148px)] leading-[0.9] font-extralight tracking-tight", className)}>{children}</span>;
}
/** A line-style glyph in a soft round badge (no emoji in Wrapped, v2.1). */
export function Glyph({ icon: Icon, tint = "#fff" }: { icon: typeof Zap; tint?: string }) {
  return (
    <span className="inline-flex size-9 shrink-0 items-center justify-center rounded-full ring-1 ring-white/15" style={{ background: `color-mix(in oklab, ${tint} 18%, transparent)`, color: tint }}>
      <Icon size={17} strokeWidth={1.75} />
    </span>
  );
}
export const Label = ({ children }: { children: React.ReactNode }) => <div className="text-[12px] font-semibold tracking-[0.14em] text-white/55 uppercase">{children}</div>;

/* ─────────────── 1 开场 ─────────────── */
/** The year ring's rays (all devices), or null under 7 active days or while loading. */
export function useYearRing(year: number, enabled = true) {
  const h = useWrappedHeatmap(year, enabled);
  return useMemo(() => {
    if (!h.data) return null;
    const r = ringRays(h.data, year);
    return r.active >= 7 ? r.rays : null;
  }, [h.data, year]);
}

export function OpenSlide({ w }: PageProps) {
  const { t } = useTranslation();
  const r = w.recap;
  const dev = devicesNote(w, t);
  const rays = useYearRing(w.year);
  return (
    <div className="grid w-full items-center gap-8 md:grid-cols-[1fr_minmax(0,420px)]">
    <div className="flex flex-col gap-7">
      <In>
        <Kicker>
          {t("wrapped.v2.open.kicker", { context: spanOf(w) })}
          {dev && <Chip>{dev}</Chip>}
        </Kicker>
      </In>
      <In i={1}>
        <div className="text-[20px] text-white/75">{t("wrapped.v2.open.lead")}</div>
        <div className="mt-2 flex flex-wrap items-baseline gap-x-4">
          <Big>
            <CountUp value={yearTokens(w)} format={(v) => tokens(v, 2)} duration={1.8} />
          </Big>
          <span className="text-[22px] text-white/70">{t("wrapped.v2.open.unit")}</span>
        </div>
      </In>
      <In i={3} className="flex flex-wrap gap-x-10 gap-y-3">
        {[
          [int(r.requests), t("wrapped.v2.labels.requests")],
          [int(r.activeDays), t("wrapped.v2.labels.days")],
        ].map(([v, l]) => (
          <div key={l}>
            <span className="font-display text-[40px] leading-none font-light tabular-nums">{v}</span>
            <span className="ml-2 text-[15px] text-white/65">{l}</span>
          </div>
        ))}
      </In>
      <In i={5} className="flex flex-wrap items-center gap-3 text-[15px] text-white/75">
        <span className="flex gap-1.5">
          {r.byHarness
            .map((b) => b.harness)
            .filter((h): h is Harness => !!h)
            .slice(0, 8)
            .map((h) => (
              <HarnessLogo key={h} harness={h} size={22} />
            ))}
        </span>
        {r.firstEventMs != null && t("wrapped.v2.open.first", { date: fmtDate(r.firstEventMs) })}
      </In>
    </div>
      {rays ? <YearRing rays={rays} year={w.year} className="mx-auto w-full max-w-[420px]" /> : <div className="hidden md:block" />}
    </div>
  );
}
export function openCard(w: YearWrapped, redact: boolean, t: TFunction): ShareSpec {
  const r = w.recap;
  return {
    kicker: t("wrapped.v2.open.kicker", { context: spanOf(w) }),
    lead: t("wrapped.v2.open.lead"),
    hero: tokens(yearTokens(w), 2),
    unit: t("wrapped.v2.open.unit"),
    tiles: [
      { label: t("wrapped.v2.labels.requests"), value: int(r.requests) },
      { label: t("wrapped.v2.labels.days"), value: int(r.activeDays) },
      ...(redact || !priced(w) ? [] : [{ label: t("wrapped.v2.labels.cost"), value: money(w.money?.apiEquivalentUsd ?? r.costUsd, false, true) }]),
    ],
    note: devicesNote(w, t),
    tone: TONES.open,
  };
}

/* ─────────────── 2 钱 ─────────────── */
export function MoneySlide({ w, redact }: PageProps) {
  const { t } = useTranslation();
  const m = w.money;
  const day = perDay(m?.apiEquivalentUsd ?? 0, w.recap.activeDays);
  const dev = devicesNote(w, t);
  const ctx = spanOf(w);
  // unpriced models only: the page counts tokens (per active day as the hero), never "$0"
  if (!m || !priced(w)) {
    const tok = yearTokens(w);
    const busiest = busiestDay(w);
    return (
      <div className="flex w-full flex-col gap-7">
        <In>
          <Kicker>
            {t("wrapped.v2.money.kicker")}
            {dev && <Chip>{dev}</Chip>}
          </Kicker>
        </In>
        <In i={1}>
          <div className="text-[20px] text-white/75">{t("wrapped.v2.money.perDayLabel")}</div>
          <div className="mt-2 flex items-baseline gap-3">
            <Big>{tokens(perDay(tok, w.recap.activeDays), 1)}</Big>
            <span className="text-[22px] text-white/70">tokens</span>
          </div>
        </In>
        {busiest && (
          <In i={4} className="max-w-[560px]">
            <Tile>
              <Label>{t("wrapped.v2.rhythm.busiestDay")}</Label>
              <div className="mt-2 font-display text-[36px] leading-none font-light">{tokens(busiest.tokens, 1)} tokens</div>
              <div className="mt-2 text-[13.5px] text-white/70">{busiest.project ? t("wrapped.v2.money.priciestSub", { date: fmtDay(busiest.date), project: projectName(busiest.project, redact, t) }) : fmtDay(busiest.date)}</div>
            </Tile>
          </In>
        )}
        <In i={6} className="text-[13px] text-white/55">
          {t("wrapped.v2.money.unpriced")}
        </In>
      </div>
    );
  }
  return (
    <div className="flex w-full flex-col gap-7">
      <In>
        <Kicker>
          {t("wrapped.v2.money.kicker")}
          {dev && <Chip>{dev}</Chip>}
        </Kicker>
      </In>
      <In i={1}>
        <div className="text-[20px] text-white/75">{t("wrapped.v2.money.lead", { context: ctx })}</div>
        <Big className="mt-2 block">{redact ? money(0, true) : <CountUp value={m.apiEquivalentUsd} format={(v) => usd(v, { decimals: 0 })} duration={1.6} />}</Big>
        {day > 0 && <div className="mt-3 text-[18px] text-white/75">{t("wrapped.v2.money.perDay", { v: money(day, redact) })}</div>}
      </In>
      {m.priciestDay && (
        <In i={4} className="max-w-[560px]">
          <Tile>
            <Label>{t("wrapped.v2.money.priciest")}</Label>
            <div className="mt-2 font-display text-[36px] leading-none font-light">{money(m.priciestDay.costUsd, redact)}</div>
            <div className="mt-2 text-[13.5px] text-white/70">{t("wrapped.v2.money.priciestSub", { date: fmtDay(m.priciestDay.date), project: projectName(m.priciestDayProject, redact, t) })}</div>
          </Tile>
        </In>
      )}
      {m.cacheSavingsUsd > 0 && (
        <In i={6} className="flex items-center gap-2.5 text-[14px] text-white/65">
          <Glyph icon={PiggyBank} tint="#5ce1a6" />
          {t("wrapped.v2.money.cache", { v: money(m.cacheSavingsUsd, redact) })}
        </In>
      )}
    </div>
  );
}
export function moneyCard(w: YearWrapped, redact: boolean, t: TFunction): ShareSpec | null {
  const m = w.money;
  if (!m || !priced(w)) {
    const tok = yearTokens(w);
    if (!(tok > 0)) return null;
    const b = busiestDay(w);
    const tiles = b ? [{ label: t("wrapped.v2.rhythm.busiestDay"), value: tokens(b.tokens, 1), sub: fmtDay(b.date) }] : [];
    return { kicker: t("wrapped.v2.money.kicker"), lead: t("wrapped.v2.money.perDayLabel"), hero: tokens(perDay(tok, w.recap.activeDays), 1), unit: "tokens", tiles, note: t("wrapped.v2.money.unpriced"), tone: TONES.money };
  }
  const day = perDay(m.apiEquivalentUsd, w.recap.activeDays);
  const tiles = [];
  if (day > 0) tiles.push({ label: t("wrapped.v2.money.perDayLabel"), value: money(day, redact) });
  if (m.priciestDay) tiles.push({ label: t("wrapped.v2.money.priciest"), value: money(m.priciestDay.costUsd, redact), sub: fmtDay(m.priciestDay.date) });
  if (m.cacheSavingsUsd > 0) tiles.push({ label: t("wrapped.v2.money.cacheLabel"), value: money(m.cacheSavingsUsd, redact, true) });
  return { kicker: t("wrapped.v2.money.kicker"), lead: t("wrapped.v2.money.lead", { context: spanOf(w) }), hero: money(m.apiEquivalentUsd, redact), tiles, note: devicesNote(w, t), tone: TONES.money };
}

/* ─────────────── 3 你的 AI 团队 ─────────────── */
const ROLE_TINT: Record<StaffRole, string> = { main: "#ffd166", priciest: "#ff7aa8", fastest: "#5ce1e6", rookie: "#5ce1a6" };
export function TeamSlide({ w }: PageProps) {
  const { t } = useTranslation();
  const models = useMemo(() => topModels(w.models), [w.models]);
  const cards = useMemo(() => staffPicks(models), [models]);
  const list = useMemo(() => debuts(models), [models]);
  const mix = useMemo(() => harnessMix(w), [w]);
  const c = w.concurrency;
  const main = cards.find((x) => x.roles.includes("main"));
  return (
    <div className="grid w-full gap-8 lg:grid-cols-[1.35fr_1fr]">
      <div className="flex flex-col gap-6">
        <In>
          <Kicker>{t("wrapped.v2.team.kicker")}</Kicker>
        </In>
        {main && (
          <In i={1}>
            <div className="text-[18px] text-white/75">{t("wrapped.v2.team.lead", { context: spanOf(w) })}</div>
            <div className="mt-1 font-display text-[clamp(44px,6.5vw,88px)] leading-none font-light">{shortModel(main.model.model)}</div>
          </In>
        )}
        <div className="grid grid-cols-2 gap-3 xl:grid-cols-4">
          {cards.map((card, i) => (
            <motion.div key={card.model.model} initial={{ opacity: 0, y: 24, rotate: i % 2 ? 2 : -2 }} animate={{ opacity: 1, y: 0, rotate: 0 }} transition={{ ...spring.bouncy, delay: 0.3 + i * 0.12 }}>
              <Tile className="flex h-full flex-col gap-2 !p-4">
                <div className="flex flex-wrap gap-1.5">
                  {card.roles.map((r) => (
                    <span key={r} className="rounded-full px-2.5 py-0.5 text-[11.5px] font-semibold text-[#160d28]" style={{ background: ROLE_TINT[r] }}>
                      {t(`wrapped.v2.team.roles.${r}`)}
                    </span>
                  ))}
                </div>
                <div className="flex items-center gap-1.5">
                  {card.model.harnesses.slice(0, 3).map((h) => (
                    <HarnessLogo key={h} harness={h} size={18} />
                  ))}
                </div>
                <div className="line-clamp-2 font-display text-[18px] leading-tight [overflow-wrap:anywhere]" title={card.model.model}>
                  {shortModel(card.model.model)}
                </div>
                <div className="mt-auto flex flex-col gap-0.5 text-[12px] text-white/65">
                  <span>{t("wrapped.v2.team.req", { n: int(card.model.requests) })}</span>
                  {card.model.speed != null && <span>{t("wrapped.v2.team.speed", { n: Math.round(card.model.speed) })}</span>}
                </div>
              </Tile>
            </motion.div>
          ))}
        </div>
        {mix.length > 0 && (
          <In i={6}>
            <div className="mb-2">
              <Label>{t("wrapped.v2.team.mix")}</Label>
            </div>
            <div className="flex h-3.5 overflow-hidden rounded-full bg-white/10">
              {mix.map((m, i) => (
                <motion.span key={m.label} style={{ background: m.color }} initial={{ width: 0 }} animate={{ width: `${m.share * 100}%` }} transition={{ ...spring.smooth, delay: 0.7 + i * 0.06 }} />
              ))}
            </div>
            <div className="mt-2.5 flex flex-wrap gap-x-4 gap-y-1.5 text-[13px] text-white/75">
              {mix.map((m) => (
                <span key={m.label} className="flex items-center gap-1.5">
                  {m.harness ? <HarnessLogo harness={m.harness} size={16} /> : <span className="size-2.5 rounded-full" style={{ background: m.color }} />}
                  {m.label} <span className="text-white/50 tabular-nums">{pct(m.share)}</span>
                </span>
              ))}
            </div>
          </In>
        )}
        {c && c.peakSessions > 1 && (
          <In i={8} className="flex flex-wrap items-center gap-x-3 gap-y-1">
            <Glyph icon={Zap} tint="#ffd166" />
            <span className="font-display text-[24px]">{t("wrapped.v2.team.peak", { n: c.peakSessions })}</span>
            {c.peakMs != null && <span className="text-[13px] text-white/55">{t("wrapped.v2.team.peakAt", { date: fmtDate(c.peakMs), time: clock(c.peakMs) })}</span>}
            <LocalChip w={w} />
          </In>
        )}
      </div>
      {list.length > 1 && (
        <In i={4} className="self-center">
          <div className="mb-3">
            <Label>{t("wrapped.v2.team.debuts")}</Label>
          </div>
          <ol className="relative flex flex-col gap-3 border-l border-white/20 pl-5">
            {list.map((m, i) => (
              <motion.li key={m.model} className="relative" initial={{ opacity: 0, x: -10 }} animate={{ opacity: 1, x: 0 }} transition={{ ...spring.smooth, delay: 0.6 + i * 0.08 }}>
                <span className="absolute top-[7px] -left-[25px] size-2.5 rounded-full ring-2 ring-[#120c22]" style={{ background: RAINBOW[i % 8] }} />
                <div className="flex items-baseline justify-between gap-4">
                  <span className="truncate font-mono text-[14px]" title={m.model}>
                    {shortModel(m.model)}
                  </span>
                  <span className="shrink-0 text-[12.5px] text-white/55 tabular-nums">{fmtDate(m.firstUsedMs)}</span>
                </div>
              </motion.li>
            ))}
          </ol>
        </In>
      )}
    </div>
  );
}
function harnessMix(w: YearWrapped) {
  const rows = w.recap.byHarness.filter((b) => b.requests > 0);
  const total = rows.reduce((a, b) => a + b.requests, 0);
  if (!total) return [];
  const sorted = [...rows].sort((a, b) => b.requests - a.requests);
  const top = sorted.slice(0, 5).map((b) => ({ label: harnessMeta(b.harness).short, harness: b.harness, color: harnessMeta(b.harness).color, share: b.requests / total }));
  const rest = sorted.slice(5).reduce((a, b) => a + b.requests, 0);
  return rest ? [...top, { label: "…", harness: null, color: "rgba(255,255,255,0.35)", share: rest / total }] : top;
}
export function teamCard(w: YearWrapped, _redact: boolean, t: TFunction): ShareSpec | null {
  const cards = staffPicks(topModels(w.models));
  if (!cards.length) return null;
  const main = cards.find((x) => x.roles.includes("main")) ?? cards[0];
  const c = w.concurrency;
  const tiles = cards
    .filter((x) => x !== main)
    .flatMap((card) => card.roles.map((r) => ({ label: t(`wrapped.v2.team.roles.${r}`), value: shortModel(card.model.model) })))
    .slice(0, 3);
  if (c && c.peakSessions > 1) tiles.push({ label: localLabel(w, t("wrapped.v2.team.peakLabel"), t), value: String(c.peakSessions) });
  return {
    kicker: t("wrapped.v2.team.kicker"),
    lead: t("wrapped.v2.team.lead", { context: spanOf(w) }),
    hero: shortModel(main.model.model),
    stack: harnessMix(w).map((m) => ({ label: m.label, share: m.share, color: m.color })),
    tiles,
    tone: TONES.team,
  };
}

/* ─────────────── 4 AI 替你干的活 ─────────────── */
const workCalls = (w: YearWrapped) => w.tools?.totalCalls || w.autonomy?.toolCalls || 0;
export function WorkSlide({ w, redact }: PageProps) {
  const { t } = useTranslation();
  const total = workCalls(w);
  if (total <= 0) return null;
  const a = w.autonomy;
  const per = a && a.prompts > 0 ? a.toolCalls / a.prompts : null;
  const run = a?.longestRun ?? null;
  const d = run ? hm(run.activeMs) : null;
  const cmds = w.tools?.topCommands.slice(0, 3) ?? [];
  return (
    <div className="grid w-full items-center gap-10 md:grid-cols-[1.15fr_1fr]">
      <div className="flex flex-col gap-6">
        <In>
          <Kicker>
            {t("wrapped.v2.work.kicker")}
            <LocalChip w={w} />
          </Kicker>
        </In>
        <In i={1}>
          <div className="text-[20px] text-white/75">{t("wrapped.v2.work.lead", { context: spanOf(w, true) })}</div>
          <div className="mt-2 flex flex-wrap items-baseline gap-x-3">
            <Big className="text-[clamp(56px,9vw,128px)]">
              <CountUp value={total} />
            </Big>
            <span className="text-[22px] whitespace-nowrap text-white/70">{t("wrapped.v2.work.unit")}</span>
          </div>
          {per != null && <div className="mt-3 text-[18px] text-white/80">{t("wrapped.v2.work.perPrompt", { n: per.toFixed(1) })}</div>}
        </In>
        {cmds.length > 0 && (
          <In i={3}>
            <div className="mb-2.5">
              <Label>{t("wrapped.v2.work.commands")}</Label>
            </div>
            <div className="flex flex-wrap gap-2">
              {cmds.map((c, i) => (
                <motion.span key={c.name} className="rounded-xl bg-black/30 px-3.5 py-2 font-mono text-[16px] ring-1 ring-white/15" initial={{ opacity: 0, scale: 0.7 }} animate={{ opacity: 1, scale: 1 }} transition={{ ...spring.bouncy, delay: 0.5 + i * 0.07 }}>
                  $ {c.name} <span className="text-[13px] text-white/50">×{int(c.count)}</span>
                </motion.span>
              ))}
            </div>
          </In>
        )}
      </div>
      <div className="flex flex-col gap-4">
        {run && d && (
          <In i={4}>
            <Tile>
              <Label>{t("wrapped.v2.work.run")}</Label>
              <div className="mt-2 font-display text-[40px] leading-none font-light">{t("wrapped.v2.work.runTime", { h: d.h, m: d.m })}</div>
              <div className="mt-2.5 flex min-w-0 items-center gap-2 text-[13.5px] text-white/70">
                <HarnessLogo harness={run.harness} size={18} />
                <span>{t("wrapped.v2.work.runSub", { steps: int(run.toolCalls), project: projectName(run.projectName, redact, t), date: fmtDate(run.startedMs) })}</span>
              </div>
            </Tile>
          </In>
        )}
        {a && (
          <In i={6} className="flex items-center gap-2.5 text-[16px] text-white/80">
            <Glyph icon={Hand} tint="#ffb38a" />
            {a.interruptedTurns > 0 ? t("wrapped.v2.work.interrupted", { n: a.interruptedTurns }) : t("wrapped.v2.work.interruptedNone")}
          </In>
        )}
      </div>
    </div>
  );
}
export function workCard(w: YearWrapped, redact: boolean, t: TFunction): ShareSpec | null {
  const total = workCalls(w);
  if (total <= 0) return null;
  const a = w.autonomy;
  const run = a?.longestRun;
  const d = run ? hm(run.activeMs) : null;
  const tiles = [];
  if (a && a.prompts > 0) tiles.push({ label: t("wrapped.v2.labels.perPrompt"), value: (a.toolCalls / a.prompts).toFixed(1) });
  if (run && d) tiles.push({ label: t("wrapped.v2.work.run"), value: t("wrapped.v2.work.runTime", { h: d.h, m: d.m }), sub: projectName(run.projectName, redact, t) });
  if (a) tiles.push({ label: t("wrapped.v2.labels.interrupted"), value: int(a.interruptedTurns) });
  return {
    kicker: t("wrapped.v2.work.kicker"),
    lead: t("wrapped.v2.work.lead", { context: spanOf(w, true) }),
    hero: int(total),
    unit: t("wrapped.v2.work.unit"),
    chips: (w.tools?.topCommands ?? []).slice(0, 3).map((c) => `$ ${c.name} ×${int(c.count)}`),
    tiles,
    note: localNote(w, t),
    tone: TONES.work,
  };
}

/* ─────────────── 5 代码 ─────────────── */
export function CodeSlide({ w, redact }: PageProps) {
  const { t } = useTranslation();
  const c = w.code;
  if (!c || c.linesAdded <= 0) return null;
  const langs = shares(c.languages, 7);
  const top = c.topProjects[0];
  return (
    <div className="flex w-full flex-col gap-7">
      <In>
        <Kicker>
          {t("wrapped.v2.code.kicker")}
          <LocalChip w={w} />
        </Kicker>
      </In>
      <In i={1}>
        <div className="text-[20px] text-white/75">{t("wrapped.v2.code.lead")}</div>
        <div className="mt-2 flex flex-wrap items-baseline gap-x-3">
          <Big className="text-[#b8ffd4]">
            <CountUp value={c.linesAdded} />
          </Big>
          <span className="text-[22px] text-white/70">{t("wrapped.v2.code.unit")}</span>
        </div>
        <div className="mt-3 text-[13.5px] text-white/55">
          {t("wrapped.v2.code.files", { f: int(c.files) })} · {t("wrapped.v2.code.hint")}
        </div>
      </In>
      {langs.length > 0 && (
        <In i={3} className="max-w-[860px]">
          <div className="mb-2">
            <Label>{t("wrapped.v2.code.langs")}</Label>
          </div>
          <div className="flex h-4 overflow-hidden rounded-full">
            {langs.map((l, i) => (
              <motion.span key={l.name} style={{ background: RAINBOW[l.other ? 8 : i] }} initial={{ width: 0 }} animate={{ width: `${l.share * 100}%` }} transition={{ ...spring.smooth, delay: 0.5 + i * 0.07 }} />
            ))}
          </div>
          <div className="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-[13px] text-white/75">
            {langs.map((l, i) => (
              <span key={l.name} className="flex items-center gap-1.5">
                <span className="size-2.5 rounded-full" style={{ background: RAINBOW[l.other ? 8 : i] }} />
                {l.other ? t("wrapped.v2.team.other") : l.name} <span className="text-white/50 tabular-nums">{pct(l.share)}</span>
              </span>
            ))}
          </div>
        </In>
      )}
      {top && (
        <In i={5} className="max-w-[460px]">
          <Tile>
            <Label>{t("wrapped.v2.code.project")}</Label>
            <div className="mt-2 truncate font-display text-[28px] leading-tight">{projectName(top.name, redact, t)}</div>
            <div className="mt-1 text-[13px] text-white/60">{t("wrapped.v2.code.lines", { n: int(top.count) })}</div>
          </Tile>
        </In>
      )}
    </div>
  );
}
export function codeCard(w: YearWrapped, redact: boolean, t: TFunction): ShareSpec | null {
  const c = w.code;
  if (!c || c.linesAdded <= 0) return null;
  const top = c.topProjects[0];
  return {
    kicker: t("wrapped.v2.code.kicker"),
    lead: t("wrapped.v2.code.lead"),
    hero: int(c.linesAdded),
    unit: t("wrapped.v2.code.unit"),
    stack: shares(c.languages, 7).map((l, i) => ({ label: l.other ? t("wrapped.v2.team.other") : l.name, share: l.share, color: RAINBOW[l.other ? 8 : i] })),
    tiles: top ? [{ label: t("wrapped.v2.code.project"), value: projectName(top.name, redact, t), sub: t("wrapped.v2.code.lines", { n: int(top.count) }) }] : [],
    note: localNote(w, t),
    tone: TONES.code,
  };
}

/* ─────────────── 8 互相等待 ─────────────── */
export function WaitSlide({ w }: PageProps) {
  const { t } = useTranslation();
  const x = w.waiting;
  if (!x || x.youWaitedMs + x.agentWaitedMs <= 0) return null;
  const you = x.youWaitedMs / 3_600_000;
  const ag = x.agentWaitedMs / 3_600_000;
  const max = Math.max(you, ag, 1e-9);
  const lw = hm(x.longestAgentWaitMs);
  return (
    <div className="flex w-full flex-col items-center gap-8 text-center">
      <In>
        <Kicker>
          {t("wrapped.v2.wait.kicker")}
          <LocalChip w={w} />
        </Kicker>
      </In>
      <div className="grid w-full max-w-[860px] grid-cols-2 items-end">
        {[
          { label: t("wrapped.v2.wait.you"), h: you, color: "#6bb8ff", icon: User },
          { label: t("wrapped.v2.wait.agent"), h: ag, color: "#ff7aa8", icon: Bot },
        ].map((s, i) => (
          <div key={s.label} className={cn("flex flex-col gap-3", i === 0 ? "items-end pr-3" : "items-start pl-3")}>
            <In i={1 + i * 2} className={cn("flex flex-col", i === 0 ? "items-end" : "items-start")}>
              <Glyph icon={s.icon} tint={s.color} />
              <div className="mt-2 text-[14px] text-white/70">{s.label}</div>
              <div className="mt-1 font-display text-[clamp(44px,6vw,76px)] leading-none font-light">
                <CountUp value={Math.round(s.h)} delay={0.3 + i * 0.2} />
                <span className="ml-1 text-[18px] text-white/60">h</span>
              </div>
            </In>
            <div className={cn("flex h-9 w-full", i === 0 ? "justify-end" : "justify-start")}>
              <motion.span className="h-full" style={{ background: s.color, borderRadius: i === 0 ? "999px 0 0 999px" : "0 999px 999px 0" }} initial={{ width: 0 }} animate={{ width: `${(s.h / max) * 100}%` }} transition={{ ...spring.smooth, delay: 0.6 + i * 0.15 }} />
            </div>
          </div>
        ))}
      </div>
      <In i={5} className="max-w-[640px] font-display text-[24px] leading-snug font-light">
        {waitVerdict(you, ag, t)}
      </In>
      {x.longestAgentWaitMs > 0 && (
        <In i={6} className="flex items-center gap-2.5 text-[14.5px] text-white/65">
          <Glyph icon={Hourglass} tint="#ff9fc0" />
          {t("wrapped.v2.wait.longest", { h: lw.h, m: lw.m })}
        </In>
      )}
    </div>
  );
}
function waitVerdict(you: number, ag: number, t: TFunction) {
  const diff = Math.round(Math.abs(ag - you));
  return diff < 1 ? t("wrapped.v2.wait.even") : ag > you ? t("wrapped.v2.wait.agentMore", { h: diff }) : t("wrapped.v2.wait.youMore", { h: diff });
}
export function waitCard(w: YearWrapped, _r: boolean, t: TFunction): ShareSpec | null {
  const x = w.waiting;
  if (!x || x.youWaitedMs + x.agentWaitedMs <= 0) return null;
  const you = x.youWaitedMs / 3_600_000;
  const ag = x.agentWaitedMs / 3_600_000;
  return {
    kicker: t("wrapped.v2.wait.kicker"),
    hero: `${Math.round(you)}h : ${Math.round(ag)}h`,
    sub: [waitVerdict(you, ag, t)],
    tiles: [
      { label: t("wrapped.v2.wait.you"), value: t("wrapped.v2.wait.hours", { h: Math.round(you) }) },
      { label: t("wrapped.v2.wait.agent"), value: t("wrapped.v2.wait.hours", { h: Math.round(ag) }) },
    ],
    note: localNote(w, t),
    tone: TONES.wait,
  };
}
