import type { WrappedSession, YearWrapped } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { Brain, CalendarRange, Flame, Moon, Network, Sun } from "lucide-react";
import { motion } from "motion/react";
import { useMemo, useState } from "react";
import { useWindowActive } from "@/hooks";
import { useTranslation } from "react-i18next";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { cn } from "@/lib/cn";
import { int, pct, tokens, totalTokens } from "@/lib/format";
import { spring } from "@/lib/motion";
import { personaText } from "@/lib/recapText";
import { useSessionRidge, useWrappedRhythm } from "./hooks";
import { multiDevice, perDay, personaPalette, phrasesWorth, starField, topHabit } from "./model";
import { unmask } from "./reveal";
import type { PosterSpec, ShareSpec } from "./shareCard";
import { Big, clock, Glyph, Label, LocalChip, localLabel, localNote, money, priced, projectName, ScanPending, spanOf, TONES, type PageProps } from "./story";
import { CountUp, fmtDate, fmtDay, hm, In, Kicker, lang, quote, Tile } from "./ui";
import { Ridge, StarField } from "./visuals";

const fact = (w: YearWrapped, name: string) => w.sessionFacts?.find((f) => f.name === name)?.count ?? 0;
const hoursText = (ms: number, t: TFunction) => {
  const { h, m } = hm(ms);
  return t("wrapped.mountain.hours", { h, m });
};

/* ─────────────── 6 屎山 ─────────────── */
export function MountainSlide({ w, redact }: PageProps) {
  const { t } = useTranslation();
  // longestSessions[0] is ranked by active time; recap.longestSession is the v1 wall-clock pick (v2.1)
  const top = w.longestSessions[0];
  // context per request of that session (this device); no visual when the requests carry no context size
  const ridge = useSessionRidge(top, useWindowActive()).data;
  // the log-based sessions come with the background transcript scan (0.26.2)
  if (!top) return w.transcriptsPending ? <ScanPending w={w} kicker={t("wrapped.mountain.kicker")} /> : null;
  const others = w.longestSessions.slice(1, 3);
  const subagents = fact(w, "subagent_spawn");
  return (
    <div className="grid w-full items-center gap-10 md:grid-cols-[1fr_0.95fr]">
      <div className="flex flex-col gap-5">
        <In>
          <Kicker>
            {t("wrapped.mountain.kicker")}
            <LocalChip w={w} />
          </Kicker>
        </In>
        <In i={1}>
          <div className="text-[16px] text-white/70">{t("wrapped.mountain.lead")}</div>
          <div className="mt-1 font-display text-[clamp(48px,7.5vw,96px)] leading-none font-light">{hoursText(top.durationMs, t)}</div>
        </In>
        <In i={2}>
          <div className="text-[19px] leading-snug">“{redact ? projectName(top.projectName, true, t) : (top.title ?? projectName(top.projectName, false, t))}”</div>
          <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[13.5px] text-white/65">
            <HarnessLogo harness={top.harness} size={18} />
            <span>{projectName(top.projectName, redact, t)}</span>
            <span>· {fmtDate(top.startedMs)}</span>
          </div>
        </In>
        <In i={3} className="flex flex-wrap gap-2">
          {[t("wrapped.v2.mountain.requests", { n: int(top.requests) }), ...(top.costUsd > 0 ? [money(top.costUsd, redact)] : []), `${tokens(top.tokens)} tokens`].map((s) => (
            <span key={s} className="rounded-full bg-white/10 px-3 py-1.5 text-[13px] ring-1 ring-white/10">
              {s}
            </span>
          ))}
        </In>
        <In i={4} className="flex flex-wrap gap-x-6 gap-y-3">
          {top.compactions > 0 && (
            <span className="flex items-center gap-2.5 text-[16px]">
              <Glyph icon={Brain} tint="#ffcf99" />
              {t("wrapped.v2.mountain.amnesia", { n: top.compactions })}
            </span>
          )}
          {subagents > 0 && (
            <span className="flex items-center gap-2.5 text-[16px]">
              <Glyph icon={Network} tint="#ffcf99" />
              {t("wrapped.v2.mountain.subagents", { n: int(subagents) })}
            </span>
          )}
        </In>
        {others.length > 0 && (
          <In i={5}>
            <div className="mt-1 text-[12px] font-semibold tracking-[0.16em] text-white/50 uppercase">{t("wrapped.mountain.runnersUp")}</div>
            <div className="mt-2 flex flex-col gap-1.5">
              {others.map((s) => (
                <SessionRow key={s.sessionId} s={s} redact={redact} />
              ))}
            </div>
          </In>
        )}
      </div>
      {ridge ? (
        <div className="flex flex-col gap-2">
          <Ridge points={ridge} className="h-[min(38vh,300px)] w-full" />
          <div className="text-[12px] text-white/50">{t("wrapped.v2.mountain.ridge")}</div>
        </div>
      ) : (
        <div className="hidden md:block" />
      )}
    </div>
  );
}
export function mountainCard(w: YearWrapped, redact: boolean, t: TFunction): ShareSpec | null {
  const top = w.longestSessions[0];
  if (!top) return null;
  const subagents = fact(w, "subagent_spawn");
  return {
    kicker: t("wrapped.mountain.kicker"),
    lead: t("wrapped.mountain.lead"),
    hero: hoursText(top.durationMs, t),
    sub: [redact ? projectName(top.projectName, true, t) : `“${top.title ?? projectName(top.projectName, false, t)}”`],
    tiles: [
      { label: t("wrapped.v2.labels.requests"), value: int(top.requests) },
      ...(redact || !(top.costUsd > 0) ? [] : [{ label: t("wrapped.v2.labels.cost"), value: money(top.costUsd, false) }]),
      { label: t("wrapped.v2.labels.amnesia"), value: `${top.compactions}×` },
      ...(subagents ? [{ label: t("wrapped.v2.labels.subagents"), value: int(subagents) }] : []),
    ].slice(0, 4),
    note: localNote(w, t),
    tone: TONES.mountain,
  };
}

function SessionRow({ s, redact }: { s: WrappedSession; redact: boolean }) {
  const { t } = useTranslation();
  const { h, m } = hm(s.durationMs);
  return (
    <div className="flex items-center gap-3 rounded-2xl bg-white/[0.07] px-3 py-2 text-[13px]">
      <HarnessLogo harness={s.harness} size={20} />
      <span className="min-w-0 flex-1 truncate">{redact ? projectName(s.projectName, true, t) : (s.title ?? projectName(s.projectName, false, t))}</span>
      <span className="shrink-0 text-white/60 tabular-nums">
        {h}h{String(m).padStart(2, "0")} · {s.compactions}×
      </span>
    </div>
  );
}

/* ─────────────── 7 你说的话 ─────────────── */
export function WordsSlide({ w, redact }: PageProps) {
  const { t } = useTranslation();
  const [shown, setShown] = useState<Set<string>>(new Set());
  const top = topHabit(w.habits);
  if (!top) return w.transcriptsPending ? <ScanPending w={w} kicker={t("wrapped.v2.words.kicker")} /> : null;
  const phrases = redact ? [] : phrasesWorth(w.topPhrases).slice(0, 8);
  const s = w.swearing;
  const thanks = w.habits.find((h) => h.name === "thanks")?.count ?? 0;
  return (
    <div className="grid w-full items-start gap-10 md:grid-cols-[1.1fr_1fr]">
      <div className="flex flex-col gap-5">
        <In>
          <Kicker>
            {t("wrapped.v2.words.kicker")}
            <LocalChip w={w} />
          </Kicker>
        </In>
        <In i={1}>
          <div className="text-[20px] text-white/75">{t("wrapped.v2.words.lead", { context: spanOf(w, true) })}</div>
          <div className="mt-2 flex flex-wrap items-baseline gap-x-3">
            <Big>
              <CountUp value={top.count} />
            </Big>
            <span className="text-[24px] text-white/80">{t(`wrapped.habits.names.${top.name}`, { defaultValue: top.name })}</span>
          </div>
          <div className="mt-3 text-[14px] text-white/60">{t("wrapped.phrase.sub", { d: perDay(top.count, w.recap.activeDays).toFixed(1) })}</div>
        </In>
        {phrases.length > 0 && (
          <In i={3}>
            <div className="mb-2.5">
              <Label>{t("wrapped.v2.words.phrases")}</Label>
            </div>
            <div className="flex flex-wrap gap-2">
              {phrases.map((p, i) => (
                <motion.span key={p.name} className={cn("rounded-full bg-white/[0.12] px-3.5 py-1.5 ring-1 ring-white/15", i === 0 ? "text-[18px]" : "text-[14px]")} initial={{ opacity: 0, scale: 0.7 }} animate={{ opacity: 1, scale: 1 }} transition={{ ...spring.bouncy, delay: 0.5 + i * 0.05 }}>
                  {quote(p.name)} <span className="text-[12px] text-white/55 tabular-nums">×{int(p.count)}</span>
                </motion.span>
              ))}
            </div>
          </In>
        )}
        {thanks >= 20 && (
          <In i={4} className="text-[14px] text-white/70">
            {t("wrapped.habits.polite", { n: Math.max(1, Math.round(w.prompts / thanks)) })}
          </In>
        )}
      </div>
      <In i={4} className="flex flex-col gap-3 md:pt-10">
        <div className="flex items-baseline gap-2">
          <span className="font-display text-[56px] leading-none font-light text-[#ff9a9a]">
            <CountUp value={s.total} delay={0.5} />
          </span>
          <span className="text-[16px] text-white/70">{s.total ? t("wrapped.swear.total") : t("wrapped.swear.none")}</span>
        </div>
        {!redact && s.top.length > 0 && (
          <div className="flex flex-wrap gap-2">
            {s.top.map((x) => {
              const open = shown.has(x.name);
              return (
                <button key={x.name} type="button" title={t("wrapped.swear.tap")} onClick={() => setShown((p) => new Set(p).add(x.name))} className={cn("flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-[15px] ring-1 transition-colors", open ? "bg-white text-[#7a0f1e] ring-white" : "bg-black/25 ring-white/20 hover:bg-black/35")}>
                  <span className="font-display font-semibold">{open ? unmask(x.name) : x.name}</span>
                  <span className={cn("text-[12px] tabular-nums", open ? "text-[#7a0f1e]/60" : "text-white/55")}>×{x.count}</span>
                </button>
              );
            })}
          </div>
        )}
        {s.angriestDay && (
          <div className="flex items-center gap-2.5 text-[13px] text-white/65">
            <Glyph icon={Flame} tint="#ff7a7a" />
            {t("wrapped.swear.angriest")} · {fmtDay(s.angriestDay)} · {t("wrapped.swear.angriestCount", { n: s.angriestDayCount })}
          </div>
        )}
      </In>
    </div>
  );
}
export function wordsCard(w: YearWrapped, redact: boolean, t: TFunction): ShareSpec | null {
  const top = topHabit(w.habits);
  if (!top) return null;
  return {
    kicker: t("wrapped.v2.words.kicker"),
    lead: t("wrapped.v2.words.lead", { context: spanOf(w, true) }),
    hero: int(top.count),
    unit: t(`wrapped.habits.names.${top.name}`, { defaultValue: top.name }),
    chips: redact ? [] : phrasesWorth(w.topPhrases)
      .slice(0, 6)
      .map((p) => `${quote(p.name)}×${int(p.count)}`),
    tiles: [
      { label: t("wrapped.habits.prompts"), value: int(w.prompts) },
      { label: t("wrapped.share.card.swear"), value: int(w.swearing.total) },
    ],
    note: localNote(w, t),
    tone: TONES.words,
  };
}

/* ─────────────── 9 作息 ─────────────── */
const byHourOf = (w: YearWrapped) => Array.from({ length: 24 }, (_, h) => w.recap.rhythm.filter((c) => c.hour === h).reduce((a, c) => a + c.requests, 0));
/** The highlighted bar and the label come from the same numbers (peakHour counts prompts, the chart requests). */
const peakOf = (w: YearWrapped, byHour: number[]) => (byHour.some((v) => v > 0) ? byHour.indexOf(Math.max(...byHour)) : (w.peakHour ?? 0));
const weekLabel = (date: string) => fmtDay(date).replace(/星期.|,? \w+day/, "").trim();

export function RhythmSlide({ w }: PageProps) {
  const { t } = useTranslation();
  const latest = w.latestNightPromptMs ?? w.recap.latestNightMs;
  const byHour = byHourOf(w);
  const max = Math.max(1, ...byHour);
  const peak = peakOf(w, byHour);
  const wk = w.busiestWeek;
  // the star field (all devices, the year's range); the hour bars stand in while it loads or when it is empty
  const rhythm = useWrappedRhythm(w.year, true).data;
  const stars = useMemo(() => (rhythm ? starField(rhythm) : null), [rhythm]);
  return (
    <div className="flex w-full flex-col gap-7">
      <In>
        <Kicker>{t("wrapped.v2.rhythm.kicker")}</Kicker>
      </In>
      <div className="grid items-end gap-8 md:grid-cols-[auto_1fr]">
        <In i={1}>
          <div className="text-[18px] text-white/75">{t("wrapped.v2.rhythm.lead")}</div>
          <div className="mt-1 flex items-baseline gap-3">
            <Big>
              <CountUp value={w.recap.longestStreakDays} />
            </Big>
            <span className="text-[22px] text-white/70">{t("wrapped.v2.rhythm.unit")}</span>
          </div>
        </In>
        <In i={3}>
          <div className="flex items-baseline justify-between">
            <span className="text-[14px] text-white/70">{t("wrapped.night.peak")}</span>
            <span className="font-display text-[24px]">{t("wrapped.night.peakAt", { h: peak })}</span>
          </div>
          {stars ? (
            <>
              <StarField grid={stars} className="mt-2 w-full" />
              <div className="mt-1 text-[12px] text-white/50">{t("wrapped.v2.rhythm.stars")}</div>
            </>
          ) : (
            <>
          <div className="mt-2 flex h-[110px] items-end gap-[4px]">
            {byHour.map((v, h) => (
              <motion.div key={h} className={cn("flex-1 rounded-t-[5px]", h === peak ? "bg-[#ffd166]" : "bg-white/25")} initial={{ height: 0 }} animate={{ height: `${Math.max(3, (v / max) * 100)}%` }} transition={{ ...spring.smooth, delay: 0.5 + h * 0.02 }} />
            ))}
          </div>
          <div className="mt-1 flex justify-between text-[11px] text-white/45 tabular-nums">
            {[0, 6, 12, 18, 23].map((h) => (
              <span key={h}>{String(h).padStart(2, "0")}</span>
            ))}
          </div>
            </>
          )}
        </In>
      </div>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
        {latest && (
          <In i={5}>
            <Tile className="h-full">
              <div className="flex items-center gap-2.5">
                <Glyph icon={Moon} tint="#a99bff" />
                <Label>{t("wrapped.night.latest")}</Label>
              </div>
              <div className="mt-2 font-display text-[34px] leading-none font-light tabular-nums">{clock(latest)}</div>
              <div className="mt-1.5 text-[12.5px] text-white/60">{fmtDate(latest, true)}</div>
              {/* request times until the transcript scan gives the prompt times (0.26.2) */}
              {w.transcriptsPending && <div className="mt-1.5 text-[12px] text-white/45">{t("wrapped.v2.pending.rhythm")}</div>}
            </Tile>
          </In>
        )}
        {wk && (
          <In i={6}>
            <Tile className="h-full">
              <div className="flex items-center gap-2.5">
                <Glyph icon={CalendarRange} tint="#8fb8ff" />
                <Label>{t("wrapped.v2.rhythm.busiestWeek")}</Label>
              </div>
              <div className="mt-2 font-display text-[22px]">{t("wrapped.v2.rhythm.weekOf", { date: weekLabel(wk.date) })}</div>
              <div className="mt-1 text-[12.5px] text-white/60">{t("wrapped.v2.rhythm.weekSub", { n: int(wk.requests), t: tokens(wk.tokens) })}</div>
            </Tile>
          </In>
        )}
        {w.weekendShare != null && (
          <In i={7}>
            <Tile className="h-full">
              <div className="flex items-center gap-2.5">
                <Glyph icon={Sun} tint="#ffd166" />
                <Label>{t("wrapped.v2.labels.weekend")}</Label>
              </div>
              <div className="mt-2 font-display text-[34px] leading-none font-light">{pct(w.weekendShare)}</div>
              <div className="mt-1.5 text-[12.5px] text-white/60">{t("wrapped.v2.rhythm.weekend", { p: pct(w.weekendShare) })}</div>
            </Tile>
          </In>
        )}
      </div>
    </div>
  );
}
export function rhythmCard(w: YearWrapped, _r: boolean, t: TFunction): ShareSpec {
  const latest = w.latestNightPromptMs ?? w.recap.latestNightMs;
  const byHour = byHourOf(w);
  const peak = peakOf(w, byHour);
  const tiles = [{ label: t("wrapped.v2.labels.peakHour"), value: t("wrapped.night.peakAt", { h: peak }) }];
  if (latest) tiles.push({ label: t("wrapped.v2.labels.latest"), value: clock(latest) });
  if (w.weekendShare != null) tiles.push({ label: t("wrapped.v2.labels.weekend"), value: pct(w.weekendShare) });
  if (w.busiestWeek) tiles.push({ label: t("wrapped.v2.rhythm.busiestWeek"), value: weekLabel(w.busiestWeek.date) });
  return {
    kicker: t("wrapped.v2.rhythm.kicker"),
    lead: t("wrapped.v2.rhythm.lead"),
    hero: String(w.recap.longestStreakDays),
    unit: t("wrapped.v2.rhythm.unit"),
    bars: { values: byHour, labels: byHour.map((_, h) => (h % 6 === 0 ? String(h).padStart(2, "0") : null)), hi: peak },
    tiles,
    tone: TONES.rhythm,
  };
}

/* ─────────────── 10 人格揭晓 ─────────────── */
const AXES = ["autonomy", "hours", "parallel", "verbosity"] as const;
const HI: Record<(typeof AXES)[number], string> = { autonomy: "A", hours: "N", parallel: "M", verbosity: "V" };

export interface PersonaCopy {
  code: string;
  name: string;
  roast: string;
  axes: { id: (typeof AXES)[number]; score: number; hiWins: boolean; value: number | null; hi: string; lo: string; valueText: string | null }[];
}
export function personaCopy(w: YearWrapped, t: TFunction): PersonaCopy {
  const p = w.personaV2;
  if (!p) {
    const old = personaText(w.recap.persona, t);
    return { code: "", name: old.title, roast: old.description, axes: [] };
  }
  const axes = AXES.map((id) => {
    const a = p.axes.find((x) => x.id === id);
    const value = a?.value ?? null;
    const v = value == null ? null : id === "autonomy" ? value.toFixed(1) : id === "verbosity" ? Math.round(value).toLocaleString(lang()) : pct(value);
    return {
      id,
      score: a?.score ?? 0.5,
      hiWins: (a?.letter ?? "") === HI[id],
      value,
      hi: t(`wrapped.v2.persona.axes.${id}.hi`),
      lo: t(`wrapped.v2.persona.axes.${id}.lo`),
      valueText: v == null ? null : t(`wrapped.v2.persona.axes.${id}.value`, { v }),
    };
  });
  // the roast's numbers come from this user's own axes (tool calls per prompt, characters per prompt)
  const val = (id: string) => p.axes.find((x) => x.id === id)?.value;
  const steps = val("autonomy");
  const chars = val("verbosity");
  const roast = t(`wrapped.v2.persona.types.${p.code}.roast`, {
    defaultValue: "",
    steps: steps == null ? "—" : Math.round(steps).toLocaleString(lang()),
    chars: chars == null ? "—" : Math.round(chars).toLocaleString(lang()),
  });
  return { code: p.code, name: t(`wrapped.v2.persona.types.${p.code}.name`, { defaultValue: p.code }), roast, axes };
}

/** The letters' gradient in the persona palette (night = cool violet/cyan, day = warm coral/amber). */
const shineOf = (code: string) => {
  const [a, b, c] = personaPalette(code).colors;
  return `linear-gradient(90deg, ${b}, ${a}, ${c}, ${b})`;
};

/** Static glow layers behind the code: more for hands-off and many agents, fewer for terse. One fade-in. */
function PersonaGlow({ code }: { code: string }) {
  const { colors, layers } = personaPalette(code);
  const spots = [
    { x: "50%", y: "50%", w: "130%", h: "190%" },
    { x: "18%", y: "40%", w: "70%", h: "150%" },
    { x: "82%", y: "62%", w: "70%", h: "150%" },
    { x: "50%", y: "0%", w: "100%", h: "120%" },
  ];
  return (
    <motion.div aria-hidden className="pointer-events-none absolute inset-0 -z-10" initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ duration: 1.4, delay: 0.2 }}>
      {spots.slice(0, layers).map((s, i) => (
        <span key={i} className="absolute -translate-x-1/2 -translate-y-1/2 rounded-full blur-2xl" style={{ left: s.x, top: s.y, width: s.w, height: s.h, background: `radial-gradient(closest-side, ${colors[i % 3]}55, transparent)` }} />
      ))}
    </motion.div>
  );
}

export function PersonaSlide({ w }: PageProps) {
  const { t } = useTranslation();
  const p = personaCopy(w, t);
  return (
    <div className="mx-auto flex w-full max-w-[820px] flex-col items-center text-center">
      <In>
        <Kicker>{t("wrapped.v2.persona.kicker")}</Kicker>
      </In>
      {p.code && (
        <div className="relative mt-5 flex gap-[0.08em] font-display text-[clamp(64px,11vw,140px)] leading-none font-bold">
          <PersonaGlow code={p.code} />
          {[...p.code].map((ch, i) => (
            <motion.span key={i} className="wb-shine inline-block" style={{ backgroundImage: shineOf(p.code) }} initial={{ opacity: 0, y: 40, rotateX: 90 }} animate={{ opacity: 1, y: 0, rotateX: 0 }} transition={{ ...spring.bouncy, delay: 0.25 + i * 0.18 }}>
              {ch}
            </motion.span>
          ))}
        </div>
      )}
      <motion.div className="mt-3 font-display text-[clamp(34px,5.5vw,64px)] leading-tight font-semibold" initial={{ opacity: 0, scale: 0.85 }} animate={{ opacity: 1, scale: 1 }} transition={{ ...spring.gentle, delay: p.code ? 1.05 : 0.2 }}>
        {p.name}
      </motion.div>
      {p.roast && (
        <In i={p.code ? 10 : 3} className="mt-3 max-w-[640px] text-[17px] leading-relaxed text-white/80">
          {p.roast}
        </In>
      )}
      {p.axes.length > 0 && (
        <div className="mt-8 flex w-full max-w-[640px] flex-col gap-4 text-left">
          {p.axes.map((a, i) => (
            <In key={a.id} i={11 + i}>
              <div className="flex items-center justify-between text-[13.5px]">
                <span className={a.hiWins ? "font-semibold text-white" : "text-white/50"}>{a.hi}</span>
                <span className="text-[12px] text-white/55">{a.valueText ?? t("wrapped.v2.persona.noData")}</span>
                <span className={!a.hiWins ? "font-semibold text-white" : "text-white/50"}>{a.lo}</span>
              </div>
              <div className="relative mt-1.5 h-2 rounded-full bg-white/15">
                <motion.span className="absolute top-1/2 size-4 -translate-x-1/2 -translate-y-1/2 rounded-full bg-[#ffd166] shadow-[0_0_0_4px_rgb(255_209_102/0.25)]" initial={{ left: "50%" }} animate={{ left: `${(1 - a.score) * 100}%` }} transition={{ ...spring.bouncy, delay: 1.4 + i * 0.12 }} />
              </div>
            </In>
          ))}
          {multiDevice(w.devices) && (
            <In i={15} className="text-center text-[11.5px] text-white/45">
              {localNote(w, t)}
            </In>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * The poster (v2.1): what people brag about. Total tokens, then the API-equivalent value (or tokens per active day
 * when money is hidden); requests, active days, the longest session, peak concurrent agents; the persona name as a
 * badge only.
 */
export function posterSpec(w: YearWrapped, redact: boolean, t: TFunction, ring?: number[] | null): PosterSpec {
  // no persona (no capture data): a numbers-only poster, no badge
  const p = w.personaV2 ? personaCopy(w, t) : { code: "", name: "" };
  const r = w.recap;
  const tok = totalTokens(r.tokens);
  const value = w.money?.apiEquivalentUsd ?? r.costUsd;
  const tiles: PosterSpec["tiles"] = [
    { label: t("wrapped.v2.labels.requests"), value: int(r.requests) },
    { label: t("wrapped.v2.labels.days"), value: int(r.activeDays) },
  ];
  const top = w.longestSessions[0];
  if (top) {
    const d = hm(top.durationMs);
    tiles.push({ label: localLabel(w, t("wrapped.v2.poster.longest"), t), value: `${d.h}h ${String(d.m).padStart(2, "0")}m` });
  }
  if (w.concurrency && w.concurrency.peakSessions > 1) tiles.push({ label: localLabel(w, t("wrapped.v2.poster.peak"), t), value: String(w.concurrency.peakSessions) });
  // light or imported-only users miss the session tiles: fill up to 4 with numbers every user has
  if (tiles.length < 4 && r.longestStreakDays > 1) tiles.push({ label: t("wrapped.v2.labels.streak"), value: int(r.longestStreakDays) });
  if (tiles.length < 4 && r.sessions > 0) tiles.push({ label: t("wrapped.v2.labels.sessions"), value: int(r.sessions) });
  return {
    kicker: t("wrapped.v2.poster.kicker", { year: w.year }),
    code: p.code,
    badge: p.name,
    hero: tokens(tok, 2),
    unit: t("wrapped.v2.poster.unit"),
    second: redact || !priced(w) ? t("wrapped.v2.poster.perDay", { t: tokens(perDay(tok, r.activeDays), 1) }) : t("wrapped.v2.poster.value", { v: money(value, false) }),
    tiles: tiles.slice(0, 4),
    ...(p.code ? { palette: personaPalette(p.code).colors, glow: personaPalette(p.code).layers } : {}),
    ring: ring ?? null,
  };
}
