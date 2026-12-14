import "./i18n";
import "./wrapped.css";
import type { Harness, YearWrapped } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { useQueryClient } from "@tanstack/react-query";
import { ChevronLeft, ChevronRight, Eye, EyeOff, Share2, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useCallback, useEffect, useMemo, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { flushSync } from "react-dom";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { useSettings } from "@/data/queries";
import { source, sourceKind } from "@/data/source";
import { useApplySettings } from "@/hooks/useApplySettings";
import { useWindowActive } from "@/hooks";
import { cn } from "@/lib/cn";
import { totalTokens } from "@/lib/format";
import { spring } from "@/lib/motion";
import { AgentSlide } from "./AgentSlide";
import { DevProfiles } from "./DevProfiles";
import { useAgentImportedEvent, useWrappedUpdatedEvent, useYearWrapped } from "./hooks";
import { wrappedYear } from "./season";
import { ShareSheet, type CardOf } from "./ShareSheet";
import { ShareSlide } from "./ShareSlide";
import type { ShareSpec } from "./shareCard";
import { MountainSlide, mountainCard, PersonaSlide, posterSpec, RhythmSlide, rhythmCard, WordsSlide, wordsCard } from "./slides";
import { bgOf, spanOf, useYearRing, CodeSlide, codeCard, MoneySlide, moneyCard, OpenSlide, openCard, TeamSlide, teamCard, TONES, WaitSlide, waitCard, WorkSlide, workCard, type PageId } from "./story";
import { personaPalette, topHabit, topModels } from "./model";
import { In } from "./ui";

interface SlideDef {
  id: string;
  bg: string;
  render: () => ReactNode;
  /** this page as a share card (9:16 / 1:1), built with the current "hide money and names" state */
  card?: (redact: boolean) => CardOf | null;
}

const INTRO_BG = "radial-gradient(120% 90% at 10% 0%, #ff6ba6 0%, transparent 55%), radial-gradient(90% 80% at 100% 100%, #7b5cff 0%, transparent 60%), linear-gradient(160deg, #2a0f45, #12081f)";
/** Clicks in the left strip go back, anywhere else forward (the strip shows a hint on hover). */
const BACK_ZONE = 0.18;

/** Full-screen, story-style year-end easter egg (`/wrapped`, outside the app shell). */
export function WrappedPage() {
  const { t } = useTranslation();
  useApplySettings();
  const navigate = useNavigate();
  const qc = useQueryClient();
  const year = useMemo(() => Number(new URLSearchParams(location.search).get("year")) || wrappedYear(), []);
  const [deleted, setDeleted] = useState(false);
  const q = useYearWrapped(year, !deleted);
  // outside the app shell: pause CSS animations while the window is hidden here too
  useWindowActive();
  useAgentImportedEvent(year, !deleted);
  useWrappedUpdatedEvent(year, !deleted);
  const settings = useSettings();
  const [redact, setRedact] = useState<boolean | null>(null);
  const red = redact ?? settings.data?.redactProjectsInShare ?? true;
  const [[i, dir], setPage] = useState<[number, number]>([0, 1]);
  const [deleting, setDeleting] = useState(false);
  const [sheet, setSheet] = useState<{ id: string; build: (redact: boolean) => CardOf | null } | null>(null);
  const [deleteFailed, setDeleteFailed] = useState(false);
  const removing = useRef(false);

  const close = useCallback(() => (window.history.state?.idx > 0 ? navigate(-1) : navigate("/", { replace: true })), [navigate]);

  const remove = async () => {
    if (removing.current) return;
    removing.current = true;
    setDeleteFailed(false);
    setDeleting(true);
    try {
      await source().clearYearWrapped({ year });
      flushSync(() => setDeleted(true));
      qc.removeQueries({ queryKey: ["wrapped", year] });
      qc.removeQueries({ queryKey: ["wrapped", "ridge"] });
    } catch {
      setDeleteFailed(true);
    } finally {
      removing.current = false;
      setDeleting(false);
    }
  };

  const n = useMemo(() => (q.data ? pagesOf(q.data, t, () => null).length + 1 : 1), [q.data, t]);
  const go = useCallback((d: number) => setPage(([cur]) => [Math.max(0, Math.min(n - 1, cur + d)), d]), [n]);

  // The ring is needed on the first slide. Heavier rhythm and request
  // history data are loaded by the corresponding slide only when visited.
  const ring = useYearRing(year, !!q.data);
  const slides = useMemo<SlideDef[]>(() => {
    const w = q.data;
    const intro: SlideDef = { id: "intro", bg: INTRO_BG, render: () => <Intro year={year} w={w} loading={q.isPending} error={q.error} retry={() => void q.refetch()} onStart={() => go(1)} /> };
    if (!w) return [intro];
    return [
      intro,
      ...pagesOf(w, t, (id) => {
        if (id === "agent") return <AgentSlide w={w} />;
        if (id === "finale") return <ShareSlide w={w} redact={red} setRedact={setRedact} onAgain={() => setPage([0, -1])} onDelete={() => void remove()} deleting={deleting} failed={deleteFailed} />;
        return null;
      }, ring).map((p) => ({ ...p, render: () => p.render(red) })),
    ];
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [q.data, q.isPending, q.error, red, year, deleting, deleteFailed, t, go, ring]);

  // the full report (wrapped://updated) can add or drop pages while the story is open: stay on the same page
  const ids = slides.map((s) => s.id).join(",");
  const shown = useRef({ ids, i });
  useEffect(() => {
    const p = shown.current;
    if (p.ids !== ids) {
      const at = ids.split(",").indexOf(p.ids.split(",")[p.i]);
      shown.current = { ids, i: at >= 0 ? at : i };
      if (at >= 0 && at !== i) setPage([at, 0]);
    } else shown.current = { ids, i };
  }, [ids, i]);

  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (sheet || deleting || e.defaultPrevented || e.isComposing || document.querySelector("dialog[open]")) return;
      if (e.target instanceof Element && e.target.closest("input, textarea")) return;
      if (e.key === "Escape") close();
      else if (e.key === "ArrowRight" || e.key === "PageDown") go(1);
      else if (e.key === "ArrowLeft" || e.key === "PageUp") go(-1);
    };
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [go, close, sheet, deleting]);

  if (deleted) return <Deleted onClose={() => navigate("/")} />;

  const cur = slides[Math.min(i, n - 1)];
  const onTap = (e: MouseEvent) => {
    if (sheet || deleting || !q.data) return;
    if ((e.target as HTMLElement).closest("button, a, input, textarea, label, details, pre, [data-stop]")) return;
    if (window.getSelection()?.toString()) return;
    go(e.clientX < window.innerWidth * BACK_ZONE ? -1 : 1);
  };
  const shareable = !!cur.card && !!cur.card(red);

  return (
    <div className="fixed inset-0 overflow-clip bg-[#0b0915] text-white">
      <AnimatePresence initial={false}>
        <motion.div key={cur.id} className="absolute inset-0 overflow-clip" initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: 0.7 }}>
          <div className="wb-drift absolute -inset-[10%]" style={{ background: cur.bg }} />
          {cur.id === "rhythm" && <Stars />}
        </motion.div>
      </AnimatePresence>
      <div className="pointer-events-none absolute inset-0 bg-[radial-gradient(transparent_55%,rgb(0_0_0/0.35))]" />

      {/* progress + chrome */}
      <header className="pointer-events-none absolute inset-x-0 top-0 z-20 flex items-center gap-4 px-6 pt-5 [&>*]:pointer-events-auto">
        <div className="flex flex-1 gap-1.5">
          {slides.map((s, k) => (
            <button key={s.id} type="button" aria-label={`${k + 1}/${n}`} aria-current={k === i ? "step" : undefined} onClick={() => setPage([k, k > i ? 1 : -1])} className="h-4 flex-1 py-1.5">
              <span className="block h-1 overflow-hidden rounded-full bg-white/20">
                <motion.span className="block h-full rounded-full bg-white" initial={false} animate={{ width: k < i ? "100%" : k === i ? "100%" : "0%" }} transition={{ duration: k === i ? 0.6 : 0.2 }} />
              </span>
            </button>
          ))}
        </div>
        <span className="font-display text-[13px] text-white/60">{t("wrapped.title", { year })}</span>
        {shareable && (
          <button type="button" title={t("wrapped.v2.share")} aria-label={t("wrapped.v2.share")} onClick={() => cur.card && setSheet({ id: cur.id, build: cur.card })} className="flex h-9 items-center gap-1.5 rounded-full bg-white/10 px-3.5 text-[13px] text-white/85 hover:bg-white/20">
            <Share2 size={15} /> {t("wrapped.v2.share")}
          </button>
        )}
        {q.data && cur.id !== "finale" && cur.id !== "agent" && (
          <button type="button" title={t("wrapped.v2.redact")} aria-label={t("wrapped.v2.redact")} aria-pressed={red} onClick={() => setRedact(!red)} className={cn("flex size-9 items-center justify-center rounded-full text-white/80 hover:bg-white/20", red ? "bg-white/25" : "bg-white/10")}>
            {red ? <EyeOff size={16} /> : <Eye size={16} />}
          </button>
        )}
        <button type="button" aria-label={t("wrapped.close")} onClick={close} className="flex size-9 items-center justify-center rounded-full bg-white/10 text-white/80 hover:bg-white/20">
          <X size={17} />
        </button>
      </header>

      <main
        className="wb-main absolute inset-0 z-10"
        onClick={onTap}
        onMouseMove={(e) => {
          // the cursor says which way a click goes; the attribute only changes when crossing the strip
          const back = String(i > 0 && e.clientX < window.innerWidth * BACK_ZONE);
          if (e.currentTarget.dataset.back !== back) e.currentTarget.dataset.back = back;
        }}
      >
        <AnimatePresence mode="wait" custom={dir} initial={false}>
          <motion.section
            key={cur.id}
            custom={dir}
            variants={{
              enter: (d: number) => ({ opacity: 0, x: d * 70, scale: 0.98 }),
              center: { opacity: 1, x: 0, scale: 1 },
              exit: (d: number) => ({ opacity: 0, x: d * -70, scale: 0.98 }),
            }}
            initial="enter"
            animate="center"
            exit="exit"
            transition={{ ...spring.smooth, opacity: { duration: 0.25 } }}
            className={cn("no-scrollbar absolute inset-0 flex overflow-y-auto px-[clamp(24px,7vw,120px)] py-24", q.data && "wb-tap")}
          >
            <div className="m-auto flex w-full max-w-[1080px]">{cur.render()}</div>
            {/* page hero art slot (art/index.ts), behind the content */}
          </motion.section>
        </AnimatePresence>
      </main>

      {sheet && <ShareSheet id={sheet.id} year={year} build={sheet.build} redact={red} setRedact={setRedact} onClose={() => setSheet(null)} />}
      {q.data && (
        <footer className="pointer-events-none absolute inset-x-0 bottom-0 z-20 flex items-center justify-between px-6 pb-5 [&>button]:pointer-events-auto">
          <NavBtn dir={-1} disabled={i === 0} onClick={() => go(-1)} label={t("wrapped.prev")} />
          <span className="text-[12px] text-white/75">{t("wrapped.tapHint")}</span>
          <NavBtn dir={1} disabled={i >= n - 1} onClick={() => go(1)} label={t("wrapped.next")} />
        </footer>
      )}
    </div>
  );
}

function NavBtn({ dir, disabled, onClick, label }: { dir: 1 | -1; disabled: boolean; onClick: () => void; label: string }) {
  const Icon = dir < 0 ? ChevronLeft : ChevronRight;
  return (
    <button type="button" aria-label={label} disabled={disabled} onClick={onClick} className="flex size-11 items-center justify-center rounded-full bg-white/10 ring-1 ring-white/15 transition hover:bg-white/20 disabled:opacity-0">
      <Icon size={20} />
    </button>
  );
}

function Intro({ year, w, loading, error, retry, onStart }: { year: number; retry: () => void; w: YearWrapped | undefined; loading: boolean; error: unknown; onStart: () => void }) {
  const { t } = useTranslation();
  const lines = t("wrapped.loading", { returnObjects: true }) as string[];
  const [k, setK] = useState(0);
  const visible = useWindowActive();
  useEffect(() => {
    if (!loading || !visible) return;
    const id = setInterval(() => setK((x) => x + 1), 1900);
    return () => clearInterval(id);
  }, [loading, visible]);
  const used = w ? w.recap.byHarness.map((b) => b.harness).filter((h): h is Harness => !!h) : [];
  const harnesses: Harness[] = used.length ? used.slice(0, 8) : ["claude", "codex", "antigravity", "kimi"];
  return (
    <div className="flex w-full flex-col items-start gap-8">
      <div className="flex gap-3">
        {harnesses.map((h, x) => (
          <span key={h} className={cn(loading && "wb-bob")} style={{ animationDelay: `${x * 0.18}s` }}>
            <HarnessLogo harness={h} size={44} />
          </span>
        ))}
      </div>
      <In>
        <div className="text-[14px] font-semibold tracking-[0.24em] text-white/60 uppercase">{t("wrapped.intro.kicker")}</div>
        <h1 className="mt-3 font-display text-[clamp(56px,10vw,128px)] leading-[0.92] font-semibold whitespace-pre-line">
          <span className="wb-shine">{t("wrapped.intro.title", { year })}</span>
        </h1>
      </In>
      {loading ? (
        <div className="flex w-full max-w-[520px] flex-col gap-3">
          <div className="h-[30px] overflow-hidden">
            <AnimatePresence mode="wait">
              <motion.div key={k} className="text-[20px]" initial={{ y: 24, opacity: 0 }} animate={{ y: 0, opacity: 1 }} exit={{ y: -24, opacity: 0 }} transition={spring.smooth}>
                {lines[k % lines.length]}
              </motion.div>
            </AnimatePresence>
          </div>
          <div className="relative h-1.5 overflow-hidden rounded-full bg-white/15">
            <span className="wb-scan absolute inset-y-0 w-2/5 rounded-full bg-gradient-to-r from-transparent via-white to-transparent" />
          </div>
          <p className="text-[13px] leading-relaxed text-white/55">{t("wrapped.loadingSub")}</p>
        </div>
      ) : error ? (
        <div className="flex items-center gap-3 text-[15px]">
          <p role="alert" className="text-[#ffb3b3]">{t("wrapped.share.readFailed")}</p>
          <button type="button" className="rounded-full bg-white/15 px-4 py-2" onClick={retry}>{t("pageStatus.retry")}</button>
        </div>
      ) : (
        w && (
          <In i={2} className="flex flex-col items-start gap-6">
            {import.meta.env.DEV && sourceKind === "mock" && <DevProfiles />}
            <p className="text-[20px] text-white/80">{t("wrapped.intro.sub", { n: used.length || w.scannedHarnesses.length, context: spanOf(w) })}</p>
            {/* a real button: it sits in the "back" strip, and a span there went back from page 1, i.e. did nothing */}
            <button type="button" onClick={onStart} className="inline-flex h-12 items-center gap-2 rounded-full bg-white px-7 text-[16px] font-semibold text-[#2a0f45] shadow-lg transition active:scale-[0.97]">
              {t("wrapped.intro.start")} <ChevronRight size={18} />
            </button>
          </In>
        )
      )}
    </div>
  );
}

type Page = { id: string; bg: string; render: (redact: boolean) => ReactNode; card?: (redact: boolean) => CardOf | null };

/** The v2.1 story (10 pages): pages without data are left out, never shown empty. `extra` renders the agent and finale pages. */
function pagesOf(w: YearWrapped, t: TFunction, extra: (id: "agent" | "finale") => ReactNode, ring?: number[] | null): Page[] {
  const p = (redact: boolean) => ({ w, redact });
  // the persona pages take the persona's palette (night = cool, day = warm)
  const code = w.personaV2?.code;
  const personaBg = bgOf(code ? personaPalette(code).colors : TONES.persona);
  const page = (id: PageId, ok: boolean, Slide: (x: { w: YearWrapped; redact: boolean }) => ReactNode, card?: (w: YearWrapped, redact: boolean, t: TFunction) => ShareSpec | null): Page | null =>
    ok ? { id, bg: bgOf(TONES[id]), render: (r) => <Slide {...p(r)} />, card: card && ((r) => { const s = card(w, r, t); return s ? { kind: "page", spec: s } : null; }) } : null;
  const list = [
    page("open", true, OpenSlide, openCard),
    // no `money` when nothing was priced (B76): the page counts tokens instead
    page("money", !!w.money || totalTokens(w.recap.tokens) > 0, MoneySlide, moneyCard),
    page("team", topModels(w.models).length > 0, TeamSlide, teamCard),
    page("work", (w.tools?.totalCalls || w.autonomy?.toolCalls || 0) > 0, WorkSlide, workCard),
    page("code", !!w.code && w.code.linesAdded > 0, CodeSlide, codeCard),
    // pages fed by the background transcript scan stay in the story while it runs (a quiet pending note), 0.26.2
    page("mountain", w.longestSessions.length > 0 || !!w.transcriptsPending, MountainSlide, mountainCard),
    page("words", !!topHabit(w.habits) || !!w.transcriptsPending, WordsSlide, wordsCard),
    page("wait", !!w.waiting && w.waiting.youWaitedMs + w.waiting.agentWaitedMs > 0, WaitSlide, waitCard),
    page("rhythm", true, RhythmSlide, rhythmCard),
    // no prompts once the scan is done: the digest has nothing personal to read (an imported result still shows)
    (w.prompts > 0 || !!w.transcriptsPending || !!w.agent) && { id: "agent", bg: bgOf(TONES.agent), render: () => extra("agent") },
    // no persona (no captured detail): the story ends on the numbers finale instead of the reveal
    w.personaV2 && { id: "persona", bg: personaBg, render: (r: boolean) => <PersonaSlide {...p(r)} />, card: (r: boolean) => ({ kind: "poster" as const, spec: posterSpec(w, r, t, ring) }) },
    { id: "finale", bg: personaBg, render: () => extra("finale") },
  ];
  return list.filter((x): x is Page => !!x);
}

function Stars() {
  const stars = useMemo(
    () =>
      Array.from({ length: 60 }, (_, k) => {
        const r = (n: number) => ((Math.sin(k * 12.9898 + n * 78.233) * 43758.5453) % 1 + 1) % 1;
        return { left: `${r(1) * 100}%`, top: `${r(2) * 70}%`, size: 1 + r(3) * 2.2, delay: `${-r(4) * 3}s` };
      }),
    [],
  );
  return (
    <div className="absolute inset-0">
      {stars.map((s, k) => (
        <span key={k} className="wb-star" style={{ left: s.left, top: s.top, width: s.size, height: s.size, animationDelay: s.delay }} />
      ))}
    </div>
  );
}

function Deleted({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="fixed inset-0 flex flex-col items-center justify-center gap-5 bg-[#12081f] text-white">
      <div className="text-[18px]">{t("wrapped.share.deleted")}</div>
      <button type="button" onClick={onClose} className="h-10 rounded-full bg-white px-5 text-[14px] font-semibold text-[#12081f]">
        {t("wrapped.close")}
      </button>
    </div>
  );
}
