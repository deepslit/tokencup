import { reportDate } from "../lib/reportTime.ts";
import type { Harness, YearWrapped } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { Bot, Hand, Hourglass, PiggyBank, User, Zap } from "lucide-react";
import { motion } from "motion/react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { cn } from "@/lib/cn";
import { int, pct, tokens, totalTokens, usd } from "@/lib/format";
import { spring } from "@/lib/motion";
import { useWrappedHeatmap } from "./hooks";
import { timeCapsule, capturedLate, multiDevice, openingDays, perDay, ringRays, shares, shortSpan } from "./model";
import type { ShareSpec, Tone } from "./shareCard";
import { Chip, CountUp, fmtDate, fmtDay, hm, In, Kicker, lang, Tile } from "./ui";
import { PriceScene, Projects } from "./Scenes";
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
export const clock = (ms: number) => reportDate(ms).toLocaleTimeString(lang(), { hour: "2-digit", minute: "2-digit", hour12: false });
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
export function useYearActivity(year: number, enabled = true, generation?: number) {
  const h = useWrappedHeatmap(year, enabled, generation);
  return useMemo(() => {
    if (!h.data) return null;
    const r = ringRays(h.data, year);
    return { capsule: timeCapsule(h.data, year), rays: r.active >= 7 ? r.rays : null, half: r.half, days: openingDays(h.data, year) };
  }, [h.data, year]);
}

/** Some transcript imports only provide messages or tool counts. */
export function openingMetric(w: YearWrapped, t: TFunction) {
  const r = w.recap;
  const total = yearTokens(w);
  if (total > 0) return { value: total, unit: t("wrapped.v2.open.unit"), lead: t("wrapped.v2.open.lead"), format: (v: number) => tokens(v, 2) };
  const choices: [number, string][] = [
    [r.requests, t("wrapped.v2.labels.requests")],
    [w.prompts, t("wrapped.habits.prompts")],
    [w.tools?.totalCalls || w.autonomy?.toolCalls || 0, t("wrapped.v2.labels.steps")],
    [w.code?.linesAdded ?? 0, t("wrapped.v2.code.unit")],
    [r.sessions || w.longestSessions.length, t("wrapped.v2.labels.sessions")],
    [r.activeDays, t("wrapped.v2.labels.days")],
  ];
  const [value, unit] = choices.find(([n]) => n > 0) ?? choices[0];
  return { value, unit, lead: t("wrapped.v2.recorded"), format: int };
}

function openingFacts(w: YearWrapped, t: TFunction, unit: string) {
  return [
    { label: t("wrapped.v2.labels.requests"), value: w.recap.requests },
    { label: t("wrapped.v2.labels.days"), value: w.recap.activeDays },
  ].filter(f => f.value > 0 && f.label !== unit).map(f => ({ label: f.label, value: int(f.value) }));
}

export function OpenSlide({ w }: PageProps) {
  const { t } = useTranslation();
  const metric = openingMetric(w, t);
  const activity = useYearActivity(w.year, true, w.generatedMs);
  const r = w.recap;
  const dev = devicesNote(w, t);
  const half = activity?.half;
  const capsule = activity?.capsule;
  const first = r.firstEventMs != null ? fmtDate(r.firstEventMs) : activity?.days && fmtDay(activity.days.first.date);
  return (
    <div className={cn("grid w-full items-center gap-8",activity?.rays ? "md:grid-cols-[1fr_minmax(0,420px)]" : "mx-auto max-w-3xl")}>
    <div className="flex flex-col gap-7">
      <In>
        <Kicker>
          {t("wrapped.v2.open.kicker", { context: spanOf(w) })}
          {dev && <Chip>{dev}</Chip>}
        </Kicker>
      </In>
      <In i={1}>
        <div className="text-[20px] text-white/75">{metric.lead}</div>
        <div className="mt-2 flex flex-wrap items-baseline gap-x-4">
          <Big>
            <CountUp value={metric.value} format={metric.format} duration={0.8} />
          </Big>
          <span className="text-[22px] text-white/70">{metric.unit}</span>
        </div>
      </In>
      <In i={3} className="flex flex-wrap gap-x-10 gap-y-3">
        {openingFacts(w, t, metric.unit).map(({ value: v, label: l }) => (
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
        {first && t("wrapped.v2.open.first", { date: first })}
      </In>
    </div>
      {activity?.rays ? (
        <figure className="mx-auto w-full max-w-[420px]">
          <YearRing rays={activity.rays} year={w.year} className="w-full" />
          {capsule ? (
            <figcaption className="mt-2 text-center text-[15px] text-white/80">
              {t("wrapped.v2.capsule", { date: fmtDay(capsule.date), n: capsule.n })}
            </figcaption>
          ) : half && (
            <figcaption className="mt-2 text-center text-[15px] text-white/80">
              {t("wrapped.v2.concentration", { count: half.count, active: half.active, share: pct(half.share) })}
            </figcaption>
          )}
        </figure>
      ) : null}
    </div>
  );
}
export function openCard(w: YearWrapped, redact: boolean, t: TFunction): ShareSpec {
  const r = w.recap;
  const metric = openingMetric(w, t);
  return {
    kicker: t("wrapped.v2.open.kicker", { context: spanOf(w) }),
    lead: metric.lead,
    hero: metric.format(metric.value),
    unit: metric.unit,
    tiles: [
      ...openingFacts(w, t, metric.unit),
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
    <div className="wb-scene">
      <div className="flex min-w-0 flex-col gap-6">
        <In>
          <Kicker>
            {t("wrapped.v2.money.kicker")}
            {dev && <Chip>{dev}</Chip>}
          </Kicker>
        </In>
        <In i={1}>
          <div className="text-[20px] text-white/75">{t("wrapped.v2.money.lead", { context: ctx })}</div>
          <Big className="wb-amount mt-2 block">{redact ? money(0, true) : <CountUp value={m.apiEquivalentUsd} format={(v) => usd(v, { decimals: 0 })} duration={0.74} />}</Big>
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
      <PriceScene money={m} hide={redact} />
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

/* ─────────────── 4 AI 替你干的活 ─────────────── */
const workCalls = (w: YearWrapped) => w.tools?.totalCalls || w.autonomy?.toolCalls || 0;
export function WorkSlide({ w, redact }: PageProps) {
  const { t } = useTranslation();
  const total = workCalls(w);
  if (total <= 0) return null;
  const a = w.autonomy;
  const per = a && a.prompts > 0 ? a.toolCalls / a.prompts : null;
  const run = a?.longestRun ?? null;
  const equivalent = run && a && a.prompts >= 20 && per && per >= 0.1 && run.toolCalls >= 10
    ? Math.round(run.toolCalls / per) : 0;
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
                <motion.span key={c.name} className="rounded-xl bg-black/30 px-3.5 py-2 font-mono text-[16px] ring-1 ring-white/15" initial={{ opacity: 0, scale: 0.7 }} animate={{ opacity: 1, scale: 1 }} transition={{ ...spring.bouncy, delay: 0.14 + i * 0.035 }}>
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
              {equivalent >= 3 && <p className="mt-2 text-[14px] text-[#ffdcaa]">{t("wrapped.v2.equivalent", { n: int(equivalent) })}</p>}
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
  const projects = c.topProjects.filter(p => p.count > 0);
  return (
    <div className={projects.length ? "wb-scene" : "w-full"}>
      <div className="flex min-w-0 flex-col gap-6">
        <In>
          <Kicker>
            {t("wrapped.v2.code.kicker")}
            <LocalChip w={w} />
          </Kicker>
        </In>
        <In i={1}>
          <div className="text-[20px] text-white/75">{t("wrapped.v2.code.lead")}</div>
          <div className="mt-2 flex flex-wrap items-baseline gap-x-3">
            <Big className="wb-amount text-[#b8ffd4]">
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
                <motion.span key={l.name} style={{ background: RAINBOW[l.other ? 8 : i] }} initial={{ width: 0 }} animate={{ width: `${l.share * 100}%` }} transition={{ ...spring.smooth, delay: 0.14 + i * 0.035 }} />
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
      </div>
      {projects.length > 0 && <Projects projects={projects} hide={redact} />}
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
              <motion.span className="h-full" style={{ background: s.color, borderRadius: i === 0 ? "999px 0 0 999px" : "0 999px 999px 0" }} initial={{ width: 0 }} animate={{ width: `${(s.h / max) * 100}%` }} transition={{ ...spring.smooth, delay: 0.14 + i * 0.035 }} />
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
