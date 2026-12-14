import type { MergeCandidate, MergeSignal, ProjectSummary, TimeRange } from "@tokencup/contract";
import { Check, FolderGit2, Merge, Search, Sparkles } from "lucide-react";
import { useMemo, useRef, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { HarnessStack } from "@/components/ui/HarnessLogo";
import { Pager } from "@/components/ui/Pager";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { searchProjects } from "@/lib/projectSearch";
import { Skeleton } from "@/components/ui/misc";
import { Sheet } from "@/components/ui/Sheet";
import { RowCost } from "@/components/ui/Cost";
import { useMergeCandidates, useProject, useProjectActions, useProjects } from "@/data/queries";
import { cn } from "@/lib/cn";
import { lastDays } from "@/lib/range";

const PAGE = 20;

/** The backend's window for "which one is the main project" (PROJECT-MERGE.md: cost in the last 90 days). */
export const last90 = (): TimeRange => lastDays(90);
/** Names for projects quiet for 90 days: get_merge_candidates / likely_part rank every project the store knows
 *  (B41), so an old deleted worktree can be a source or a candidate without being in the 90-day list. */
export const lastYear = (): TimeRange => lastDays(365);

/** Reasons as short chips. `folder_gone` only ever adds to the others, so it reads quieter. */
export function SignalChips({ signals, strong }: { signals: MergeSignal[]; strong?: boolean }) {
  const { t } = useTranslation();
  return (
    <span className="flex flex-wrap gap-1">
      {signals.map((s) => (
        <span
          key={s}
          className={cn(
            "rounded-full px-1.5 py-px text-[10.5px] leading-[16px]",
            s === "folder_gone" ? "text-ink-4 ring-1 ring-[var(--hairline)]" : strong ? "bg-accent-soft text-accent" : "bg-[var(--hairline-2)] text-ink-2",
          )}
        >
          {t(`projects.merge.signals.${s}`)}
        </span>
      ))}
    </span>
  );
}

/**
 * "把 X 合并到…" (PROJECT-MERGE.md §3): the likely targets first with their reasons, then every other project by
 * cost, one search box over both. ↑ / ↓ move, Enter picks, Enter again merges. Without `get_merge_candidates`
 * (backend before B41) only the cost-sorted list shows.
 */
export function MergePicker({ sourceId, onClose, onMerged }: { sourceId: string | null; onClose: () => void; onMerged?: (target: ProjectSummary, ruleId: string) => void }) {
  const { t } = useTranslation();
  const src = useProject(sourceId, useMemo(lastYear, [sourceId]));
  return (
    <Sheet open={sourceId != null} onClose={onClose} label={t("common.close")} title={t("projects.merge.title", { name: src.data?.name ?? "…" })}>
      {sourceId && <PickerBody sourceId={sourceId} sourceName={src.data?.name ?? ""} onClose={onClose} onMerged={onMerged} />}
    </Sheet>
  );
}

function PickerBody({ sourceId, sourceName, onClose, onMerged }: { sourceId: string; sourceName: string; onClose: () => void; onMerged?: (target: ProjectSummary, ruleId: string) => void }) {
  const { t } = useTranslation();
  const range = useMemo(last90, []);
  const projects = useProjects(range);
  const wide = useProjects(useMemo(lastYear, []));
  const cands = useMergeCandidates(sourceId);
  const act = useProjectActions();
  const [q, setQ] = useState("");
  const [active, setActive] = useState(0);
  const [target, setTarget] = useState<string | null>(null);

  const [submitting, setSubmitting] = useState(false);
  const submittingRef = useRef(false);
  const { likely, others, recent } = useMemo(() => {
    const recent = new Map((projects.data ?? []).map((p) => [p.id, p]));
    const all = new Map([...recent, ...(wide.data ?? []).map((p) => [p.id, p] as const)]);
    const matches = searchProjects([...all.values()].filter((p) => p.id !== sourceId), q);
    const byId = new Map(matches.map((p) => [p.id, recent.get(p.id) ?? p]));
    const likely = (cands.data ?? []).flatMap((c): { p: ProjectSummary; c: MergeCandidate }[] => {
      const p = byId.get(c.projectId);
      return p ? [{ p, c }] : [];
    });
    const ids = new Set(likely.map(({ p }) => p.id));
    const others = [...byId.values()].filter((p) => !ids.has(p.id));
    return { likely, others, recent };
  }, [projects.data, wide.data, cands.data, q, sourceId]);
  const items = useMemo(() => [...likely.map((x) => x.p), ...others], [likely, others]);
  const index = Math.max(0, Math.min(active, items.length - 1));
  const page = Math.floor(index / PAGE);
  const offset = page * PAGE;
  const rows = items.slice(offset, offset + PAGE);
  const picked = rows.find((p) => p.id === target);
  const move = (nextIndex: number) => {
    const next = Math.max(0, Math.min(items.length - 1, nextIndex));
    if (Math.floor(next / PAGE) !== page) setTarget(null);
    setActive(next);
    requestAnimationFrame(() => document.getElementById(`mp-row-${next}`)?.scrollIntoView({ block: "nearest" }));
  };

  const merge = () => {
    if (!picked || submittingRef.current) return;
    submittingRef.current = true;
    setSubmitting(true);
    // The target stays the project. The callback also runs when the refresh unmounts its source row.
    act.merge
      .mutateAsync({ ids: [picked.id, sourceId], name: picked.name })
      .then((rule) => {
        onMerged?.(picked, rule.id);
        onClose();
      })
      .catch(() => {
        submittingRef.current = false;
        setSubmitting(false);
      });
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.nativeEvent.isComposing || submittingRef.current) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      move(index + (e.key === "ArrowDown" ? 1 : -1));
    } else if (e.key === "PageDown" || e.key === "PageUp") {
      e.preventDefault();
      move(index + (e.key === "PageDown" ? PAGE : -PAGE));
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (e.repeat) return;
      const p = items[index];
      if (p && p.id === target) merge();
      else if (p) setTarget(p.id);
    }
  };

  const row = (p: ProjectSummary, i: number, c?: MergeCandidate) => (
    <li key={p.id} id={`mp-row-${i}`} className="scroll-mt-14 scroll-mb-24">
      <button
        type="button"
        aria-pressed={target === p.id}
        title={p.rootPath}
        disabled={submitting}
        onPointerMove={(e) => e.pointerType === "mouse" && i !== index && setActive(i)}
        onClick={() => { setTarget(p.id); setActive(i); }}
        onDoubleClick={() => { if (p.id === target) merge(); }}
        className={cn(
          "flex w-full items-center gap-2.5 rounded-[14px] px-2.5 py-2 text-left",
          i === index && "bg-[var(--hairline-2)]",
          target === p.id && "ring-1 ring-[var(--accent)]",
        )}
      >
        <span className={cn("flex size-7 shrink-0 items-center justify-center rounded-[10px]", target === p.id ? "bg-capsule text-on-ink" : "sunken text-ink-3")}>
          {target === p.id ? <Check size={13} /> : <FolderGit2 size={13} />}
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-1.5">
            <span className="truncate text-[13px] text-ink">{p.name}</span>
            <HarnessStack harnesses={p.harnesses.slice(0, 3)} size={12} />
          </span>
          <span className="block truncate font-mono text-[10.5px] text-ink-4">{p.rootPath}</span>
          {c && (
            <span className="mt-1 block">
              <SignalChips signals={c.signals} strong={c.score >= 0.5} />
            </span>
          )}
        </span>
        <span className="num shrink-0 text-right text-[12px] text-ink-3">
          <RowCost row={p} units />
          <small className="block text-[10.5px]">{t(recent.has(p.id) ? "projects.merge.recent" : "projects.merge.annual")}</small>
        </span>
      </button>
    </li>
  );

  return (
    <div className="flex flex-col gap-2">
      <div className="sticky top-0 z-10 flex items-center gap-2 bg-[var(--widget-bg)] px-1 py-1">
        <label className="sunken flex h-10 min-w-0 flex-1 items-center gap-2 rounded-full px-3.5 text-ink-3 focus-within:ring-2 focus-within:ring-ink-3">
          <Search size={14} />
          <input
            data-initial-focus
            disabled={submitting}
            aria-label={t("projects.merge.search")}
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setTarget(null);
              setActive(0);
              const scroller = e.currentTarget.closest("[data-sheet-body]");
              if (scroller) scroller.scrollTop = 0;
            }}
            onKeyDown={onKey}
            placeholder={t("projects.merge.search")}
            className="min-w-0 flex-1 bg-transparent text-[13px] text-ink outline-none placeholder:text-ink-4"
          />
        </label>
        {items.length > PAGE && <Pager page={page} total={items.length} hasNext={offset + PAGE < items.length}
          busy={submitting} onFirst={() => move(0)} onPrev={() => move(offset - PAGE)} onNext={() => move(offset + PAGE)} />}
      </div>
      <span className="sr-only" aria-live="polite">{items[index]?.name}</span>
      {(projects.isError || wide.isError) && <ReadFailed busy={projects.isFetching || wide.isFetching}
        retry={() => { if (projects.isError) void projects.refetch(); if (wide.isError) void wide.refetch(); }} />}
      {cands.isLoading && (
        <div className="flex flex-col gap-1.5 px-1">
          <Skeleton className="h-12" />
          <Skeleton className="h-12" />
        </div>
      )}
      {/* B44 keeps only confident candidates (≤ 5, often none): say so plainly, then the whole list */}
      {page === 0 && cands.data && likely.length === 0 && !q.trim() && (
        <div className="mx-1 flex items-center gap-2 rounded-[14px] bg-[var(--hairline-2)] px-3 py-2 text-[12px] text-ink-3">
          <Sparkles size={13} className="shrink-0 text-ink-4" />
          {t("projects.merge.noLikely")}
        </div>
      )}
      {page === 0 && likely.length > 0 && (
        <section>
          <div className="hud px-2.5 pt-1 pb-1">{t("projects.merge.likely")}</div>
          <ul className="flex flex-col gap-0.5">{likely.map((x, i) => row(x.p, i, x.c))}</ul>
        </section>
      )}
      <section>
        {likely.length > 0 && <div className="hud px-2.5 pt-2 pb-1">{t("projects.merge.others")}</div>}
        <ul className="flex flex-col gap-0.5">{rows.map((p, i) => offset + i >= likely.length && row(p, offset + i))}</ul>
        {projects.isSuccess && wide.isSuccess && !cands.isLoading && items.length === 0 && <div className="px-3 py-6 text-center text-[12px] text-ink-4">{t("projects.merge.none")}</div>}
      </section>

      <div className="sticky -bottom-2 z-10 -mx-3 -mb-2 border-t border-hairline-2 bg-[var(--widget-bg)] px-5 py-3">
        {act.merge.isError && <p role="alert" className="mb-1 text-[12px] text-bad">{t("projects.editFailed")}</p>}
        {picked ? (
          <div className="flex items-center gap-2">
            <span className="min-w-0 flex-1 truncate text-[12.5px] text-ink-2">{t("projects.merge.into", { from: sourceName, to: picked.name })}</span>
            <button type="button" disabled={submitting} onClick={() => setTarget(null)} className="h-8 shrink-0 rounded-full px-3 text-[12px] text-ink-3 hover:text-ink">
              {t("projects.merge.cancel")}
            </button>
            <button type="button" disabled={submitting} onClick={merge} className="inline-flex h-8 shrink-0 items-center gap-1 rounded-full bg-capsule px-3.5 text-[12px] text-on-ink shadow-pill active:scale-[0.97] disabled:opacity-50">
              <Merge size={12} /> {t("projects.merge.confirm")}
            </button>
          </div>
        ) : (
          <div className="flex items-center justify-between gap-3 text-[11.5px] text-ink-4">
            <span className="min-w-0">{t("projects.merge.hint")}</span>
            <span className="max-w-[45%] shrink-0 text-right">{t("projects.merge.keys")}</span>
          </div>
        )}
      </div>
    </div>
  );
}
