import type { AppSettings, ProjectRule, ProjectSuggestion, ProjectSummary } from "@tokencup/contract";
import { Check, ChevronDown, EyeOff, Merge, MoreHorizontal, Pencil, Plus, Search, ShieldCheck, Split, Undo2, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useToday } from "@/hooks";
import { TextField } from "@/components/ui/form";
import { Pager } from "@/components/ui/Pager";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { searchProjects } from "@/lib/projectSearch";
import { Card, CardHeader } from "@/components/ui/Card";
import { HarnessStack } from "@/components/ui/HarnessLogo";
import { useProject, useProjectActions, useProjectRules, useProjects, useProjectSuggestions } from "@/data/queries";
import { lastYear, MergePicker } from "@/pages/projects/MergePicker";
import { LikelyPartBanner, suggestionKey, useDismissedSuggestions } from "@/pages/projects/MergeSuggestions";
import { cn } from "@/lib/cn";
import { spring } from "@/lib/motion";

const LIMIT = 12;

/**
 * Settings → Projects. Grouping is automatic (same repo / worktrees / remote);
 * this is only for the occasional tweak: rename, show together, hide — each one
 * listed with an undo. Nothing here touches project files; it only changes how
 * the dashboard groups stats.
 */
export function ProjectsSettings({ s, update, index }: { s: AppSettings; update: (p: Partial<AppSettings>) => void; index: number }) {
  const { t } = useTranslation();
  return (
    <Card index={index} id="projects">
      <CardHeader title={t("settings.projects.title")} />
      <Reassure className="-mt-1 mb-2" />
      <p className="mb-3 text-[12px] leading-relaxed text-ink-3">{t("settings.projects.auto")}</p>

      <LikelyPartBanner className="mb-3" />
      <Suggestions />

      <ManageProjects />
      <RecentChanges />
      <Advanced s={s} update={update} />
    </Card>
  );
}

function ManageProjects() {
  const { t } = useTranslation();
  const today = useToday();
  const projects = useProjects(useMemo(lastYear, [today]));
  const [search, setSearch] = useState("");
  const [requested, go] = useState(0);
  const list = useMemo(() => searchProjects(projects.data ?? [], search), [projects.data, search]);
  const page = Math.min(requested, Math.max(0, Math.ceil(list.length / LIMIT) - 1));
  return (
    <>
      <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
        <TextField type="search" icon={<Search size={14} />} placeholder={t("projects.merge.search")}
          aria-label={t("projects.merge.search")} className="min-w-[170px] flex-1" value={search}
          onChange={(e) => { setSearch(e.target.value); go(0); }} />
        {list.length > LIMIT && (
          <Pager page={page} total={list.length} hasNext={list.length > (page + 1) * LIMIT}
            onFirst={() => go(0)} onNext={() => go(page + 1)} onPrev={() => go(page - 1)} />
        )}
      </div>
      {projects.isError && <ReadFailed retry={() => projects.refetch()} busy={projects.isFetching} />}
      <ul key={`${page}:${search}`} className="tc-manage-projects flex max-h-[340px] flex-col overflow-y-auto overscroll-contain pr-1">
        {list.slice(page * LIMIT, page * LIMIT + LIMIT).map((p) => <ProjectLine key={p.id} p={p} />)}
        {projects.isLoading && <li className="px-2 py-4 text-[12px] text-ink-4">…</li>}
        {projects.isSuccess && !list.length && <li className="p-4 text-[12px] text-ink-3">{t(search.trim() ? "projects.noMatch" : "projects.empty")}</li>}
      </ul>
    </>
  );
}

function RecentChanges() {
  const { t } = useTranslation();
  const rules = useProjectRules();
  const [requested, go] = useState(0);
  const count = rules.data?.length ?? 0;
  const page = Math.min(requested, Math.max(0, Math.ceil(count / LIMIT) - 1));
  const end = count - page * LIMIT;
  return (
    <section className="mt-3 border-t border-hairline-2 pt-3">
      <div className="mb-1.5 flex flex-wrap items-center gap-2 text-[13px] text-ink">
        <Undo2 size={13} className="text-ink-3" />
        <h3 className="mr-auto">{t("settings.projects.changes")}</h3>
        {count > LIMIT && <Pager page={page} total={count} hasNext={end > LIMIT}
          onFirst={() => go(0)} onNext={() => go(page + 1)} onPrev={() => go(page - 1)} />}
      </div>
      {rules.isError && <ReadFailed retry={() => rules.refetch()} busy={rules.isFetching} />}
      {rules.isLoading && <div className="skeleton h-9" />}
      {rules.isSuccess && count === 0 && <div className="text-[12px] text-ink-4">{t("settings.projects.noChanges")}</div>}
      <ul key={page} className="flex flex-col">
        <AnimatePresence initial={false}>
          {rules.data?.slice(Math.max(0, end - LIMIT), end).reverse().map((r) => <RuleLine key={r.id} r={r} />)}
        </AnimatePresence>
      </ul>
    </section>
  );
}

/** The calm promise, shown wherever grouping changes. */
function Reassure({ className }: { className?: string }) {
  const { t } = useTranslation();
  return (
    <div className={cn("flex items-start gap-2 rounded-[14px] bg-[color-mix(in_oklab,var(--good)_9%,transparent)] px-3 py-2 text-[12px] leading-relaxed text-ink-2", className)}>
      <ShieldCheck size={14} className="mt-0.5 shrink-0 text-good" />
      {t("settings.projects.safe")}
    </div>
  );
}

function Suggestions() {
  const { t } = useTranslation();
  const sug = useProjectSuggestions();
  const act = useProjectActions();
  const { isDismissed, dismiss } = useDismissedSuggestions();
  const key = suggestionKey;
  // likely_part groups have their own banner (above); these are the pairwise ones. The backend also returns the
  // pairs a group already covers (B41 doesn't dedupe), so a pair inside a shown group isn't repeated here.
  const all = sug.data ?? [];
  const groups = all.filter((s) => s.kind === "likely_part" && !isDismissed(s)).map((s) => new Set(s.projectIds));
  const shown = all
    .filter((s: ProjectSuggestion) => s.kind !== "likely_part" && !isDismissed(s) && !groups.some((g) => s.projectIds.every((id) => g.has(id))))
    .slice(0, 3);
  if (!shown.length) return null;
  return (
    <ul className="mb-3 flex flex-col gap-1.5">
      <AnimatePresence initial={false}>
        {shown.map((sg) => (
          <motion.li key={key(sg)} layout initial={{ opacity: 0, height: 0 }} animate={{ opacity: 1, height: "auto" }} exit={{ opacity: 0, height: 0 }} transition={spring.smooth} className="rounded-[16px] bg-accent-soft px-3 py-2.5">
            <div className="text-[12px] text-ink-2">{t("settings.projects.looksSame")}</div>
            <div className="mt-1 flex items-center gap-2">
              <span className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5 text-[12.5px]">
                {sg.projectIds.map((id, i) => (
                  <span key={id} className="flex min-w-0 items-center gap-1.5">
                    {i > 0 && <span className="text-ink-4">+</span>}
                    <ProjectName id={id} withPath />
                  </span>
                ))}
              </span>
              <button type="button" onClick={() => dismiss(sg)} className="h-8 shrink-0 rounded-full px-3 text-[12px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
                {t("settings.projects.ignore")}
              </button>
              <button type="button" disabled={act.merge.isPending} onClick={() => act.merge.mutate({ ids: sg.projectIds })} className="inline-flex h-8 shrink-0 items-center gap-1 rounded-full bg-capsule px-3 text-[12px] text-on-ink shadow-pill active:scale-[0.97]">
                <Merge size={12} /> {t("settings.projects.showTogether")}
              </button>
            </div>
          </motion.li>
        ))}
      </AnimatePresence>
    </ul>
  );
}

/** One project: name + "…" menu (rename · show together with… · hide). */
function ProjectLine({ p }: { p: ProjectSummary }) {
  const { t } = useTranslation();
  const act = useProjectActions();
  const [mode, setMode] = useState<null | "menu" | "rename" | "merge">(null);
  const [name, setName] = useState(p.name);
  const ref = useRef<HTMLLIElement>(null);
  useEffect(() => {
    if (mode !== "menu") return;
    const off = (e: MouseEvent) => !ref.current?.contains(e.target as Node) && setMode(null);
    const frame = requestAnimationFrame(() => ref.current?.scrollIntoView({ block: "nearest" }));
    window.addEventListener("mousedown", off);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("mousedown", off);
    };
  }, [mode]);

  return (
    <li ref={ref} onKeyDown={(e) => {
      if (e.key === "Escape" && mode === "menu") {
        setMode(null);
        ref.current?.querySelector("button")?.focus();
      }
    }} className={cn("relative rounded-[16px] px-2 py-1.5", mode === "rename" && "sunken my-1")}>
      <div className="flex items-center gap-2.5">
        <HarnessStack harnesses={p.harnesses.slice(0, 3)} size={18} />
        {mode === "rename" ? (
          <form
            className="flex min-w-0 flex-1 items-center gap-1.5"
            onSubmit={(e) => {
              e.preventDefault();
              if (act.rename.isPending || !name.trim()) return;
              if (name.trim() === p.name) return setMode(null);
              act.rename.mutate({ id: p.id, name: name.trim() }, { onSuccess: () => setMode(null) });
            }}
          >
            <input autoFocus disabled={act.rename.isPending} aria-label={t("settings.projects.rename")} required value={name} onChange={(e) => setName(e.target.value)} onKeyDown={(e) => !e.nativeEvent.isComposing && e.key === "Escape" && setMode(null)} className="h-8 min-w-0 flex-1 rounded-full bg-surface-strong px-3 text-[13px] text-ink shadow-pill outline-none" />
            <IconBtn disabled={!name.trim() || act.rename.isPending} label={t("settings.projects.save")} type="submit">
              <Check size={13} />
            </IconBtn>
            <IconBtn label={t("recap.close")} onClick={() => setMode(null)}>
              <X size={13} />
            </IconBtn>
          </form>
        ) : (
          <>
            <span className="min-w-0 flex-1">
              <span className="block truncate text-[13px] text-ink" title={p.name}>{p.name}</span>
              <span className="block truncate font-mono text-[11.5px] text-ink-4" title={p.rootPath}>{p.rootPath}</span>
            </span>
            <IconBtn expanded={mode === "menu"} label={`${t("settings.projects.more")} · ${p.name}`} onClick={() => setMode(mode === "menu" ? null : "menu")}>
              <MoreHorizontal size={15} />
            </IconBtn>
          </>
        )}
      </div>

      <AnimatePresence>
        {mode === "menu" && (
          <motion.div initial={{ opacity: 0, y: -4, scale: 0.98 }} animate={{ opacity: 1, y: 0, scale: 1 }} exit={{ opacity: 0, y: -4 }} transition={spring.snappy} className="mt-1 flex flex-wrap justify-end gap-1 rounded-xl bg-sunken px-1 py-0.5">
            <MenuItem icon={<Pencil size={13} />} onClick={() => (setName(p.name), setMode("rename"))}>
              {t("settings.projects.rename")}
            </MenuItem>
            <MenuItem icon={<Merge size={13} />} onClick={() => setMode("merge")}>
              {t("settings.projects.mergeWith")}
            </MenuItem>
            <MenuItem icon={<EyeOff size={13} />} onClick={() => (act.hide.mutate({ id: p.id, hidden: true }), setMode(null))}>
              {t("settings.projects.hide")}
            </MenuItem>
          </motion.div>
        )}
      </AnimatePresence>

      {mode === "merge" && <MergePicker sourceId={p.id} onClose={() => setMode(null)} />}
    </li>
  );
}

function IconBtn({ label, children, onClick, type = "button", disabled, expanded }: { label: string; disabled?: boolean; expanded?: boolean; children: ReactNode; onClick?: () => void; type?: "button" | "submit" }) {
  return (
    <button type={type} disabled={disabled} aria-expanded={expanded} aria-label={label} title={label} onClick={onClick} className="flex size-8 shrink-0 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
      {children}
    </button>
  );
}

function MenuItem({ icon, children, onClick }: { icon: ReactNode; children: ReactNode; onClick: () => void }) {
  return (
    <button type="button" onClick={onClick} className="flex h-9 items-center gap-2.5 rounded-[12px] px-2.5 text-left text-[12.5px] text-ink-2 hover:bg-[var(--hairline-2)] hover:text-ink">
      <span className="text-ink-3">{icon}</span>
      {children}
    </button>
  );
}

/** Name for a project id — from the list, or fetched (hidden projects are not listed). */
function ProjectName({ id, withPath }: { id: string; withPath?: boolean }) {
  const range = lastYear();
  const list = useProjects(range);
  const known = list.data?.find((p) => p.id === id);
  const one = useProject(known ? null : id, range);
  const p = known ?? one.data;
  return (
    <span className="inline-flex min-w-0 items-center gap-1.5" title={p?.rootPath}>
      {p && <HarnessStack harnesses={p.harnesses.slice(0, 3)} size={14} />}
      <span className="truncate font-medium text-ink">{p?.name ?? "…"}</span>
      {withPath && p && <span className="hidden truncate font-mono text-[10.5px] text-ink-4 sm:inline">{p.rootPath}</span>}
    </span>
  );
}

function RuleLine({ r }: { r: ProjectRule }) {
  const { t } = useTranslation();
  const act = useProjectActions();
  const Icon = { merge: Merge, split: Split, rename: Pencil, hide: EyeOff }[r.kind];
  return (
    <motion.li layout initial={{ opacity: 0, height: 0 }} animate={{ opacity: 1, height: "auto" }} exit={{ opacity: 0, height: 0 }} transition={spring.smooth} className="flex items-center gap-2.5 border-b border-hairline-2 py-1.5 text-[12.5px] last:border-0">
      <Icon size={13} className="shrink-0 text-ink-4" />
      <span className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5 text-ink-2">
        {r.kind === "merge" && (
          <>
            {t("settings.projects.rule.merge", { n: r.projectIds.length })} <ProjectName id={r.projectIds[0]} />
          </>
        )}
        {r.kind === "split" && (
          <>
            {t("settings.projects.rule.split")} <span className="truncate font-mono text-[11.5px] text-ink">{r.path}</span>
          </>
        )}
        {r.kind === "rename" && (
          <>
            {t("settings.projects.rule.rename")} <span className="font-medium text-ink">{r.name}</span>
          </>
        )}
        {r.kind === "hide" && (
          <>
            {r.hidden ? t("settings.projects.rule.hide") : t("settings.projects.rule.unhide")} <ProjectName id={r.projectId} />
          </>
        )}
      </span>
      <button type="button" onClick={() => act.undo.mutate(r.id)} className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full px-2.5 text-[11.5px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
        <Undo2 size={12} /> {t("settings.projects.undo")}
      </button>
    </motion.li>
  );
}

/** Rarely needed: show a sub-folder separately; folders that only hold projects. */
function Advanced({ s, update }: { s: AppSettings; update: (p: Partial<AppSettings>) => void }) {
  const { t } = useTranslation();
  const act = useProjectActions();
  const [open, setOpen] = useState(false);
  return (
    <section className="mt-3 border-t border-hairline-2 pt-2">
      <button type="button" onClick={() => setOpen((v) => !v)} className="flex h-8 items-center gap-1 text-[12.5px] text-ink-3 hover:text-ink">
        <ChevronDown size={14} className={cn("transition-transform", open && "rotate-180")} />
        {t("settings.projects.advanced")}
      </button>
      <AnimatePresence initial={false}>
        {open && (
          <motion.div initial={{ height: 0, opacity: 0 }} animate={{ height: "auto", opacity: 1 }} exit={{ height: 0, opacity: 0 }} transition={spring.smooth} className="overflow-hidden">
            <div className="flex flex-col gap-4 pt-2 pb-1">
              <div>
                <div className="text-[12.5px] text-ink">{t("settings.projects.split")}</div>
                <p className="mb-2 text-[11.5px] leading-relaxed text-ink-3">{t("settings.projects.splitDesc")}</p>
                <InlineAdd placeholder="g:/code/monorepo/packages/web" button={t("settings.projects.splitBtn")} onAdd={(path) => act.split.mutate(path)} />
              </div>
              <div>
                <div className="text-[12.5px] text-ink">{t("settings.projects.roots")}</div>
                <p className="mb-2 text-[11.5px] leading-relaxed text-ink-3">{t("settings.projects.rootsDesc")}</p>
                <div className="mb-2 flex flex-wrap gap-1.5">
                  {s.workspaceRoots.map((r) => (
                    <span key={r} className="sunken inline-flex h-7 items-center gap-1 rounded-full pr-1 pl-3 font-mono text-[11.5px] text-ink">
                      {r}
                      <button type="button" aria-label={t("settings.remove")} onClick={() => update({ workspaceRoots: s.workspaceRoots.filter((x) => x !== r) })} className="flex size-5 items-center justify-center rounded-full text-ink-4 hover:text-bad">
                        <X size={11} />
                      </button>
                    </span>
                  ))}
                </div>
                <InlineAdd placeholder="f:/worktrees" button={t("settings.projects.addRoot")} onAdd={(r) => !s.workspaceRoots.includes(r) && update({ workspaceRoots: [...s.workspaceRoots, r] })} />
              </div>
              <Reassure />
            </div>
          </motion.div>
        )}
      </AnimatePresence>
    </section>
  );
}

function InlineAdd({ placeholder, button, onAdd }: { placeholder: string; button: string; onAdd: (v: string) => void }) {
  const [v, setV] = useState("");
  const submit = () => {
    const x = v.trim().replace(/\\/g, "/");
    if (!x) return;
    onAdd(x);
    setV("");
  };
  return (
    <div className="flex items-center gap-2">
      <input value={v} aria-label={button} onChange={(e) => setV(e.target.value)} onKeyDown={(e) => !e.nativeEvent.isComposing && e.key === "Enter" && submit()} placeholder={placeholder} className="sunken h-9 min-w-0 flex-1 rounded-full px-3.5 font-mono text-[12px] text-ink outline-none placeholder:text-ink-4" />
      <button type="button" disabled={!v.trim()} onClick={submit} className="inline-flex h-9 items-center gap-1 rounded-full px-3 text-[12.5px] text-ink-2 hover:bg-[var(--hairline-2)] hover:text-ink disabled:opacity-40">
        <Plus size={13} /> {button}
      </button>
    </div>
  );
}
