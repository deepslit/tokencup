import "./i18n";
import "./wrapped.css";
import type { Harness, WrappedProgress, YearWrapped } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, ChevronLeft, ChevronRight, Eye, EyeOff, Share2, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useCallback, useEffect, useMemo, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { flushSync } from "react-dom";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { useSettings, useSyncStatus } from "@/data/queries";
import { source, sourceKind } from "@/data/source";
import { useApplySettings } from "@/hooks/useApplySettings";
import { useWindowActive } from "@/hooks";
import { cn } from "@/lib/cn";
import { int, tokens, totalTokens } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { spring } from "@/lib/motion";
import { AgentSlide } from "./AgentSlide";
import { DevProfiles } from "./DevProfiles";
import { collectible } from "./collection";
import { showcase } from "./Showcase";
import { useLineup, useSessionRidge, useWrappedHeatmap, useAgentImportedEvent, useWrappedUpdatedEvent, useYearWrapped } from "./hooks";
import { wrappedYear } from "./season";
import { ShareSheet, type CardOf } from "./ShareSheet";
import { ShareSlide } from "./ShareSlide";
import { Soundtrack } from "./Soundtrack";
import type { ShareSpec } from "./shareCard";
import { MountainSlide, mountainCard, PersonaSlide, posterSpec, RhythmSlide, rhythmCard, WordsSlide, wordsCard } from "./slides";
import { bgOf, spanOf, useYearActivity, CodeSlide, codeCard, MoneySlide, moneyCard, OpenSlide, openCard, TONES, WaitSlide, waitCard, WorkSlide, workCard, type PageId } from "./story";
import { scanCoverage, hasAnnualActivity, firstImportCount, storyReady, measuredCode, personaPalette, wordHighlight } from "./model";
import { fmtDate, In } from "./ui";
import { YearRing } from "./visuals";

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
// Just the page id, in this window only. Never persist report contents.
const bookmarks = new Map<number, string>();

/** Full-screen, story-style year-end easter egg (`/wrapped`, outside the app shell). */
export function WrappedPage() {
  const { t } = useTranslation();
  useApplySettings();
  const navigate = useNavigate();
  const qc = useQueryClient();
  const year = useMemo(() => Number(new URLSearchParams(location.search).get("year")) || wrappedYear(), []);
  const [deleted, setDeleted] = useState(false);
  const visible = useWindowActive();
  // On a new installation let the first import create the usage rows and
  // checkpoints. Don't race it with a second pass or cache an empty year.
  const sync = useSyncStatus(visible && !deleted);
  const [waitingForImport, setWaitingForImport] = useState(false);
  const importing = firstImportCount(sync.data, waitingForImport);
  useEffect(() => { setWaitingForImport(importing !== null); }, [importing]);
  const canRead = !deleted && !!sync.data && !sync.isError && importing === null;
  const q = useYearWrapped(year, canRead);
  const syncFailed = sync.isError;
  useAgentImportedEvent(year, !deleted);
  useWrappedUpdatedEvent(year, !deleted);
  const settings = useSettings();
  const [redact, setRedact] = useState<boolean | null>(null);
  const red = redact ?? settings.data?.redactProjectsInShare ?? true;
  // Revealing the poster's price analogy must never reveal messages on other slides.
  const [hideComparison, setHideComparison] = useState<boolean | null>(null);
  const posterRed = hideComparison ?? red;
  const [[pageId, dir], setPage] = useState<[string, number]>(["intro", 1]);
  const [bookmark, setBookmark] = useState(() => bookmarks.get(year));
  const [deleting, setDeleting] = useState(false);
  const [sheet, setSheet] = useState<{ id: string; build: (redact: boolean) => CardOf | null } | null>(null);
  const posterSheet = sheet?.id === "persona" || sheet?.id === "usage";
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
      bookmarks.delete(year);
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

  // The cover can show daily highlights immediately. Build the entire deck
  // only after the background scan, so every navigation path sees one order.
  const checking = q.isFetching && !q.isFetchedAfterMount;
  const preparing = visible && canRead && !checking;
  const activity = useYearActivity(year, preparing && !!q.data, q.data?.generatedMs);
  const heatmap = useWrappedHeatmap(year, preparing && !!q.data, q.data?.generatedMs);
  const details = useLineup(q.data, preparing);
  const ridge = useSessionRidge(q.data?.longestSessions[0], preparing);
  // Only decode this year's character. Wait on the cover, and use a
  // procedural constellation if the installed asset cannot be decoded.
  const character = collectible(measuredCode(q.data?.personaV2))?.code;
  const art = useQuery({
    queryKey: ["wrapped-art", character],
    enabled: !!character && visible && canRead,
    staleTime: Infinity, retry: false, gcTime: 60_000,
    queryFn: async () => {
      const image = new Image();
      image.src = `/wrapped/cast/${character}.webp`;
      await image.decode();
      return image;
    },
  });
  const empty = !!q.data && storyReady(q.data) && !hasAnnualActivity(q.data);
  const ready = canRead && !checking && !q.isError && !empty && storyReady(q.data, details.isPending, heatmap.isPending, ridge.loading, !!character && art.isPending);
  const [awardPage, setAwardPage] = useState(0);
  const [versusModels, setVersusModels] = useState(false);
  const slides = useMemo<SlideDef[]>(() => {
    const w = q.data;
    const visit = (id: string) => setPage([id, 1]);
    const pages = w && ready ? pagesOf(w, t, (id) => {
      if (id === "agent") return <AgentSlide w={w} />;
      return <ShareSlide w={w} figure={art.data} ring={activity?.rays} redact={posterRed} setRedact={setHideComparison} onAgain={() => { bookmarks.delete(year); setBookmark(undefined); setPage(["intro", -1]); }} onDelete={() => void remove()} deleting={deleting} failed={deleteFailed} />;
    }, showcase(w, details.data ?? null, { awardPage, setAwardPage, versusModels, setVersusModels }, activity?.half), activity?.rays, art.data) : [];
    const resume = pages.find((p) => p.id === bookmark)?.id;
    const preview = w && canRead && !checking && !q.isError && !ready && hasAnnualActivity(w) ? () => setSheet({
      id: "usage",
      build: (hide) => ({ kind: "poster", spec: posterSpec({ ...w, personaV2: null }, hide, t, activity?.rays) }),
    }) : undefined;
    const intro: SlideDef = {
      id: "intro", bg: INTRO_BG,
      render: () => <Intro year={year} w={w} empty={empty} ready={ready} importing={importing} activity={activity} error={syncFailed ? sync.error : q.error} retry={() => {
          if (syncFailed) void sync.refetch();
          else {
            if (empty) void qc.invalidateQueries({ queryKey: ["wrapped", year, "heatmap"] });
            void q.refetch();
          }
        }}
        visit={visit} resume={resume} visible={visible} fetching={syncFailed ? sync.isFetching : q.isFetching} later={close} preview={preview} />,
    };
    return [intro, ...pages.map((p) => ({ ...p, render: () => p.render(red) }))];
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [qc, empty, canRead, checking, q.isError, q.data, q.error, q.isFetching, syncFailed, sync.error, sync.isFetching, art.data, details.data, awardPage, versusModels, importing, ready, red, posterRed, year, deleting, deleteFailed, t, activity, bookmark, visible, close]);

  const n = slides.length;
  const i = Math.max(0, slides.findIndex((s) => s.id === pageId));
  const cur = slides[i];
  const go = useCallback((d: number) => setPage(([id]) => {
    const index = slides.findIndex((s) => s.id === id);
    return [slides[Math.max(0, Math.min(slides.length - 1, index + d))].id, d];
  }), [slides]);
  useEffect(() => {
    if (deleted || cur.id === "intro") return;
    if (cur.id === "finale") bookmarks.delete(year);
    else bookmarks.set(year, cur.id);
  }, [cur.id, deleted, year]);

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

  const onTap = (e: MouseEvent) => {
    if (sheet || deleting || n < 2) return;
    if ((e.target as HTMLElement).closest("button, a, input, textarea, label, details, pre, [data-stop]")) return;
    if (window.getSelection()?.toString()) return;
    go(e.clientX < window.innerWidth * BACK_ZONE ? -1 : 1);
  };
  const shareable = !!cur.card;

  return (
    <div className="fixed inset-0 overflow-clip bg-[#0b0915] text-white">
      <AnimatePresence initial={false}>
        <motion.div key={cur.id} className="absolute inset-0 overflow-clip" initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: 0.34 }}>
          <div className="wb-drift absolute -inset-[10%]" style={{ background: cur.bg }} />
          {cur.id === "rhythm" && <Stars />}
        </motion.div>
      </AnimatePresence>
      <div className="pointer-events-none absolute inset-0 bg-[radial-gradient(transparent_55%,rgb(0_0_0/0.35))]" />

      {/* progress + chrome */}
      <header className="pointer-events-none absolute inset-x-0 top-0 z-20 flex items-center gap-4 px-6 pt-5 [&>*]:pointer-events-auto">
        <div className="flex flex-1 gap-1.5">
          {ready && slides.map((s, k) => (
            <button key={s.id} type="button" aria-label={`${k + 1}/${n}`} aria-current={k === i ? "step" : undefined} onClick={() => setPage([s.id, k > i ? 1 : -1])} className="h-4 flex-1 py-1.5">
              <span className="block h-1 overflow-hidden rounded-full bg-white/20">
                <motion.span className="block h-full rounded-full bg-white" initial={false} animate={{ width: k < i ? "100%" : k === i ? "100%" : "0%" }} transition={{ duration: k === i ? 0.6 : 0.2 }} />
              </span>
            </button>
          ))}
        </div>
        <span className="hidden font-display text-[13px] text-white/60 md:block">{t("wrapped.title", { year })}</span>
        <Soundtrack visible={visible} intro={cur.id === "intro"} />
        {shareable && (
          <button type="button" title={t("wrapped.v2.share")} aria-label={t("wrapped.v2.share")} onClick={() => cur.card && setSheet({ id: cur.id, build: cur.card })} className="flex h-9 items-center gap-1.5 rounded-full bg-white/10 px-3.5 text-[13px] text-white/85 hover:bg-white/20">
            <Share2 size={15} /> {t("wrapped.v2.share")}
          </button>
        )}
        {ready && cur.id !== "finale" && cur.id !== "agent" && (
          <button type="button" title={t("wrapped.v2.redact")} aria-label={t("wrapped.v2.redact")} aria-pressed={red} onClick={() => { setRedact(!red); setHideComparison(null); }} className={cn("flex size-9 items-center justify-center rounded-full text-white/80 hover:bg-white/20", red ? "bg-white/25" : "bg-white/10")}>
            {red ? <EyeOff size={16} /> : <Eye size={16} />}
          </button>
        )}
        <button type="button" aria-label={t("wrapped.close")} onClick={close} className="flex size-9 items-center justify-center rounded-full bg-white/10 text-white/80 hover:bg-white/20">
          <X size={17} />
        </button>
      </header>

      <main
        data-slide={cur.id}
        className="wb-main absolute inset-0 z-10"
        onClick={onTap}
        onMouseMove={(e) => {
          // the cursor says which way a click goes; the attribute only changes when crossing the strip
          const back = String(i > 0 && e.clientX < window.innerWidth * BACK_ZONE);
          if (e.currentTarget.dataset.back !== back) e.currentTarget.dataset.back = back;
        }}
      >
        <AnimatePresence custom={dir} initial={false}>
          <motion.section
            key={cur.id}
            custom={dir}
            variants={{
              enter: (d: number) => ({ opacity: 0, x: d * 30, scale: 0.98 }),
              center: { opacity: 1, x: 0, scale: 1 },
              exit: (d: number) => ({ opacity: 0, x: d * -24, scale: 0.99, transition: { duration: 0.12 } }),
            }}
            initial="enter"
            animate="center"
            exit="exit"
            transition={{ ...spring.snappy, opacity: { duration: 0.16 } }}
            className={cn("no-scrollbar absolute inset-x-0 inset-y-16 flex overflow-y-auto px-[clamp(24px,7vw,120px)] py-3", n > 1 && "wb-tap")}
          >
            <div className="m-auto flex w-full max-w-[1080px]">{cur.render()}</div>
            {/* page hero art slot (art/index.ts), behind the content */}
          </motion.section>
        </AnimatePresence>
      </main>

      {sheet && <ShareSheet id={sheet.id} year={year} build={sheet.build} redact={posterSheet ? posterRed : red} setRedact={posterSheet ? setHideComparison : (hide) => { setRedact(hide); setHideComparison(null); }} onClose={() => setSheet(null)} />}
      {n > 1 && (
        <footer className="pointer-events-none absolute inset-x-0 bottom-0 z-20 flex items-center justify-between px-6 pb-5 [&>button]:pointer-events-auto">
          <NavBtn dir={-1} disabled={i === 0} onClick={() => go(-1)} label={t("wrapped.prev")} />
          <div className="text-[13px] text-white/75">{t("wrapped.tapHint")}</div>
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

type IntroProps = {
  empty: boolean;
  ready: boolean;
  importing: number | null;
  year: number;
  w?: YearWrapped;
  activity: ReturnType<typeof useYearActivity>;
  error: unknown;
  retry: () => void;
  visit: (id: string) => void;
  resume?: string;
  visible: boolean;
  fetching: boolean;
  later: () => void;
  preview?: () => void;
};

function Preparing({ w, year, error, retry, visible, fetching, later, preview }: IntroProps) {
  const { t } = useTranslation();
  const [slow, setSlow] = useState(false);
  const [stalled, setStalled] = useState(false);
  const start = useRef(Date.now());
  const [event, setEvent] = useState<WrappedProgress>();
  const current = useRef(w?.generatedMs);
  useEffect(() => { current.current = w?.generatedMs; }, [w?.generatedMs]);
  useEffect(() => {
    let active = true;
    const off = source().onWrappedProgress?.((p) => {
      if (!active || year !== p.year || (current.current != null && p.generatedMs < current.current)) return;
      setEvent(old => old && (old.generatedMs > p.generatedMs || (old.generatedMs === p.generatedMs && old.doneFiles > p.doneFiles)) ? old : p);
    });
    return () => { active = false; void off?.then(f => f(), () => {}); };
  }, [year]);
  const progress = scanCoverage(w, event);
  const step = storyReady(w) ? 3 : w ? 2 : 1;
  useEffect(() => {
    if (!visible) return;
    const elapsed = Date.now() - start.current;
    const a = window.setTimeout(() => setSlow(true), Math.max(0, 12_000 - elapsed));
    return () => window.clearTimeout(a);
  }, [visible]);
  useEffect(() => {
    if (!visible) return;
    setStalled(false);
    const timer = window.setTimeout(() => setStalled(true), 45_000);
    return () => window.clearTimeout(timer);
  }, [event?.doneFiles, event?.doneBytes, visible]);

  const failed = !!error && !fetching;
  const phase = t(step === 1 ? "wrapped.v2.loading.base" : step === 2 ? "wrapped.v2.loading.chats" : "wrapped.v2.loading.charts");
  const stage = t("wrapped.v2.loading.status", { step });
  const estimate = !progress || stalled ? "" : progress.finished ? t("wrapped.v2.loading.finishing")
    : progress.seconds >= 60 ? t("wrapped.v2.loading.minutes", { n: Math.ceil(progress.seconds / 60) })
    : progress.seconds > 0 ? t("wrapped.v2.loading.seconds", { n: progress.seconds })
    : t("wrapped.v2.loading.estimating");
  return (
    <div className="wb-preparing w-full max-w-[412px]">
      <div role="status" className="flex items-baseline justify-between gap-3">
        <span className="text-[16px] font-semibold">
          {failed ? t("wrapped.v2.loading.failed") : fetching && w ? t("wrapped.v2.loading.checking") : phase}
        </span>
        {!failed && <span className="shrink-0 text-[13px] text-white/70">{stage}</span>}
      </div>
      {!failed && progress ? (
        <div className="mt-3">
          <div role="progressbar" aria-label={phase} aria-valuenow={progress.percent} aria-valuemin={0} aria-valuemax={100}
            className="h-1.5 overflow-hidden rounded-full bg-white/20">
            <div className="h-full rounded-full bg-gradient-to-r from-[#ff9b95] to-[#ffe58d] motion-safe:transition-[width] motion-safe:duration-300"
              style={{ width: progress.percent + "%" }} />
          </div>
          <div className="mt-2 flex flex-wrap items-baseline justify-between gap-x-3 text-[13px] text-white/80 tabular-nums">
            <span><strong className="mr-2 text-[#ffe1bb]">{progress.percent}%</strong>
              {t("wrapped.v2.loading.files", { done: int(progress.doneFiles), total: int(progress.totalFiles) })}</span>
            <span>{estimate}</span>
          </div>
          {progress.reusedFiles > 0 && <p className="mt-1 text-[12px] text-white/70">{t("wrapped.v2.loading.reused", { n: int(progress.reusedFiles) })}</p>}
        </div>
      ) : !failed && (
        <div role="progressbar" aria-label={phase} aria-valuetext={stage} className="mt-3 flex gap-1.5">
          {[1, 2, 3].map(i => (
            <div key={i} className="h-1.5 flex-1 overflow-hidden rounded-full bg-white/20">
              {i < step && <div className="h-full bg-[#ffcfab]" />}
              {i === step && <div className="wb-progress h-full w-1/3 rounded-full bg-gradient-to-r from-[#ff9b95] to-[#ffe58d]" />}
            </div>
          ))}
        </div>
      )}
      <p className="mt-3 text-[13px] leading-relaxed text-white/70">
        {failed ? t("wrapped.v2.localStory") : t(stalled && w ? "wrapped.v2.loading.retry" : "wrapped.v2.loading.hint")}
      </p>
      <div className="mt-4 flex flex-wrap items-center gap-2 text-[14px]">
        {(failed || (stalled && w)) && (
          <button type="button" onClick={retry} disabled={fetching} className="rounded-full bg-white px-4 py-2 font-semibold text-[#2a0f45] disabled:opacity-60">
            {t(failed ? "pageStatus.retry" : "wrapped.v2.check")}
          </button>
        )}
        {(slow || failed) && preview && (
          <button type="button" onClick={preview} className="rounded-full bg-white/15 px-4 py-2 hover:bg-white/25">{t("wrapped.v2.loading.preview")}</button>
        )}
        <button type="button" onClick={later} className="rounded-full px-4 py-2 ring-1 ring-white/25 hover:bg-white/15">
          {t("wrapped.v2.later")}
        </button>
      </div>
    </div>
  );
}

function Intro(props: IntroProps) {
  const { year, w, activity, visit, resume } = props;
  const { t } = useTranslation();
  const [pick, setPick] = useState<"first" | "peak" | "last">("peak");
  const days = activity?.days;
  const day = days?.[pick];
  const used = w?.recap.byHarness.map((b) => b.harness).filter((h): h is Harness => !!h) ?? [];
  return (
    <div className="grid w-full items-center gap-8 md:grid-cols-[1.12fr_1fr]">
      <div className="flex flex-col items-start gap-[clamp(12px,calc(6vh_-_22px),24px)]">
        <In>
          <div className="text-[14px] font-semibold tracking-[0.24em] text-white/70 uppercase">{t("wrapped.intro.kicker")}</div>
          <h1 className={cn("mt-3 font-display leading-[0.98] font-semibold whitespace-pre-line",
            props.ready ? "text-[clamp(44px,min(8.2vw,calc(19vh_-_55px)),108px)]"
              : "text-[clamp(40px,min(8.2vw,calc(21vh_-_86px)),108px)]")}>
            <span className="wb-shine">{t("wrapped.intro.title", { year })}</span>
          </h1>
        </In>
        <div className="flex min-h-8 flex-wrap items-center gap-x-3 gap-y-2">
          {used.length > 0 && (
            <span className="wb-cover-marks inline-flex flex-wrap gap-1.5">
              {used.slice(0, 8).map((h) => (
                <span key={h} className="inline-flex size-8 shrink-0 items-center justify-center rounded-full bg-white/95">
                  <HarnessLogo harness={h} size={21} title={harnessMeta(h).name} />
                </span>
              ))}
            </span>
          )}
          <p className="text-[15px] text-white/80">
            {w && used.length ? t("wrapped.intro.sub", { n: used.length, context: spanOf(w) }) : t("wrapped.v2.localStory")}
          </p>
        </div>
        {import.meta.env.DEV && sourceKind === "mock" && <DevProfiles />}
        <div className="min-h-[124px] w-full">
          {props.importing !== null && !props.error ? (
            <div className="max-w-[412px]">
              <p role="status" className="font-semibold">{t("sync.firstTitle")}</p>
              <div className="mt-3 h-1.5 overflow-hidden rounded-full bg-white/20">
                <div className="wb-progress h-full w-1/3 rounded-full bg-gradient-to-r from-[#ff9b95] to-[#ffe58d]" />
              </div>
              <p className="mt-3 text-sm text-white/75">{t("sync.firstDesc", { n: int(props.importing) })}</p>
              <button type="button" onClick={props.later} className="mt-4 rounded-full px-4 py-2 text-sm ring-1 ring-white/25 hover:bg-white/15">{t("wrapped.v2.later")}</button>
            </div>
          ) : props.empty && !props.error && !props.fetching ? (
            <div>
              <p role="status" className="font-semibold">{t("wrapped.v2.emptyYear", { year })}</p>
              <button type="button" onClick={props.retry} className="mt-4 rounded-full bg-white px-5 py-2 text-sm font-semibold text-[#2a0f45]">{t("wrapped.v2.recheck")}</button>
            </div>
          ) : !props.ready ? <Preparing {...props} /> : (
            <>
              <div className="mb-4 flex items-center gap-2 text-[14px] font-medium text-[#ffe1bb]" role="status">
                <Check size={17} /> {t("wrapped.v2.ready")}
              </div>
              <div className="flex flex-wrap items-center gap-3">
                <button type="button" onClick={() => visit(resume ?? "open")}
                  className="inline-flex h-12 items-center gap-2 rounded-full bg-white px-6 text-[16px] font-semibold text-[#2a0f45] shadow-lg transition active:scale-[0.97] disabled:opacity-60">
                  {resume ? t("wrapped.v2.resume") : t("wrapped.intro.start")} <ChevronRight size={18} />
                </button>
                {resume && <button type="button" className="text-[14px] text-white/80 hover:text-white" onClick={() => visit("open")}>{t("wrapped.share.again")}</button>}
                {w && <button type="button" onClick={() => visit("finale")} className="inline-flex h-12 items-center gap-2 rounded-full bg-white/10 px-5 text-[14px] ring-1 ring-white/20 hover:bg-white/20">
                  <Share2 size={15} /> {t("wrapped.v2.posterNow")}
                </button>}
              </div>
            </>
          )}
        </div>
      </div>
      {day && days && (
        <In i={1} className="flex flex-col items-center gap-5 text-center">
          <div className="relative flex aspect-square w-[min(40vw,55vh,440px)] min-w-[280px] items-center justify-center">
            {activity.rays && <YearRing rays={activity.rays} year={year} selected={day.date} className="absolute inset-0 w-full" />}
            <div aria-live="polite" className="relative flex flex-col gap-1">
              <span className="text-[clamp(11px,min(1.22vw,1.9vh),15px)] text-white/75">{fmtDate(Date.parse(day.date + "T12:00:00"))}</span>
              <span className="font-display text-[clamp(18px,2.25vw,31px)] leading-tight font-semibold text-[#ffcfab]">{tokens(day.tokens, 1)}</span>
              <span className="text-[11px] tracking-[0.12em] text-white/60 uppercase">tokens</span>
            </div>
          </div>
          <div className="flex rounded-full bg-black/20 p-1 ring-1 ring-white/15">
            {(["first", "peak", "last"] as const).map((id) => (
              <button type="button" key={id} aria-pressed={pick === id} onClick={() => setPick(id)}
                className={cn("rounded-full px-4 py-2 text-[13px]", pick === id ? "bg-white text-[#241537]" : "text-white/75 hover:text-white")}>
                {t(`wrapped.v2.days.${id}`)}
              </button>
            ))}
          </div>
        </In>
      )}
    </div>
  );
}

type Page = { id: string; bg: string; render: (redact: boolean) => ReactNode; card?: (redact: boolean) => CardOf | null };

/** Year Wrapped: pages without data are left out, never shown empty. `extra` renders the agent and finale pages. */
function pagesOf(w: YearWrapped, t: TFunction, extra: (id: "agent" | "finale") => ReactNode, features: ReturnType<typeof showcase>, ring?: number[] | null, figure?: HTMLImageElement): Page[] {
  const p = (redact: boolean) => ({ w, redact });
  // the persona pages take the persona's palette (night = cool, day = warm)
  const code = measuredCode(w.personaV2);
  const personaBg = bgOf(code ? personaPalette(code).colors : TONES.persona);
  const page = (id: PageId, ok: boolean, Slide: (x: { w: YearWrapped; redact: boolean }) => ReactNode, card?: (w: YearWrapped, redact: boolean, t: TFunction) => ShareSpec | null): Page | null =>
    ok ? { id, bg: bgOf(TONES[id]), render: (r) => <Slide {...p(r)} />, card: card && ((r) => { const s = card(w, r, t); return s ? { kind: "page", spec: s } : null; }) } : null;
  const list: (Page | null | false | undefined)[] = [
    page("open", true, OpenSlide, openCard),
    // no `money` when nothing was priced (B76): the page counts tokens instead
    page("money", (w.money?.apiEquivalentUsd ?? 0) > 0 || totalTokens(w.recap.tokens) > 0, MoneySlide, moneyCard),
    features.team,
    features.race,
    features.era,
    page("work", (w.tools?.totalCalls || w.autonomy?.toolCalls || 0) > 0, WorkSlide, workCard),
    page("code", !!w.code && w.code.linesAdded > 0, CodeSlide, codeCard),
    features.depth,
    page("wait", !!w.waiting && w.waiting.youWaitedMs + w.waiting.agentWaitedMs > 0, WaitSlide, waitCard),
    features.duel,
    page("rhythm", w.recap.rhythm.some(c => c.requests > 0), RhythmSlide, rhythmCard),
    // Skip unavailable sections, e.g. imported-only history.
    page("mountain", w.longestSessions.length > 0, MountainSlide, mountainCard),
    page("words", !!wordHighlight(w), WordsSlide, wordsCard),
    // no prompts once the scan is done: the digest has nothing personal to read (an imported result still shows)
    (w.prompts > 0 || !!w.agent) && { id: "agent", bg: bgOf(TONES.agent), render: () => extra("agent") },
    features.medals,
    // no persona (no captured detail): the story ends on the numbers finale instead of the reveal
    w.personaV2 && { id: "persona", bg: personaBg, render: (r: boolean) => <PersonaSlide {...p(r)} />, card: (r: boolean) => ({ kind: "poster" as const, spec: posterSpec(w, r, t, ring, figure) }) },
    features.portrait,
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
