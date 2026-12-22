import { reportDate } from "../lib/reportTime.ts";
import type { YearWrapped } from "@tokencup/contract";
import { ChevronLeft, ChevronRight, Crown, Orbit, Sparkles, Trophy, type LucideIcon } from "lucide-react";
import { motion } from "motion/react";
import { useReducedMotion } from "@/lib/motionPref";
import { useEffect, useState, type ReactNode } from "react";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { useWindowActive } from "@/hooks";
import { int, pct, tokens } from "@/lib/format";
import { copy as tr, label, modelLabel, prizes, req } from "./awards";
import {
  habitsOfYear,
  type HalfDays,
  contrast,
  dayIndex,
  order,
  reversal,
  roster,
  score,
  timeline,
  type Extras,
  type Metric,
  type Player,
} from "./lineup";
import { bgOf, clock, LocalChip } from "./story";
import { fmtDate, In, Kicker, lang } from "./ui";
import type { ShareSpec, Tone } from "./shareCard";

const tones: Record<string, Tone> = {
  portrait: ["#41319d", "#265872", "#ffcf81"],
  team: ["#344cb1", "#0c756f", "#ac86ff"],
  race: ["#b23e56", "#482687", "#ffb955"],
  eras: ["#27459e", "#60338b", "#68e6f8"],
  depth: ["#16695b", "#244582", "#ffe49d"],
  medals: ["#964922", "#68264d", "#ffc34f"],
  duel: ["#394dba", "#a83355", "#9ae2fa"],
};
const gold = "#ffd383",
  mint = "#79efce",
  pink = "#ff9eaf";
const ink = [gold, mint, pink, "#87c7ff", "#c2adff", "#fbba83", "#c5ed85", "#fe98db"];
const scope = (p: Player) => (p.harness ? tr("编程工具", "Coding tools") : tr("主要模型", "Featured models"));
const ratio = (n: number) => n.toLocaleString(lang(), { maximumFractionDigits: 2 }) + "×";
const metrics = (by: Metric) =>
  ({
    requests: tr("请求次数", "Requests"),
    sessions: tr("会话数", "Sessions"),
    output: tr("输出 tokens", "Output tokens"),
    depth: tr("平均每场请求", "Requests / session"),
    length: tr("每次输出", "Output / request"),
    cost: tr("API 等价费用", "API value"),
  })[by];
const value = (p: Player, key: Metric) =>
  key === "output"
    ? tokens(p.output, 2)
    : key === "depth"
      ? score(p, key).toLocaleString(lang(), { maximumFractionDigits: 1 })
      : int(Math.round(score(p, key)));
const tile = (label: string, value: string, sub?: string) => ({ label, value, sub });
function shield(p: Player, size = 28) {
  const family = p.key.split("-")[0].toLowerCase();
  const aliases = { claude: "claude", gpt: "codex", gemini: "gemini", kimi: "kimi", deepseek: "dsh" } as const;
  const h = p.harness ?? (Object.hasOwn(aliases, family) ? aliases[family as keyof typeof aliases] : null);
  return h ? <HarnessLogo harness={h} size={size} title={label(p)} /> : <Orbit size={size} strokeWidth={1.6} className="shrink-0" />;
}

/** Etched rim, two ribbon tails and an individual line glyph for each prize. */
function Insignia({ icon: Icon, color }: { icon: LucideIcon; color: string }) {
  return (
    <span className="wb-insignia" style={{ color }} aria-hidden="true">
      <svg viewBox="0 0 72 84" fill="none">
        <path d="M19 48 9 79l13-5 8 8 7-29m16-5 10 31-13-5-8 8-7-29" stroke="currentColor" fill="currentColor" fillOpacity=".16" />
        <circle cx="36" cy="35" r="32" stroke="currentColor" strokeWidth="1.5" fill="#130e24" fillOpacity=".7" />
        <circle cx="36" cy="35" r="28" stroke="currentColor" strokeDasharray="1 3" strokeWidth="2" opacity=".75" />
        <circle cx="36" cy="35" r="23.5" stroke="currentColor" strokeOpacity=".5" fill="currentColor" fillOpacity=".14" />
      </svg>
      <Icon size={26} strokeWidth={1.65} />
    </span>
  );
}

function Board({ title, children, end }: { title: string; children: ReactNode; end?: ReactNode }) {
  return (
    <div className="wb-lineup">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <Kicker>{title}</Kicker>
        {end}
      </div>
      {children}
    </div>
  );
}

function Race({ result }: { result: NonNullable<ReturnType<typeof reversal>> }) {
  const reduced = useReducedMotion();
  const visible = useWindowActive();
  const [mode, setMode] = useState<Metric | null>(null);
  const { first, winner, by, players } = result;
  const animate = !reduced;
  const metric = mode ?? (animate ? "requests" : by);
  useEffect(() => {
    if (!visible || mode !== null || !animate) return;
    const timer = window.setTimeout(() => setMode(by), 1700);
    return () => window.clearTimeout(timer);
  }, [animate, visible, mode, by]);
  const featured = [...new Set([first, winner, ...players])].slice(0, 5);
  const sorted = order(featured, metric);
  return (
    <Board
      title={tr("排名大反转", "The switch-up") + "  /  " + scope(first)}
      end={
        <div className="wb-toggle">
          {(["requests", by] as const).map((key) => (
            <button type="button" key={key} aria-pressed={metric === key} onClick={() => setMode(key)}>
              {metrics(key)}
            </button>
          ))}
        </div>
      }
    >
      <div className="grid items-center gap-7 md:grid-cols-[0.85fr_1.15fr]">
        <In>
          <p className="wb-eyebrow">
            {tr("你最常用的是 ", "Most requests · ")}
            {label(first)}
          </p>
          <h2>{tr("却被它反超了", "An unexpected winner")}</h2>
          <div className="wb-jumbo" style={{ color: mint }}>
            {ratio(result.ratio)}
          </div>
          <p className="wb-quote">
            {tr(
              label(winner) +
                " 只用了 " +
                label(first) +
                " " +
                pct(winner.requests / first.requests, 1) +
                " 的请求量，却在" +
                metrics(by) +
                "上领先。",
              label(winner) +
                " led on " +
                metrics(by).toLowerCase() +
                " with " +
                pct(winner.requests / first.requests, 1) +
                " as many requests as " +
                label(first) +
                ".",
            )}
          </p>
        </In>
        <div className="wb-tracks">
          {sorted.map((p, i) => (
            <motion.div key={p.key} layout={animate ? "position" : false} transition={{ duration: animate ? 0.48 : 0 }}>
              <div className="flex items-center gap-2">
                <span className="wb-rank">{i + 1}</span>
                {shield(p, 22)}
                <b className="min-w-0 truncate">{label(p)}</b>
                <span className="ml-auto shrink-0 font-display tabular-nums">{value(p, metric)}</span>
              </div>
              <div className="wb-track">
                <motion.div
                  initial={false}
                  animate={{ scaleX: score(p, metric) / score(sorted[0], metric) }}
                  transition={{ duration: animate ? 0.48 : 0 }}
                  style={{ background: p === winner ? mint : p === first ? gold : "#bcb7e2" }}
                />
              </div>
            </motion.div>
          ))}
        </div>
      </div>
    </Board>
  );
}

function Eras({ era, extras }: { era: ReturnType<typeof timeline>; extras: Extras | null }) {
  const { handoff: h, rows, veteran: v } = era;
  const [months, setMonths] = useState(false);
  const leaders = extras?.leaders.filter((m) => !!m) ?? [];
  const lo = Math.min(...rows.map((m) => m.firstUsedMs)),
    hi = Math.max(...rows.map((m) => m.lastUsedMs));
  const span = Math.max(1, hi - lo);
  const days = dayIndex(v.lastUsedMs) - dayIndex(v.firstUsedMs) + 1;
  const stamp = (ms: number) => fmtDate(ms) + (clock(ms) === "00:00" ? "" : " · " + clock(ms));
  const name = (m: string) => modelLabel(m);
  return (
    <Board
      title={tr("模型换代史", "Changing of the guard")}
      end={
        leaders.length > 1 && (
          <div className="wb-toggle">
            {[false, true].map((x) => (
              <button type="button" key={Number(x)} onClick={() => setMonths(x)} aria-pressed={x === months}>
                {x ? tr("月度主力", "Monthly leaders") : tr("出场时间", "Timeline")}
              </button>
            ))}
          </div>
        )
      }
    >
      <div className="grid items-center gap-7 md:grid-cols-[0.85fr_1.15fr]">
        <In>
          {h ? (
            <>
              <p className="wb-eyebrow">{tr("两次使用之间，只隔了", "Between the two models")}</p>
              <div className="wb-jumbo" style={{ color: mint }}>
                {h.gap < 36e5
                  ? Math.max(1, Math.round(h.gap / 60000)) + "m"
                  : h.gap < 864e5
                    ? (h.gap / 36e5).toFixed(1) + "h"
                    : (h.gap / 864e5).toFixed(1) + "d"}
              </div>
              {[h.from, h.to].map((m, i) => (
                <div key={m.model} className="mt-4">
                  <div className="text-sm text-white/75">
                    {i === 0 ? tr("最后使用", "Last use") : tr("首次登场", "First use")} · {stamp(i === 0 ? m.lastUsedMs : m.firstUsedMs)}
                  </div>
                  <div className="wb-name">{name(m.model)}</div>
                </div>
              ))}
            </>
          ) : (
            <>
              <p className="wb-eyebrow">{tr("相伴跨度最长", "Longest span")}</p>
              <h2>{name(v.model)}</h2>
              <div className="wb-jumbo" style={{ color: mint }}>
                {days}
                <small>{tr(" 天", " days")}</small>
              </div>
              <p className="wb-quote">
                {fmtDate(v.firstUsedMs)} — {fmtDate(v.lastUsedMs)} · {req(v.requests)}
              </p>
            </>
          )}
        </In>
        <div>
          {months ? (
            <div className="grid grid-cols-2 gap-2">
              {leaders.map((m) => (
                <div className="wb-month" key={m.month}>
                  <span>
                    {reportDate(2024, m.month, 1).toLocaleDateString(lang(), { month: "short" })} · {req(m.requests)}
                  </span>
                  <b>{name(m.name)}</b>
                </div>
              ))}
            </div>
          ) : (
            <div className="wb-eras">
              {rows.map((m, i) => (
                <div key={m.model}>
                  <div className="flex items-baseline justify-between gap-2">
                    <span className="truncate font-medium" title={m.model}>
                      {name(m.model)}
                    </span>
                    <span className="shrink-0 text-[12px] text-white/75">
                      {fmtDate(m.firstUsedMs)} — {fmtDate(m.lastUsedMs)}
                    </span>
                  </div>
                  <div className="wb-track">
                    <span
                      style={{
                        left: (100 * (m.firstUsedMs - lo)) / span + "%",
                        width: (100 * (m.lastUsedMs - m.firstUsedMs)) / span + "%",
                        background: ink[i % ink.length],
                      }}
                    />
                  </div>
                </div>
              ))}
            </div>
          )}
          <p className="mt-4 text-[12px] text-white/70">
            {months
              ? tr("按主要模型每月请求数评选，跳过空月与并列。", "Most requests among featured models. Ties and empty months omitted.")
              : tr("线段表示首次到末次使用的跨度，包含中途停用的日子。", "First to last recorded use, including days off.")}
          </p>
        </div>
      </div>
    </Board>
  );
}

function Depth({ data }: { data: NonNullable<ReturnType<typeof contrast>> }) {
  const { high, low, ranked, ratio: n } = data;
  const rows = [...ranked.slice(0, 3), ...(ranked.length > 3 ? [low] : [])];
  return (
    <Board title={tr("你的用人哲学", "Working styles") + "  /  " + scope(high)}>
      <div className="grid items-center gap-8 md:grid-cols-2">
        <In>
          <p className="wb-eyebrow">{tr("同一场会话里", "In a single session")}</p>
          <h2>{label(high)}</h2>
          <div className="wb-jumbo" style={{ color: gold }}>
            {ratio(n)}
          </div>
          <p className="wb-quote">
            {tr(
              "平均每场 " + value(high, "depth") + " 次请求，是 " + label(low) + " 的 " + ratio(n) + "。",
              value(high, "depth") + " requests per session, " + ratio(n) + " as many as " + label(low) + ".",
            )}
          </p>
        </In>
        <div className="wb-tracks">
          {rows.map((p) => (
            <div key={p.key}>
              <div className="flex items-center gap-2">
                {shield(p, 24)}
                <b className="truncate">{label(p)}</b>
                <span className="ml-auto shrink-0 text-sm text-white/75">
                  {int(p.sessions)} {tr("场", "sessions")}
                </span>
                <b>{value(p, "depth")}</b>
              </div>
              <div className="mt-3 flex gap-1" aria-hidden>
                {Array.from({ length: 32 }, (_, i) => (
                  <span
                    className="h-6 flex-1 rounded-sm"
                    key={i}
                    style={{
                      background:
                        i < Math.max(1, Math.round((32 * score(p, "depth")) / score(high, "depth")))
                          ? p === high
                            ? gold
                            : mint
                          : "#ffffff21",
                    }}
                  />
                ))}
              </div>
            </div>
          ))}
          <p className="text-xs text-white/75">
            {tr("每场请求数包含自动调用，按各工具记录的会话计算。", "Includes automated requests. Session boundaries vary by tool.")}
          </p>
        </div>
      </div>
    </Board>
  );
}
type Controls = {
  awardPage: number;
  setAwardPage: (i: number) => void;
  versusModels: boolean;
  setVersusModels: (active: boolean) => void;
};
type Item = {
  id: string;
  bg: string;
  render: (redact: boolean) => ReactNode;
  card: (redact: boolean) => { kind: "page"; spec: ShareSpec };
};
function chapter(id: string, render: Item["render"], card: (hide: boolean) => Omit<ShareSpec, "tone">): Item {
  return { id, bg: bgOf(tones[id]), render, card: (hide) => ({ kind: "page", spec: { ...card(hide), tone: tones[id] } }) };
}

export function showcase(w: YearWrapped, x: Extras | null, c: Controls, half?: HalfDays | null) {
  const { tools, models, detailed, entrants } = roster(w, x?.omitted);
  const leadTool = tools[0],
    leadModel = models[0];
  const leaders = [leadTool, leadModel].filter(Boolean);
  const mix = tools.slice(0, 5);
  const total = w.recap.requests;
  const peak = w.concurrency;
  const teamTitle = tr("年度最佳拍档", "Partners of the year");
  const team =
    leaders.length > 0 &&
    chapter(
      "team",
      () => (
        <Board
          title={teamTitle}
          end={
            peak &&
            peak.peakSessions > 1 && (
              <div className="text-sm text-white/80">
                {tr("最高同时活跃 ", "Peak parallel sessions · ")}
                {peak.peakSessions}
                {peak.peakMs ? " · " + fmtDate(peak.peakMs) + " " + clock(peak.peakMs) : ""}
                <LocalChip w={w} />
              </div>
            )
          }
        >
          <div className={leaders.length > 1 ? "grid gap-6 md:grid-cols-2" : "text-center"}>
            {leaders.map((p, i) => (
              <In i={i + 1} key={p.harness ?? "model"}>
                <div className="wb-winner" style={{ color: ink[i] }}>
                  <div className="flex items-center justify-center gap-2 text-sm font-bold">
                    <Crown size={20} />
                    {p.harness ? tr("最常用工具", "Most-used tool") : tr("主力模型", "Leading model")}
                  </div>
                  <div className="mt-4 flex h-11 items-center justify-center gap-2">
                    {p.harness ? (
                      shield(p, 42)
                    ) : detailed.find((m) => m.model === p.key)?.harnesses.length ? (
                      detailed.find((m) => m.model === p.key)?.harnesses.map((h) => <HarnessLogo key={h} harness={h} size={36} />)
                    ) : (
                      <Sparkles size={37} />
                    )}
                  </div>
                  <h2 className="text-white">{label(p)}</h2>
                  <div className="mt-3 text-lg font-medium">
                    {req(p.requests)} {total >= p.requests && " · " + pct(p.requests / total, 1)}
                  </div>
                </div>
              </In>
            ))}
          </div>
          {!!mix.length && (
            <div>
              <div className="mb-3 flex h-2.5 gap-0.5 overflow-hidden rounded-full bg-white/10" aria-hidden>
                {mix.map((p, i) => (
                  <span key={p.key} style={{ background: ink[i], width: (100 * p.requests) / Math.max(1, total) + "%" }} />
                ))}
              </div>
              <div className="flex flex-wrap gap-x-6 gap-y-2 text-sm">
                {mix.map((p, i) => (
                  <span key={p.key} className="inline-flex items-center gap-2">
                    <i className="size-2 rounded-full" style={{ background: ink[i] }} />
                    {label(p)} {pct(p.requests / Math.max(1, total), 1)}
                  </span>
                ))}
              </div>
            </div>
          )}
        </Board>
      ),
      () => ({
        kicker: teamTitle,
        hero: label(leaders[0]),
        lead: scope(leaders[0]),
        tiles: leaders.map((p) => tile(label(p), int(p.requests), metrics("requests"))),
        stack: mix.map((p, i) => ({ label: label(p), share: p.requests / Math.max(1, total), color: ink[i] })),
      }),
    );

  const r = reversal(tools, models);
  const race =
    r &&
    chapter(
      "race",
      () => <Race result={r} />,
      () => ({
        kicker: tr("排名大反转", "The switch-up"),
        lead: label(r.winner) + " / " + label(r.first),
        hero: ratio(r.ratio),
        unit: metrics(r.by),
        tiles: [r.first, r.winner].map((p) => tile(label(p), value(p, r.by), req(p.requests))),
      }),
    );
  const e = timeline(detailed);
  const era =
    e.rows.length >= 2 &&
    chapter(
      "eras",
      () => <Eras era={e} extras={x} />,
      () => {
        const main = e.handoff?.to ?? e.veteran;
        return {
          kicker: tr("模型换代史", "Changing of the guard"),
          hero: modelLabel(main.model),
          lead: e.handoff ? modelLabel(e.handoff.from.model) + " →" : tr("相伴跨度最长", "Longest span"),
          tiles: (e.handoff ? [e.handoff.from, e.handoff.to] : e.rows.slice(-4)).map((m) =>
            tile(modelLabel(m.model), fmtDate(m.firstUsedMs), tr("末次 ", "Last ") + fmtDate(m.lastUsedMs)),
          ),
        };
      },
    );
  const d = contrast(entrants) ?? contrast(models);
  const depth =
    d &&
    chapter(
      "depth",
      () => <Depth data={d} />,
      () => ({
        kicker: tr("你的用人哲学", "Working styles"),
        lead: label(d.high) + " / " + label(d.low),
        hero: ratio(d.ratio),
        unit: metrics("depth"),
        tiles: [d.high, d.low].map((p) => tile(label(p), value(p, "depth"), int(p.sessions) + " " + metrics("sessions"))),
      }),
    );

  const publicAwards = prizes(w, x, true);
  const personalAwards = prizes(w, x, false);
  const select = (hide: boolean) => {
    const all = hide ? publicAwards : personalAwards;
    const n = Math.ceil(all.length / 4);
    const index = Math.min(c.awardPage, n - 1);
    return { n, index, rows: all.slice(index * 4, index * 4 + 4) };
  };
  const ceremony = tr("年度颁奖礼", "Annual awards");
  const medals =
    select(true).rows.length > 0 &&
    chapter(
      "medals",
      (hide) => {
        const { n, index, rows } = select(hide);
        return (
          <Board
            title={ceremony}
            end={
              n > 1 && (
                <div className="wb-toggle">
                  <button
                    type="button"
                    aria-label={tr("上一组奖项", "Previous awards")}
                    onClick={() => c.setAwardPage((index + n - 1) % n)}
                  >
                    <ChevronLeft size={16} />
                  </button>
                  <span className="px-3 text-sm tabular-nums">
                    {index + 1} / {n}
                  </span>
                  <button type="button" aria-label={tr("下一组奖项", "Next awards")} onClick={() => c.setAwardPage((index + 1) % n)}>
                    <ChevronRight size={16} />
                  </button>
                </div>
              )
            }
          >
            <div className="flex items-center gap-4">
              <Trophy color={gold} size={38} />
              <h2>{tr("获奖的是…", "And the award goes to…")}</h2>
            </div>
            <div className="grid gap-3 md:grid-cols-2" key={index}>
              {rows.map((a, i) => {
                return (
                  <In key={a.title} i={i + 1} className="wb-medal">
                    <Insignia icon={a.icon} color={ink[i]} />
                    <div className="min-w-0">
                      <div className="text-sm font-bold" style={{ color: ink[i] }}>
                        {a.title}
                      </div>
                      <div className="wb-name">{a.name}</div>
                      <div className="mt-1 text-sm text-white/80">{a.fact}</div>
                    </div>
                  </In>
                );
              })}
            </div>
            <p className="text-xs text-white/70">
              {tr("模型奖项按年报中单独列出的模型评选。", "Model prizes compare individually listed models.")}
            </p>
          </Board>
        );
      },
      (hide) => {
        const { rows } = select(hide);
        return {
          kicker: ceremony,
          lead: rows[0].title,
          hero: rows[0].name,
          sub: [rows[0].fact],
          tiles: rows.slice(1).map((a) => tile(a.title, a.name, a.fact)),
        };
      },
    );

  const pool = c.versusModels && models.length >= 2 ? models : entrants;
  const [a, b] = pool;
  const duelTitle = tr("AI 全明星赛", "All-star matchup");
  const keys: Metric[] = ["requests", "output", "sessions", "depth", "length"];
  const rounds = b ? keys.filter((k) => score(a, k) > 0 && score(b, k) > 0) : [];
  const duel =
    b &&
    chapter(
      "duel",
      () => (
        <Board
          title={duelTitle}
          end={
            tools.length >= 2 && models.length >= 2 ? (
              <div className="wb-toggle">
                {[false, true].map((flag) => (
                  <button key={Number(flag)} type="button" aria-pressed={c.versusModels === flag} onClick={() => c.setVersusModels(flag)}>
                    {flag ? tr("模型", "Models") : tr("工具", "Tools")}
                  </button>
                ))}
              </div>
            ) : (
              <Kicker>{scope(a)}</Kicker>
            )
          }
        >
          <div className="wb-faceoff">
            {[a, b].map((p, i) => (
              <div key={p.key} className="flex min-w-0 flex-col items-center text-center">
                {shield(p, 38)}
                <h2 style={{ color: i ? pink : mint }}>{label(p)}</h2>
              </div>
            ))}
            <i>VS</i>
          </div>
          <div key={a.key} className="grid gap-4">
            {rounds.map((k, i) => {
              const left = score(a, k),
                right = score(b, k),
                share = (100 * left) / (left + right);
              return (
                <In key={k} i={i + 1}>
                  <div className="wb-round">
                    <b style={{ color: left > right ? mint : undefined }}>{value(a, k)}</b>
                    <span>{metrics(k)}</span>
                    <b style={{ color: left < right ? pink : undefined }}>{value(b, k)}</b>
                  </div>
                  <div className="mt-1.5 flex h-1.5 gap-1 overflow-hidden rounded-full" aria-hidden>
                    <div className="wb-versus" style={{ background: mint, flex: share, animationDelay: i * 0.1 + 0.25 + "s" }} />
                    <div className="wb-versus" style={{ background: pink, flex: 100 - share, animationDelay: i * 0.1 + 0.25 + "s" }} />
                  </div>
                </In>
              );
            })}
          </div>
          <p className="text-center text-xs text-white/75">
            {tr("按请求量挑选前两位 · 每次输出按 tokens 计算", "Top two by requests · output per request in tokens")}
          </p>
        </Board>
      ),
      () => ({
        kicker: duelTitle,
        hero: label(a),
        lead: scope(a),
        sub: ["VS  " + label(b)],
        tiles: rounds.slice(0, 4).map((k) => tile(metrics(k), value(a, k) + " / " + value(b, k))),
      }),
    );
  return { team, race, era, depth, medals, duel, portrait: portraitChapter(w, x, half) };
}

function portraitChapter(w: YearWrapped, x: Extras | null, half?: HalfDays | null): Item | null {
  const data = habitsOfYear(w, x, half);
  if (!data) return null;
  const { model, modelKey, primary, tool, mixed, swaps, weekend, depth, half: busy } = data;
  const rows: { name: string; fact: string; fraction: number }[] = [];
  const add = (name: string, fact: string, fraction: number) => rows.push({ name, fact, fraction });
  if (model != null)
    add(
      tr("模型偏好", "Model preference"),
      tr(modelLabel(modelKey) + " 占全部请求的比例", modelLabel(modelKey) + " · share of requests"),
      model,
    );
  if (mixed)
    add(
      tr("工具混搭", "Tool mix"),
      tr(
        mixed.active + " 个活跃日里，" + mixed.count + " 天用过多款工具",
        mixed.count + " of " + mixed.active + " days with multiple tools",
      ),
      mixed.count / mixed.active,
    );
  else if (primary && tool != null)
    add(tr("常用工具", "Favorite tool"), tr(label(primary) + " 占全部请求的比例", label(primary) + " · share of requests"), tool);
  if (swaps)
    add(
      tr("主力更替", "Changing favorites"),
      tr(
        swaps.total + " 组相邻月份，" + swaps.count + " 次换了请求量第一的模型",
        swaps.count + " of " + swaps.total + " month pairs changed model leader",
      ),
      swaps.count / swaps.total,
    );
  if (busy)
    add(
      tr("用掉一半的天数", "Busiest days"),
      tr(
        busy.active + " 天里，最忙的 " + busy.count + " 天就用掉一半 tokens",
        "Half the tokens in just " + busy.count + " of " + busy.active + " days",
      ),
      busy.count / busy.active,
    );
  if (weekend != null) add(tr("周末出勤", "Weekend work"), tr("周六日的请求占比", "Share of requests on weekends"), weekend);
  const { longestStreakDays: streak, activeDays: days } = w.recap;
  if (streak > 0 && streak <= days)
    add(
      tr("连续作战", "Longest streak"),
      tr("最长连用 " + streak + " 天，占 " + days + " 个活跃日的比例", streak + " days in a row out of " + days + " active days"),
      streak / days,
    );
  if (rows.length < 3) return null;
  const title = tr("人格侧写 · 年度习惯", "Your work patterns");
  const burst = busy && busy.count / busy.active <= 0.2;
  const loyal = model != null && model >= 0.6;
  const headline =
    mixed && mixed.count / mixed.active >= 0.5 && loyal
      ? tr("工具混搭，模型有偏爱", "Many tools, one favorite")
      : swaps && swaps.count / swaps.total >= 0.6
        ? tr("主力席位，轮流坐", "A revolving cast")
        : burst && depth && depth >= 20
          ? tr("一开聊，就冲刺", "Long threads, short sprints")
          : burst
            ? tr("火力集中在少数几天", "Big days, big bursts")
            : loyal
              ? tr("总会找回老搭档", "A trusted regular")
              : weekend != null && weekend >= 0.4
                ? tr("周末也有第二班", "A weekend shift")
                : depth && depth >= 20
                  ? tr("喜欢接着聊下去", "One long conversation")
                  : tr("你有自己的节奏", "Your own rhythm");
  const caption = depth
    ? tr(
        int(w.recap.requests) + " 次请求，分布在 " + int(w.recap.sessions) + " 场会话里。",
        int(w.recap.requests) + " requests across " + int(w.recap.sessions) + " sessions.",
      )
    : tr("这一年，你有 " + days + " 天在用 AI。", days + " days spent working with AI.");
  return chapter(
    "portrait",
    () => (
      <Board title={title}>
        <div className="wb-portrait">
          <div className="text-center">
            <h2>{headline}</h2>
            <div className="wb-orbits">
              <svg viewBox="0 0 260 260" aria-hidden="true">
                {rows.map((r, i) => (
                  <g key={r.name} transform="rotate(-90 130 130)" fill="none" strokeWidth="7">
                    <circle cx="130" cy="130" r={121 - 11 * i} stroke="#ffffff1a" />
                    {r.fraction > 0 && (
                      <circle
                        className="wb-draw"
                        cx="130"
                        cy="130"
                        r={121 - 11 * i}
                        pathLength="1"
                        stroke={ink[i]}
                        strokeDasharray={r.fraction + " 1"}
                        strokeLinecap="round"
                        style={{ animationDelay: i * 0.075 + "s" }}
                      />
                    )}
                  </g>
                ))}
              </svg>
              <div>
                <b>{depth ? depth.toFixed(1) : days}</b>
                {depth ? tr("请求 / 会话", "req / session") : tr("活跃日", "active days")}
              </div>
            </div>
            <p className="text-sm text-white/75">{caption}</p>
          </div>
          <div className="wb-traits">
            {rows.map((r, i) => (
              <In key={r.name} i={i + 1}>
                <div className="flex items-baseline gap-2" style={{ color: ink[i] }}>
                  <i className="size-2 rounded-full bg-current" />
                  <strong>{r.name}</strong>
                  <b className="ml-auto tabular-nums">{pct(r.fraction, 1)}</b>
                </div>
                <div className="ml-4 text-[13px] text-white/75">{r.fact}</div>
              </In>
            ))}
          </div>
        </div>
      </Board>
    ),
    () => ({
      kicker: title,
      hero: headline,
      lead: caption,
      sub: [],
      tiles: rows.slice(0, 4).map((r) => tile(r.name, pct(r.fraction, 1), r.fact)),
    }),
  );
}
