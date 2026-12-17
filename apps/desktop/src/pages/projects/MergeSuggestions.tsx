import type { ProjectSuggestion, ProjectSummary } from "@tokencup/contract";
import { Check, FolderGit2, Merge, Sparkles } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { HarnessStack } from "@/components/ui/HarnessLogo";
import { Sheet } from "@/components/ui/Sheet";
import { RowCost } from "@/components/ui/Cost";
import { useProjectActions, useProjects, useProjectSuggestions } from "@/data/queries";
import { cn } from "@/lib/cn";
import { relative } from "@/lib/format";
import { last90, lastYear, SignalChips } from "./MergePicker";

/* ── dismissed suggestions (one list for Settings → Projects and the Projects page) ── */

const DISMISSED_KEY = "tokencup.dismissedProjectSuggestions";
export const suggestionKey = (s: ProjectSuggestion) => [...s.projectIds].sort().join("+");

/** Ignored suggestions, by their sorted project ids: a group that gains a project shows again (new evidence). */
export function useDismissedSuggestions() {
  const [dismissed, setDismissed] = useState<string[]>(() => {
    try {
      return JSON.parse(localStorage.getItem(DISMISSED_KEY) ?? "[]") as string[];
    } catch {
      return [];
    }
  });
  const dismiss = (s: ProjectSuggestion) => {
    const next = [...new Set([...dismissed, suggestionKey(s)])];
    setDismissed(next);
    localStorage.setItem(DISMISSED_KEY, JSON.stringify(next));
  };
  return { isDismissed: (s: ProjectSuggestion) => dismissed.includes(suggestionKey(s)), dismiss };
}

/**
 * "6 个项目可能属于 render-cli · 查看" (PROJECT-MERGE.md §3): one line per `likely_part` group, best first, at most
 * two. 查看 opens the group with every source ticked, then 合并 / 忽略.
 */
export function LikelyPartBanner({ onMerged, className }: { onMerged?: (text: string, ruleId: string) => void; className?: string }) {
  const { t } = useTranslation();
  const sug = useProjectSuggestions();
  const range = useMemo(last90, []);
  const projects = useProjects(range);
  const { isDismissed, dismiss } = useDismissedSuggestions();
  const [open, setOpen] = useState<ProjectSuggestion | null>(null);
  const byId = useMemo(() => new Map((projects.data ?? []).map((p) => [p.id, p])), [projects.data]);
  const groups = (sug.data ?? []).filter((s) => s.kind === "likely_part" && s.targetId && byId.has(s.targetId) && !isDismissed(s)).slice(0, 2);
  if (groups.length === 0) return null;
  return (
    <div className={cn("flex flex-col gap-2", className)}>
      {groups.map((g) => {
        const target = byId.get(g.targetId!)!;
        const n = g.projectIds.length - 1;
        return (
          <div key={suggestionKey(g)} className="tc-notice pl-enter flex items-center gap-3 rounded-[18px] bg-accent-soft px-4 py-2.5">
            <Sparkles size={15} className="shrink-0 text-accent" />
            <span className="min-w-0 flex-1 truncate text-[13px] text-ink">{t("projects.merge.banner", { n, name: target.name })}</span>
            {g.signals && (
              <span className="hidden md:block">
                <SignalChips signals={g.signals.filter((s) => s !== "folder_gone").slice(0, 3)} />
              </span>
            )}
            <button type="button" onClick={() => dismiss(g)} className="h-8 shrink-0 rounded-full px-3 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
              {t("projects.merge.ignore")}
            </button>
            <button type="button" onClick={() => setOpen(g)} className="h-8 shrink-0 rounded-full bg-capsule px-3.5 text-[12px] text-on-ink shadow-pill active:scale-[0.97]">
              {t("projects.merge.view")}
            </button>
          </div>
        );
      })}
      <GroupSheet
        group={open}
        byId={byId}
        onClose={() => setOpen(null)}
        onIgnore={(g) => (dismiss(g), setOpen(null))}
        onMerged={(text, ruleId) => (setOpen(null), onMerged?.(text, ruleId))}
      />
    </div>
  );
}

function GroupSheet({
  group,
  byId,
  onClose,
  onIgnore,
  onMerged,
}: {
  group: ProjectSuggestion | null;
  byId: Map<string, ProjectSummary>;
  onClose: () => void;
  onIgnore: (g: ProjectSuggestion) => void;
  onMerged: (text: string, ruleId: string) => void;
}) {
  const { t } = useTranslation();
  const target = group?.targetId ? byId.get(group.targetId) : undefined;
  return (
    <Sheet open={group != null} onClose={onClose} label={t("common.close")} title={t("projects.merge.sheetTitle", { name: target?.name ?? "…" })}>
      {group && target && <GroupBody key={suggestionKey(group)} group={group} target={target} byId={byId} onIgnore={onIgnore} onMerged={onMerged} />}
    </Sheet>
  );
}

function GroupBody({
  group,
  target,
  byId,
  onIgnore,
  onMerged,
}: {
  group: ProjectSuggestion;
  target: ProjectSummary;
  byId: Map<string, ProjectSummary>;
  onIgnore: (g: ProjectSuggestion) => void;
  onMerged: (text: string, ruleId: string) => void;
}) {
  const { t } = useTranslation();
  const act = useProjectActions();
  // sources quiet for 90 days (an old, deleted worktree) aren't in byId: name them from the year list
  const wide = useProjects(useMemo(lastYear, []));
  const name = useMemo(() => new Map([...(wide.data ?? []), ...byId.values()].map((p) => [p.id, p])), [wide.data, byId]);
  const sources = group.projectIds.filter((id) => id !== target.id);
  const [checked, setChecked] = useState<Set<string>>(() => new Set(sources));
  const toggle = (id: string) =>
    setChecked((c) => {
      const n = new Set(c);
      if (n.has(id)) n.delete(id);
      else n.add(id);
      return n;
    });
  const merge = () => {
    const ids = sources.filter((id) => checked.has(id));
    if (ids.length === 0) return;
    // mutateAsync, not mutate(…, { onSuccess }): the merge refetches the suggestions, the group is gone and this
    // body unmounts before a per-call onSuccess would run, which lost the undo toast
    act.merge
      .mutateAsync({ ids: [target.id, ...ids], name: target.name })
      .then((rule) => onMerged(t("projects.merge.mergedN", { n: ids.length, name: target.name }), rule.id))
      .catch(() => {});
  };

  return (
    <div className="flex flex-col gap-3 px-2">
      <div className="sunken flex items-center gap-2.5 rounded-[16px] px-3 py-2.5">
        <span className="hud shrink-0">{t("projects.merge.target")}</span>
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-1.5">
            <span className="truncate text-[13.5px] font-medium text-ink">{target.name}</span>
            <HarnessStack harnesses={target.harnesses.slice(0, 3)} size={13} />
          </span>
          <span className="block truncate font-mono text-[10.5px] text-ink-4">{target.rootPath}</span>
        </span>
        <span className="num text-[12.5px] text-ink-2">
          <RowCost row={target} units />
        </span>
      </div>
      {group.signals && group.signals.length > 0 && (
        <div className="flex flex-wrap items-center gap-2 px-1 text-[11.5px] text-ink-3">
          {t("projects.merge.because")}
          <SignalChips signals={group.signals} strong />
        </div>
      )}
      <ul className="flex flex-col gap-0.5">
        {sources.map((id) => {
          const p = name.get(id);
          const on = checked.has(id);
          return (
            <li key={id}>
              <button type="button" role="checkbox" aria-checked={on} onClick={() => toggle(id)} className="flex w-full items-center gap-2.5 rounded-[14px] px-2.5 py-2 text-left hover:bg-[var(--hairline-2)]">
                <span className={cn("flex size-5 shrink-0 items-center justify-center rounded-[6px] transition-colors", on ? "bg-capsule text-on-ink" : "ring-1 ring-[var(--hairline)]")}>{on && <Check size={12} />}</span>
                <FolderGit2 size={13} className="shrink-0 text-ink-4" />
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-[13px] text-ink">{p?.name ?? id}</span>
                  {p && <span className="block truncate font-mono text-[10.5px] text-ink-4">{p.rootPath}</span>}
                </span>
                {p && <span className="hidden text-[11px] text-ink-4 sm:inline">{relative(p.lastActiveMs)}</span>}
                {p && (
                  <span className="num w-14 shrink-0 text-right text-[12px] text-ink-3">
                    <RowCost row={p} units />
                  </span>
                )}
              </button>
            </li>
          );
        })}
      </ul>
      <div className="sticky bottom-0 -mx-5 -mb-2 flex items-center justify-end gap-1.5 border-t border-hairline-2 bg-[var(--widget-bg)] px-5 py-3">
        <span className="mr-auto min-w-0 truncate text-[11.5px] text-ink-4">{t("projects.merge.hint")}</span>
        <button type="button" onClick={() => onIgnore(group)} className="h-8 shrink-0 rounded-full px-3 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
          {t("projects.merge.ignore")}
        </button>
        <button
          type="button"
          disabled={checked.size === 0 || act.merge.isPending}
          onClick={merge}
          className="inline-flex h-8 shrink-0 items-center gap-1 rounded-full bg-capsule px-3.5 text-[12px] text-on-ink shadow-pill active:scale-[0.97] disabled:opacity-40"
        >
          <Merge size={12} /> {t("projects.merge.mergeN", { n: checked.size })}
        </button>
      </div>
    </div>
  );
}
