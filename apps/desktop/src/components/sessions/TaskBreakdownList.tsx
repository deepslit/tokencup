import type { SessionSummary } from "@tokencup/contract";
import { GitFork, Layers, ShieldCheck, Sparkles } from "lucide-react";
import type { CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import { RowCost } from "@/components/ui/Cost";
import { cn } from "@/lib/cn";
import { int, shortModel } from "@/lib/format";
import { modelColor } from "@/lib/harness";
import {
  childRoleLabel,
  flattenAgentBreakdown,
  flattenTaskBreakdown,
  hasAgentBreakdown,
  isGroupedTask,
  isGuardianSession,
  shortSessionId,
  subagentBreakdownCount,
} from "@/lib/taskGroups";
import { tuned } from "@/lib/tone";

/**
 * Badges shown beside a session/task title in collapsed task rows or raw session lists:
 * - Grouped root task (independent sub-sessions): "5 个子会话"
 * - Same-session agent breakdown (Claude/Kimi/ZCode): "2 个子代理"
 * - Independent Guardian review: "系统审核"
 * - Raw subagent row (in raw view): role or sub-agent badge
 */
export function SessionTaskBadges({
  s,
  rawView = false,
}: {
  s: SessionSummary;
  rawView?: boolean;
}) {
  const { t } = useTranslation();
  const grouped = isGroupedTask(s);
  const guardian = isGuardianSession(s);
  const agentCount = !grouped && hasAgentBreakdown(s) ? subagentBreakdownCount(s) : 0;
  return (
    <>
      {grouped && (
        <span
          className="pl-badge shrink-0"
          style={{ "--badge": "var(--accent)" } as CSSProperties}
          title={t("sessions.taskBreakdownTitle")}
        >
          <GitFork size={10} />
          {t("sessions.subCount", { n: int(s.childCount ?? s.children?.length ?? 0) })}
        </span>
      )}
      {agentCount > 0 && (
        <span
          className="pl-badge shrink-0"
          style={{ "--badge": "var(--cyan)" } as CSSProperties}
          title={t("sessions.agentBreakdownTitle")}
        >
          <Layers size={10} />
          {t("sessions.agentCount", { n: int(agentCount) })}
        </span>
      )}
      {guardian && (
        <span
          className="pl-badge shrink-0"
          style={{ "--badge": "var(--warn)" } as CSSProperties}
        >
          <ShieldCheck size={10} />
          {t("sessions.guardianReview")}
        </span>
      )}
      {rawView && !guardian && (s.sessionKind === "subagent" || s.parentSessionId) && (
        <span
          className="pl-badge shrink-0"
          style={{ "--badge": "var(--ink-3)" } as CSSProperties}
        >
          {s.agentRole?.trim() ? s.agentRole.trim() : t("sessions.subagentBadge")}
        </span>
      )}
      {!rawView && !grouped && !guardian && s.parentSessionId && (
        <span
          className="pl-badge shrink-0"
          style={{ "--badge": "var(--ink-3)" } as CSSProperties}
          title={s.parentSessionId}
        >
          {childRoleLabel(s).isFallbackId ? shortSessionId(s.sessionId) : s.agentRole}
        </span>
      )}
      {(s.matchedChildIds?.length ?? 0) > 0 && (
        <span
          className="pl-badge shrink-0"
          style={{ "--badge": "var(--good)" } as CSSProperties}
        >
          <Sparkles size={10} />
          {t("sessions.matchedSub")}
        </span>
      )}
      {!(s.matchedChildIds?.length ?? 0) && (s.matchedAgentIds?.length ?? 0) > 0 && (
        <span
          className="pl-badge shrink-0"
          style={{ "--badge": "var(--good)" } as CSSProperties}
        >
          <Sparkles size={10} />
          {t("sessions.matchedAgent")}
        </span>
      )}
    </>
  );
}

/**
 * Expanded breakdown for a grouped root task:
 *   - First row: main session's own unmerged usage (`主会话自身`)
 *   - Subsequent rows: hierarchical child sessions indented by depth, showing
 *     role (or short ID when role is missing — never guessed), short ID, model,
 *     reasoning effort, request count, and own cost.
 */
export function TaskBreakdownList({
  task,
  activeId,
  activeIsMainOwn = false,
  onSelect,
  compact = false,
  className,
}: {
  task: SessionSummary;
  activeId?: string | null;
  activeIsMainOwn?: boolean;
  onSelect?: (target: SessionSummary, isMainOwn: boolean) => void;
  compact?: boolean;
  className?: string;
}) {
  const { t } = useTranslation();
  const items = flattenTaskBreakdown(task);
  if (items.length === 0) return null;

  return (
    <div className={cn("sunken rounded-[14px] px-2.5 py-2", className)}>
      <div
        className={cn(
          "grid items-center gap-2 border-b border-hairline-2 px-2 pb-1.5 text-[10.5px] font-medium text-ink-4",
          compact
            ? "grid-cols-[minmax(0,1.3fr)_66px_minmax(0,1fr)_52px_52px_62px]"
            : "grid-cols-[minmax(0,1.4fr)_76px_minmax(0,1.15fr)_64px_64px_74px]",
        )}
      >
        <span>{t("sessions.colRole")}</span>
        <span>{t("sessions.colShortId")}</span>
        <span>{t("sessions.colModel")}</span>
        <span>{t("sessions.colEffort")}</span>
        <span className="text-right">{t("sessions.colRequests")}</span>
        <span className="text-right">{t("sessions.colOwnCost")}</span>
      </div>
      <ul className="mt-1 flex flex-col gap-0.5">
        {items.map((item) => {
          const isMain = item.kind === "main_own";
          const s = item.summary;
          const selected =
            activeId === s.sessionId && (isMain ? activeIsMainOwn : !activeIsMainOwn);
          const primaryModel = s.models[0];
          const effortText = s.efforts?.length ? s.efforts.join("/") : "—";
          const indentPx = item.depth > 1 ? (item.depth - 1) * 12 : 0;

          const rowBody = (
            <>
              <span
                className="flex min-w-0 items-center gap-1.5 truncate"
                style={indentPx ? { paddingLeft: `${indentPx}px` } : undefined}
              >
                {!isMain && (
                  <span aria-hidden className="shrink-0 font-mono text-[11px] text-ink-4">
                    └
                  </span>
                )}
                {isMain ? (
                  <span className="truncate font-medium text-ink">{t("sessions.mainOwn")}</span>
                ) : (
                  <span
                    className={cn(
                      "truncate",
                      item.roleIsFallbackId ? "font-mono text-ink-2" : "text-ink",
                    )}
                    title={item.roleLabel}
                  >
                    {item.roleLabel}
                  </span>
                )}
                {!isMain && isGuardianSession(s) && (
                  <span className="rounded-full bg-[var(--hairline-2)] px-1.5 text-[10px] text-ink-3">
                    {t("sessions.guardianReview")}
                  </span>
                )}
              </span>
              <span
                className="truncate font-mono text-[11px] text-ink-3"
                title={s.sessionId}
              >
                {item.shortId}
              </span>
              <span
                className="flex min-w-0 items-center gap-1 truncate font-mono text-[11px] text-ink-2"
                title={s.models.join(", ")}
              >
                {primaryModel ? (
                  <>
                    <span
                      className="size-1.5 shrink-0 rounded-full"
                      style={{ background: tuned(modelColor(primaryModel)) }}
                    />
                    <span className="truncate">{shortModel(primaryModel)}</span>
                    {s.models.length > 1 && (
                      <span className="text-[10px] text-ink-4">+{s.models.length - 1}</span>
                    )}
                  </>
                ) : (
                  <span className="text-ink-4">—</span>
                )}
              </span>
              <span className="truncate font-mono text-[11px] text-ink-3" title={effortText}>
                {effortText}
              </span>
              <span className="num text-right text-[11.5px] text-ink-2">
                {t("sessions.requestsN", { n: int(s.requests) })}
              </span>
              <span className="num text-right text-[12px] text-ink">
                <RowCost row={s} units />
              </span>
            </>
          );

          const gridClass = cn(
            "grid w-full items-center gap-2 rounded-[10px] px-2 py-1.5 text-left text-[12px] transition-colors",
            compact
              ? "grid-cols-[minmax(0,1.3fr)_66px_minmax(0,1fr)_52px_52px_62px]"
              : "grid-cols-[minmax(0,1.4fr)_76px_minmax(0,1.15fr)_64px_64px_74px]",
            selected
              ? "glass-strong"
              : item.matched
                ? "bg-[color-mix(in_oklab,var(--good)_12%,transparent)] hover:bg-[color-mix(in_oklab,var(--good)_18%,transparent)]"
                : "hover:bg-[var(--hairline-2)]",
          );

          return (
            <li key={item.key}>
              {onSelect ? (
                <button
                  type="button"
                  onClick={() => onSelect(s, isMain)}
                  aria-current={selected || undefined}
                  className={gridClass}
                >
                  {rowBody}
                </button>
              ) : (
                <div className={gridClass}>{rowBody}</div>
              )}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/**
 * Same-session agent breakdown for harnesses whose sub-agents share one `sessionId`
 * (Claude Code `subagents/`, Kimi Code `agents/<id>/wire.jsonl`, ZCode rolled-in subagents).
 * Each row's cost and requests partition the session's unique events without duplicating charges.
 */
export function AgentBreakdownList({
  session,
  compact = false,
  className,
}: {
  session: SessionSummary;
  compact?: boolean;
  className?: string;
}) {
  const { t } = useTranslation();
  const items = flattenAgentBreakdown(session);
  if (items.length === 0) return null;

  return (
    <div className={cn("sunken rounded-[14px] px-2.5 py-2", className)}>
      <div
        className={cn(
          "grid items-center gap-2 border-b border-hairline-2 px-2 pb-1.5 text-[10.5px] font-medium text-ink-4",
          compact
            ? "grid-cols-[minmax(0,1.3fr)_66px_minmax(0,1fr)_52px_52px_62px]"
            : "grid-cols-[minmax(0,1.4fr)_76px_minmax(0,1.15fr)_64px_64px_74px]",
        )}
      >
        <span>{t("sessions.colRole")}</span>
        <span>{t("sessions.colShortId")}</span>
        <span>{t("sessions.colModel")}</span>
        <span>{t("sessions.colEffort")}</span>
        <span className="text-right">{t("sessions.colRequests")}</span>
        <span className="text-right">{t("sessions.colOwnCost")}</span>
      </div>
      <ul className="mt-1 flex flex-col gap-0.5">
        {items.map((item) => {
          const a = item.slice;
          const primaryModel = a.models[0];
          const effortText = a.efforts?.length ? a.efforts.join("/") : "—";
          const indentPx = item.depth > 1 ? (item.depth - 1) * 12 : 0;

          const gridClass = cn(
            "grid w-full items-center gap-2 rounded-[10px] px-2 py-1.5 text-left text-[12px] transition-colors",
            compact
              ? "grid-cols-[minmax(0,1.3fr)_66px_minmax(0,1fr)_52px_52px_62px]"
              : "grid-cols-[minmax(0,1.4fr)_76px_minmax(0,1.15fr)_64px_64px_74px]",
            item.matched
              ? "bg-[color-mix(in_oklab,var(--good)_12%,transparent)]"
              : "hover:bg-[var(--hairline-2)]",
          );

          return (
            <li key={item.key}>
              <div className={gridClass}>
                <span
                  className="flex min-w-0 items-center gap-1.5 truncate"
                  style={indentPx ? { paddingLeft: `${indentPx}px` } : undefined}
                >
                  {!item.isMain && (
                    <span aria-hidden className="shrink-0 font-mono text-[11px] text-ink-4">
                      └
                    </span>
                  )}
                  {item.isMain ? (
                    <span className="truncate font-medium text-ink">{t("sessions.mainOwn")}</span>
                  ) : (
                    <span
                      className={cn(
                        "truncate",
                        item.roleIsFallbackId ? "font-mono text-ink-2" : "text-ink",
                      )}
                      title={a.agentPath ?? item.roleLabel}
                    >
                      {item.roleLabel}
                    </span>
                  )}
                </span>
                <span
                  className="truncate font-mono text-[11px] text-ink-3"
                  title={a.agentId}
                >
                  {item.shortId}
                </span>
                <span
                  className="flex min-w-0 items-center gap-1 truncate font-mono text-[11px] text-ink-2"
                  title={a.models.join(", ")}
                >
                  {primaryModel ? (
                    <>
                      <span
                        className="size-1.5 shrink-0 rounded-full"
                        style={{ background: tuned(modelColor(primaryModel)) }}
                      />
                      <span className="truncate">{shortModel(primaryModel)}</span>
                      {a.models.length > 1 && (
                        <span className="text-[10px] text-ink-4">+{a.models.length - 1}</span>
                      )}
                    </>
                  ) : (
                    <span className="text-ink-4">—</span>
                  )}
                </span>
                <span className="truncate font-mono text-[11px] text-ink-3" title={effortText}>
                  {effortText}
                </span>
                <span className="num text-right text-[11.5px] text-ink-2">
                  {t("sessions.requestsN", { n: int(a.requests) })}
                </span>
                <span className="num text-right text-[12px] text-ink">
                  <RowCost row={a} units />
                </span>
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
