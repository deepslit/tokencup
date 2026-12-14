import type { WrappedAgentPrompt, YearWrapped } from "@tokencup/contract";
import { Hourglass, AlertTriangle, Angry, Check, ClipboardCopy, FileText, Flame, Heart, Loader2, Moon, Mountain, PenLine, Repeat2, RotateCw, ShieldCheck, Sparkles, Sprout, Wand2, type LucideIcon } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { sourceKind } from "@/data/source";
import { cn } from "@/lib/cn";
import { spring } from "@/lib/motion";
import { useImportAgent, useWrappedAgentPrompt } from "./hooks";
import { In, Kicker } from "./ui";

const ICON: Record<string, LucideIcon> = {
  shit_mountain: Mountain,
  catchphrase: Repeat2,
  swearing: Angry,
  night_owl: Moon,
  roast: Flame,
  growth: Sprout,
  favorite_project: Heart,
};
const TINT: Record<string, string> = {
  shit_mountain: "#c98b4a",
  catchphrase: "#ff7aa8",
  swearing: "#ff5a5a",
  night_owl: "#8f9bff",
  roast: "#ff9f5a",
  growth: "#5ce1a6",
  favorite_project: "#ffd166",
};
const AGENT_NAME: Record<string, string> = { "claude-code": "Claude Code", codex: "Codex", kimi: "Kimi", antigravity: "Antigravity" };

/** The prompt command must answer within this; past it the UI offers a retry instead of looking stuck (v2.1). */
const PROMPT_TIMEOUT_MS = 60_000;

export function AgentSlide({ w }: { w: YearWrapped }) {
  const { t, i18n } = useTranslation();
  const [redo, setRedo] = useState(false);
  const prompt = useWrappedAgentPrompt();
  const [slow, setSlow] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const showResult = w.agent && !redo;
  // one timer per attempt while the command runs, cleared when it settles (a retry while still pending restarts it)
  useEffect(() => {
    if (!prompt.isPending) return;
    const id = setTimeout(() => setSlow(true), PROMPT_TIMEOUT_MS);
    return () => clearTimeout(id);
  }, [prompt.isPending, attempt]);
  const start = () => {
    setSlow(false);
    setAttempt((n) => n + 1);
    prompt.mutate({ year: w.year, language: i18n.language });
  };
  // 0.26.2: while the background transcript scan runs, the prompt can't be built yet ("still scanning", B77): a quiet
  // note, not a failure; the button comes back when wrapped://updated delivers the full report
  const scanning = !!w.transcriptsPending;
  const errText = prompt.error instanceof Error ? prompt.error.message : String(prompt.error ?? "");
  const stillScanning = prompt.isError && (scanning || /scan/i.test(errText));
  const { reset } = prompt;
  useEffect(() => {
    if (!scanning) reset();
  }, [scanning, reset]);
  const failed = (prompt.isError && !stillScanning) || (prompt.isPending && slow);

  return (
    <div className="flex w-full flex-col gap-6">
      <In>
        <Kicker>{t("wrapped.agent.kicker")}</Kicker>
      </In>
      {showResult && w.agent ? (
        <AgentResult w={w} onRedo={() => setRedo(true)} />
      ) : (
        <>
          <In i={1} className="max-w-[640px] font-display text-[clamp(24px,3.2vw,34px)] leading-snug font-light">
            {t("wrapped.agent.lead")}
          </In>
          {!prompt.data ? (
            <In i={2} className="flex flex-col items-start gap-3">
              {(scanning || stillScanning) && !failed ? (
                <div role="status" className="flex max-w-[560px] items-start gap-2.5 rounded-2xl bg-white/[0.07] px-4 py-3 text-[13.5px] text-white/75 ring-1 ring-white/10">
                  <Hourglass size={16} className="mt-0.5 shrink-0 text-[#c9c3ff]" />
                  <span>{t("wrapped.agent.scanning")}</span>
                </div>
              ) : null}
              {failed ? (
                <div role="alert" className="flex max-w-[560px] items-start gap-2.5 rounded-2xl bg-[#ff5a5a]/15 px-4 py-3 text-[13.5px] text-[#ffd0d0] ring-1 ring-[#ff5a5a]/30">
                  <AlertTriangle size={16} className="mt-0.5 shrink-0" />
                  <span>{prompt.isError ? t("wrapped.agent.failed") : t("wrapped.agent.timeout")}</span>
                </div>
              ) : null}
              {prompt.isPending && !slow ? (
                <div role="status" aria-live="polite" className="flex items-center gap-3">
                  <span className="inline-flex h-12 items-center gap-2.5 rounded-full bg-white/85 px-6 text-[15px] font-semibold text-[#221a3a] shadow-lg">
                    <Loader2 size={17} className="animate-spin" /> {t("wrapped.agent.pending")}
                  </span>
                  <span className="text-[12.5px] text-white/55">{t("wrapped.agent.pendingSub")}</span>
                </div>
              ) : (
                <button type="button" onClick={start} disabled={scanning} className="inline-flex h-12 items-center gap-2 rounded-full bg-white px-6 text-[15px] font-semibold text-[#221a3a] shadow-lg transition active:scale-[0.97] disabled:cursor-default disabled:opacity-50 disabled:active:scale-100">
                  {failed ? <RotateCw size={17} /> : <Wand2 size={17} />} {failed ? t("wrapped.agent.retry") : t("wrapped.agent.start")}
                </button>
              )}
            </In>
          ) : (
            <PromptPanel p={prompt.data} year={w.year} onDone={() => setRedo(false)} />
          )}
        </>
      )}
      <In i={4} className="flex flex-col gap-1 text-[12.5px] text-white/60">
        <span className="flex items-center gap-1.5">
          <ShieldCheck size={14} className="shrink-0 text-[#5ce1a6]" /> {t("wrapped.agent.privacy1")}
        </span>
        <span className="pl-[20px]">{t("wrapped.agent.privacy2")}</span>
      </In>
    </div>
  );
}

function PromptPanel({ p, year, onDone }: { p: WrappedAgentPrompt; year: number; onDone: () => void }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  const copyTimer = useRef<number | undefined>(undefined);
  useEffect(() => () => clearTimeout(copyTimer.current), []);
  const [paste, setPaste] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const imp = useImportAgent(year);
  const steps = t("wrapped.agent.steps", { returnObjects: true }) as string[];

  const copy = async () => {
    clearTimeout(copyTimer.current);
    setCopyFailed(false);
    setCopied(false);
    try {
      await navigator.clipboard.writeText(p.prompt);
      setCopied(true);
      copyTimer.current = window.setTimeout(() => setCopied(false), 1800);
    } catch {
      setCopyFailed(true);
    }
  };
  const run = (json: string | null) => {
    if (json && new TextEncoder().encode(json).length > 256_000) {
      setErr(t("wrapped.agent.tooLarge"));
      return;
    }
    setErr(null);
    void imp.run(json, onDone, () => setErr(t(json ? "wrapped.agent.invalid" : "wrapped.agent.fileFailed")));
  };

  return (
    <div className="grid gap-5 lg:grid-cols-[260px_1fr]">
      <ol className="flex flex-col gap-3">
        {steps.map((s, i) => (
          <In key={i} i={i} className="flex gap-3 text-[14px] leading-snug text-white/85">
            <span className="flex size-6 shrink-0 items-center justify-center rounded-full bg-white/15 text-[12px] font-semibold">{i + 1}</span>
            {s}
          </In>
        ))}
        <In i={4} className="mt-1 flex items-center gap-2 text-[13px] text-white/70">
          <span className="relative flex size-2.5">
            <span className="live-ping absolute inline-flex size-full rounded-full bg-[#ffd166] opacity-75" />
            <span className="relative inline-flex size-2.5 rounded-full bg-[#ffd166]" />
          </span>
          {t("wrapped.agent.waiting")}
        </In>
      </ol>
      <In i={1} className="flex min-w-0 flex-col gap-3">
        <div className="relative rounded-[22px] bg-black/30 ring-1 ring-white/12">
          <pre className="max-h-[220px] overflow-auto p-4 pr-28 font-mono text-[12px] leading-relaxed whitespace-pre-wrap text-white/85 select-text">{p.prompt}</pre>
          <button
            type="button"
            onClick={copy}
            className={cn("absolute top-3 right-3 inline-flex h-10 items-center gap-1.5 rounded-full px-4 text-[13.5px] font-semibold shadow-lg transition active:scale-[0.96]", copied ? "bg-[#5ce1a6] text-[#0f2a1e]" : "bg-white text-[#221a3a]")}
          >
            {copied ? <Check size={15} /> : <ClipboardCopy size={15} />} {copied ? t("wrapped.agent.copied") : t("wrapped.agent.copy")}
          </button>
        </div>
        {copyFailed && <p role="alert" className="text-[13px] text-[#ffd0d0]">{t("wrapped.agent.copyFailed")}</p>}
        <div className="flex min-w-0 flex-wrap gap-x-4 gap-y-1 font-mono text-[11px] text-white/75">
          <span title={p.digestPath} className="inline-flex items-center gap-1">
            <FileText size={12} /> {t("wrapped.agent.digest", { kb: Math.max(1, Math.round(p.digestBytes / 1024)) })}
          </span>
          <span className="truncate" title={p.resultPath}>
            → {p.resultPath}
          </span>
        </div>
        <details className="group rounded-[18px] bg-white/[0.06] ring-1 ring-white/10">
          <summary className="cursor-pointer list-none px-4 py-2.5 text-[13px] text-white/75 hover:text-white">{t("wrapped.agent.paste")}</summary>
          <div className="flex flex-col gap-2 px-4 pb-4">
            <textarea
              value={paste}
              aria-label={t("wrapped.agent.paste")}
              disabled={imp.busy}
              onChange={(e) => { setPaste(e.target.value); setErr(null); }}
              placeholder={t("wrapped.agent.pastePh")}
              rows={4}
              className="w-full resize-y rounded-xl bg-black/30 p-3 font-mono text-[12px] text-white placeholder:text-white/30 focus:ring-2 focus:ring-white/30 focus:outline-none"
            />
            <div className="flex flex-wrap gap-2">
              <button type="button" disabled={!paste.trim() || imp.busy} onClick={() => run(paste)} className="h-9 rounded-full bg-white px-4 text-[13px] font-semibold text-[#221a3a] disabled:opacity-50">
                {t("wrapped.agent.import")}
              </button>
              <button type="button" disabled={imp.busy} onClick={() => run(null)} className="h-9 rounded-full bg-white/10 px-4 text-[13px] text-white ring-1 ring-white/15 hover:bg-white/15">
                {t("wrapped.agent.importFile")}
              </button>
            </div>
            {err && <div role="alert" className="text-[12px] text-[#ffb3b3]">{err}</div>}
          </div>
        </details>
        {sourceKind === "mock" && (
          <button type="button" disabled={imp.busy} onClick={() => run(null)} className="self-start text-[12px] text-white/45 underline decoration-dotted hover:text-white/80">
            {t("wrapped.agent.mockDemo")}
          </button>
        )}
      </In>
    </div>
  );
}

function AgentResult({ w, onRedo }: { w: YearWrapped; onRedo: () => void }) {
  const { t } = useTranslation();
  const a = w.agent;
  if (!a) return null;
  return (
    <div className="flex min-w-0 flex-col gap-5 [overflow-wrap:anywhere]">
      <motion.div
        key={a.importedMs}
        initial={{ opacity: 0, scale: 0.9}}
        animate={{ opacity: 1, scale: 1}}
        transition={spring.gentle}
        className="font-display text-[clamp(28px,4vw,44px)] leading-tight font-medium"
      >
        “{a.headline}”
        <div className="mt-2 flex items-center gap-3 font-sans text-[13px] font-normal text-white/55">
          {t("wrapped.agent.by", { agent: Object.hasOwn(AGENT_NAME, a.agent) ? AGENT_NAME[a.agent] : a.agent })}
          <button type="button" onClick={onRedo} className="rounded-full bg-white/10 px-3 py-1 text-[12px] text-white/75 hover:bg-white/15">
            {t("wrapped.agent.redo")}
          </button>
        </div>
      </motion.div>
      <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
        <AnimatePresence>
          {a.cards.map((c, i) => {
            const Icon = Object.hasOwn(ICON, c.id) ? ICON[c.id] : Sparkles;
            const tint = Object.hasOwn(TINT, c.id) ? TINT[c.id] : "#c9b8ff";
            return (
              <motion.div
                key={`${a.importedMs}-${i}`}
                initial={{ opacity: 0, y: 40, rotate: i % 2 ? 3 : -3, scale: 0.92 }}
                animate={{ opacity: 1, y: 0, rotate: 0, scale: 1 }}
                transition={{ ...spring.bouncy, delay: 0.25 + i * 0.12 }}
                className="relative overflow-hidden rounded-[24px] bg-white/[0.09] p-4 ring-1 ring-white/12"
              >
                <div className="pointer-events-none absolute -top-10 -right-10 size-32 rounded-full opacity-30 blur-2xl" style={{ background: tint }} />
                <div className="relative flex items-start gap-3">
                  <span className="flex size-9 shrink-0 items-center justify-center rounded-xl" style={{ background: `color-mix(in oklab, ${tint} 30%, transparent)`, color: tint }}>
                    <Icon size={18} />
                  </span>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-baseline justify-between gap-2">
                      <span className="text-[15px] font-semibold">{c.title}</span>
                      {c.stat && <span className="shrink-0 font-display text-[15px]" style={{ color: tint }}>{c.stat}</span>}
                    </div>
                    <p className="mt-1 text-[13px] leading-relaxed text-white/75">{c.body}</p>
                  </div>
                </div>
              </motion.div>
            );
          })}
        </AnimatePresence>
      </div>
      {a.advice.length > 0 && (
        <motion.div initial={{ opacity: 0, y: 20 }} animate={{ opacity: 1, y: 0 }} transition={{ ...spring.smooth, delay: 0.4 + a.cards.length * 0.12 }} className="rounded-[24px] bg-[#ffd166]/[0.12] p-5 ring-1 ring-[#ffd166]/25">
          <div className="flex items-center gap-2 font-display text-[18px] text-[#ffe3a3]">
            <PenLine size={17} strokeWidth={1.75} /> {t("wrapped.agent.advice")}
          </div>
          <ul className="mt-2 flex flex-col gap-1.5 text-[14px] leading-relaxed text-white/85">
            {a.advice.map((x, i) => (
              <li key={i} className="flex gap-2">
                <span className="text-[#ffd166]">·</span>
                {x}
              </li>
            ))}
          </ul>
        </motion.div>
      )}
    </div>
  );
}
