import type { WrappedSession, YearWrapped } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { Brain, CalendarRange, Flame, Moon, Network, Sun } from "lucide-react";
import { motion } from "motion/react";
import { useMemo, useState } from "react";
import { useWindowActive } from "@/hooks";
import { useTranslation } from "react-i18next";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { cn } from "@/lib/cn";
import { int, pct, tokens } from "@/lib/format";
import { spring } from "@/lib/motion";
import { personaText } from "@/lib/recapText";
import { useSessionRidge } from "./hooks";
import { purchasingPower, focusHours, measuredCode, perDay, personaPalette, phrasesWorth, starField, wordHighlight } from "./model";
import { unmask } from "./reveal";
import type { PosterSpec, ShareSpec } from "./shareCard";
import { openingMetric, Big, clock, Glyph, Label, LocalChip, localNote, money, projectName, spanOf, TONES, type PageProps } from "./story";
import { CountUp, fmtDate, fmtDay, hm, In, Kicker, lang, quote, Tile } from "./ui";
import { Messages, objectName } from "./Scenes";
import { collectible, posterAmount } from "./collection";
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
  const { points: ridge, partial } = useSessionRidge(top, useWindowActive());
  // the log-based sessions come with the background transcript scan (0.26.2)
  if (!top) return null;
  const others = w.longestSessions.slice(1, 3);
  const folded = w.mostCompactedSessions[0];
  const subagents = fact(w, "subagent_spawn");
  return (
    <div className={cn("grid w-full items-center gap-10 [&>*]:min-w-0", (ridge || others.length) && "md:grid-cols-[1fr_0.95fr]")}>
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
          <div className="line-clamp-2 break-words text-[19px] leading-snug">“{redact ? projectName(top.projectName, true, t) : (top.title ?? projectName(top.projectName, false, t))}”</div>
          <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[13.5px] text-white/65">
            <HarnessLogo harness={top.harness} size={18} />
            <span className="max-w-full truncate">{projectName(top.projectName, redact, t)}</span>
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
        {folded && folded.compactions >= 3 && folded.userTurns > 0 && folded.requests > 0 && (
          <p className="text-[15px] leading-relaxed text-[#ffd8b5]">
            {t("wrapped.v2.folded", { date: fmtDate(folded.startedMs), n: int(folded.compactions), turns: int(folded.userTurns), calls: int(folded.requests) })}
          </p>
        )}
        {others.length > 0 && (
          <In i={5}>
            <div className="mt-1 text-[12px] font-semibold tracking-[0.16em] text-white/50 uppercase">{t("wrapped.mountain.runnersUp")}</div>
            <div className="mt-2 flex flex-col gap-1.5">
              {others.map((s) => (
                <SessionRow key={s.harness+s.sessionId} s={s} redact={redact} />
              ))}
            </div>
          </In>
        )}
      </div>
      {ridge ? (
        <div className="flex flex-col gap-2">
          <Ridge points={ridge} className="h-[min(38vh,300px)] w-full" />
          <div className="text-[12px] text-white/50">{t(partial ? "wrapped.v2.ridgeStart" : "wrapped.v2.mountain.ridge")}</div>
        </div>
      ) : others.length ? (
        <figure className="grid gap-5">
          <figcaption className="text-sm text-white/80">{t("wrapped.v2.loading.sessions")}</figcaption>
          {w.longestSessions.map(s => <div key={s.harness + s.sessionId}>
            <div className="mb-2 flex items-center gap-2 text-sm"><HarnessLogo harness={s.harness} size={18} />
              {fmtDate(s.startedMs)}<span className="ml-auto">{hoursText(s.durationMs,t)}</span>
            </div>
            <div className="wb-track"><div style={{background:"#ffbb86",width:Math.min(100,100*s.durationMs/Math.max(1,top.durationMs))+"%"}} /></div>
          </div>)}
        </figure>
      ) : null}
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
  const top = wordHighlight(w);
  if (!top) return null;
  const phrases = phrasesWorth(w.topPhrases).slice(0, 8);
  const s = w.swearing;
  const thanks = w.habits.find((h) => h.name === "thanks")?.count ?? 0;
  return (
    <div className={cn("grid w-full items-center gap-10", phrases.length > 0 && "md:grid-cols-[1.1fr_1fr]")}>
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
            <span className="text-[24px] text-white/80">{top.name ? t(`wrapped.habits.names.${top.name}`, { defaultValue: top.name }) : t("wrapped.habits.prompts")}</span>
          </div>
          <div className="mt-3 text-[14px] text-white/60">{t("wrapped.phrase.sub", { d: perDay(top.count, w.recap.activeDays).toFixed(1) })}</div>
        </In>
        {thanks >= 20 && (
          <In i={4} className="text-[14px] text-white/70">
            {t("wrapped.habits.polite", { n: Math.max(1, Math.round(w.prompts / thanks)) })}
          </In>
        )}

        <In i={4} className="flex flex-col gap-3">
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
      {phrases.length > 0 && <div className="min-w-0 self-center">
        <Label>{t("wrapped.v2.words.phrases")}</Label>
        <Messages phrases={phrases} hide={redact} />
      </div>}
    </div>
  );
}
export function wordsCard(w: YearWrapped, redact: boolean, t: TFunction): ShareSpec | null {
  const top = wordHighlight(w);
  if (!top) return null;
  return {
    kicker: t("wrapped.v2.words.kicker"),
    lead: t("wrapped.v2.words.lead", { context: spanOf(w, true) }),
    hero: int(top.count),
    unit: top.name ? t(`wrapped.habits.names.${top.name}`, { defaultValue: top.name }) : t("wrapped.habits.prompts"),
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
  const focus = focusHours(byHour);
  const max = Math.max(1, ...byHour);
  const peak = peakOf(w, byHour);
  const wk = w.busiestWeek;
  // The peak, three-hour window, chart and share card use the same cells.
  const rhythm = w.recap.rhythm;
  const stars = useMemo(() => (rhythm ? starField(rhythm) : null), [rhythm]);
  const darkSlots = stars?.flat().filter(v => v === 0).length;
  return (
    <div className="flex w-full flex-col gap-[clamp(12px,2.4vh,28px)]">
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
          {focus && (
            <p className="mb-2 text-[16px] text-[#ffdfa2]">
              {t("wrapped.v2.focusHours", { start: String(focus.start).padStart(2, "0") + ":00", end: String(focus.end).padStart(2, "0") + ":00", share: pct(focus.share) })}
            </p>
          )}
          <div className="flex items-baseline justify-between">
            <span className="text-[14px] text-white/70">{t("wrapped.night.peak")}</span>
            <span className="font-display text-[24px]">{t("wrapped.night.peakAt", { h: peak })}</span>
          </div>
          {stars ? (
            <>
              <StarField grid={stars} className="mt-2 w-full" />
              <div className="mt-1 text-[13px] text-white/70">{darkSlots != null && darkSlots <= 24
                ? t("wrapped.v2.quietSlots", { n: darkSlots })
                : t("wrapped.v2.rhythm.stars")}</div>
            </>
          ) : (
            <>
          <div className="mt-2 flex h-[110px] items-end gap-[4px]">
            {byHour.map((v, h) => (
              <motion.div key={h} className={cn("flex-1 rounded-t-[5px]", h === peak ? "bg-[#ffd166]" : "bg-white/25")} initial={{ height: 0 }} animate={{ height: `${Math.max(3, (v / max) * 100)}%` }} transition={{ ...spring.smooth, delay: 0.12 + h * 0.009 }} />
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
            <Tile className="h-full !p-4">
              <div className="flex items-center gap-2.5">
                <Glyph icon={Moon} tint="#a99bff" />
                <Label>{t("wrapped.night.latest")}</Label>
              </div>
              <div className="mt-2 font-display text-[34px] leading-none font-light tabular-nums">{clock(latest)}</div>
              <div className="mt-1.5 text-[12.5px] text-white/60">{fmtDate(latest, true)}</div>
            </Tile>
          </In>
        )}
        {wk && (
          <In i={6}>
            <Tile className="h-full !p-4">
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
            <Tile className="h-full !p-4">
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
  if (!measuredCode(p)) {
    return {
      code: "",
      name: t("wrapped.v2.persona.partial"),
      roast: t("wrapped.v2.persona.incomplete"),
      axes: axes.filter((a) => a.value != null),
    };
  }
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
    <motion.div aria-hidden className="pointer-events-none absolute inset-0 -z-10" initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ duration: 0.6 }}>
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
        <div className="relative mt-3 flex gap-[0.08em] font-display text-[clamp(64px,min(11vw,15vh),140px)] leading-none font-bold">
          <PersonaGlow code={p.code} />
          {[...p.code].map((ch, i) => (
            <motion.span key={i} className="wb-shine inline-block" style={{ backgroundImage: shineOf(p.code) }} initial={{ opacity: 0, y: 40, rotateX: 90 }} animate={{ opacity: 1, y: 0, rotateX: 0 }} transition={{ ...spring.bouncy, delay: 0.04 + i * 0.065 }}>
              {ch}
            </motion.span>
          ))}
        </div>
      )}
      <motion.div className="mt-2 font-display text-[clamp(34px,min(5.5vw,7.5vh),64px)] leading-tight font-semibold" initial={{ opacity: 0, scale: 0.85 }} animate={{ opacity: 1, scale: 1 }} transition={{ ...spring.gentle, delay: p.code ? 0.23 : 0.04 }}>
        {p.name}
      </motion.div>
      {p.roast && (
        <In i={p.code ? 10 : 3} className="mt-2 max-w-[680px] text-[17px] leading-relaxed text-balance text-white/80">
          {p.roast}
        </In>
      )}
      {p.axes.length > 0 && (
        <div className="mt-6 flex w-full max-w-[640px] flex-col gap-3.5 text-left">
          {p.axes.map((a, i) => (
            <In key={a.id} i={11 + i}>
              <div className="flex items-center justify-between text-[13.5px]">
                <span className={a.hiWins ? "font-semibold text-white" : "text-white/50"}>{a.hi}</span>
                <span className="text-[12px] text-white/55">{a.valueText}</span>
                <span className={!a.hiWins ? "font-semibold text-white" : "text-white/50"}>{a.lo}</span>
              </div>
              <div className="relative mt-1.5 h-2 rounded-full bg-white/15">
                <motion.span className="absolute top-1/2 size-4 -translate-x-1/2 -translate-y-1/2 rounded-full bg-[#ffd166] shadow-[0_0_0_4px_rgb(255_209_102/0.25)]" initial={{ left: "50%" }} animate={{ left: `${(1 - a.score) * 100}%` }} transition={{ ...spring.bouncy, delay: 0.24 + i * 0.04 }} />
              </div>
            </In>
          ))}
          <In i={15} className="text-center text-[12px] text-white/60">
            {[localNote(w, t), p.axes.some((a) => a.id === "hours" || a.id === "parallel") && t("wrapped.v2.persona.scope")].filter(Boolean).join(" · ")}
          </In>
        </div>
      )}
    </div>
  );
}

/** The private variant never passes a price, object or message to the painter. */
export function posterSpec(w: YearWrapped, redact: boolean, t: TFunction, ring?: number[] | null, figure?: HTMLImageElement): PosterSpec {
  const zh = lang() === "zh-CN";
  const metric = openingMetric(w, t);
  const edition = collectible(measuredCode(w.personaV2));
  const power = !redact && w.money ? purchasingPower(w.money.apiEquivalentUsd) : null;
  const memento = power ? {
    item: power.item, count: power.count,
    text: (zh ? "按 API 价约合 " : "At API rates ≈ ") + objectName(power.item, power.count)
      + (power.extra ? " + " + objectName(power.extra.item, power.extra.count) : ""),
    extra: power.extra ? { item: power.extra.item, count: power.extra.count } : undefined,
  } : null;
  return {
    edition, figure, memento, zh, ring, canCompare: !!purchasingPower(w.money?.apiEquivalentUsd ?? 0),
    title: edition ? t(`wrapped.v2.persona.types.${edition.code}.name`) : (zh ? "我的编程年轮" : "My year in code"),
    line: edition ? (zh ? edition.zh : edition.en)
      : !w.recap.activeDays ? t("wrapped.v2.recorded") : (zh ? "写下代码的 " + int(w.recap.activeDays) + " 天" : int(w.recap.activeDays) + " days of coding"),
    unit: metric.unit, ...posterAmount(metric.value, zh),
  };
}
