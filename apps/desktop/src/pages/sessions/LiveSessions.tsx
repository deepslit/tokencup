import type { LiveSession } from "@tokencup/contract";
import { ChevronDown } from "lucide-react";
import { useMemo, useState, type CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import { Card, CardHeader } from "@/components/ui/Card";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Units } from "@/components/ui/Units";
import { usePanelActive, useTicker } from "@/hooks";
import { cn } from "@/lib/cn";
import { duration, shortModel, tokens } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { ACTIVITY_COLOR, cacheLeftMs, contextColor, contextPct, isActive, sortLive, summarizeLive, tickUntil, timer, timerStart } from "@/lib/live";

/**
 * Sessions page: what is running right now (docs/design/LIVE-SESSIONS.md).
 * Running rows first, then finished turns ("本轮完成", newest first); ended rows stay (dimmed)
 * until the backend drops them. A finished turn is not "waiting for you": no highlight, no count.
 */
export function LiveSessions({ data, onPick }: { data?: LiveSession[]; onPick: (s: LiveSession) => void }) {
  const { t } = useTranslation();
  const [panel, active] = usePanelActive();
  const list = useMemo(() => sortLive(data ?? []), [data]);
  // idle sessions (30 min quiet; often dozens) are folded away until asked for
  const [showIdle, setShowIdle] = useState(false);
  const idle = list.filter((s) => s.activity === "idle").length;
  const shown = useMemo(() => (showIdle ? list : list.filter((s) => s.activity !== "idle")), [list, showIdle]);
  // 1 s ticks while a turn runs or a cache countdown is on screen (folded rows don't count)
  const now = useTicker(tickUntil(shown), active && shown.length > 0);
  const sum = summarizeLive(list, now);

  if (!list.length) return null;
  return (
    <Card eager ref={panel} index={0}>
      <CardHeader
        hud={t("live.hud")}
        title={t("live.title")}
        extra={
          <span className="num text-[12px] text-ink-3">{sum.running ? t("widget.running", { n: sum.running }) : ""}</span>
        }
      />
      <ul className="-mx-2 flex flex-col gap-0.5">
        {shown.map((s) => {
          return (
            <li key={`${s.harness}:${s.sessionId}`}>
              <button
                type="button"
                onClick={() => onPick(s)}
                className={cn(
                  "grid w-full grid-cols-[22px_minmax(0,1fr)_auto_auto_64px] items-center gap-3 rounded-[14px] px-2 py-2 text-left transition-colors hover:bg-[var(--hairline-2)]",
                  "pl-row",
                )}
              >
                {/* an ended row dims its mark and greys its name instead of fading the whole row (text stays legible) */}
                <span className={cn("flex", s.activity === "ended" && "opacity-45")}>
                  <HarnessLogo harness={s.harness} size={22} />
                </span>
                <span className="min-w-0">
                  <span className={cn("block truncate text-[13px]", s.activity === "ended" ? "text-ink-3" : "text-ink")}>{s.projectName ?? t("projects.none")}</span>
                  <span className="block truncate text-[11.5px] text-ink-3">
                    {s.title ?? s.sessionId}
                    {s.model && <span className="ml-1.5 font-mono text-[10.5px]">{shortModel(s.model)}</span>}
                  </span>
                </span>
                <LiveDetail s={s} now={now} />
                <span className="inline-flex items-center gap-2 whitespace-nowrap">
                  {s.activity === "waiting_approval" && (
                    <span className="text-[11px] text-ink-4 underline decoration-dotted underline-offset-2" title={t("live.guessNote")}>
                      {t("live.maybeApproval")}
                    </span>
                  )}
                  <span
                    className="pl-badge pl-badge-live"
                    style={{ "--badge": isActive(s.activity) ? "var(--good)" : s.activity === "waiting_input" ? "var(--ink-2)" : "var(--ink-3)" } as CSSProperties}
                  >
                    <span
                      className="size-1.5 rounded-full"
                      title={s.activityExact ? t("widget.exact", { name: harnessMeta(s.harness).name }) : t("widget.inferred")}
                      style={s.activityExact ? { background: ACTIVITY_COLOR[s.activity] } : { boxShadow: `inset 0 0 0 1.25px ${ACTIVITY_COLOR[s.activity]}` }}
                    />
                    {t(`live.${s.activity}`)}
                  </span>
                </span>
                <span className={cn("num text-right text-[12px]", isActive(s.activity) ? "text-ink" : "text-ink-3")}>
                  {isActive(s.activity) ? timer(now - timerStart(s)) : duration(now - s.activitySinceMs)}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      {idle > 0 && (
        <button
          type="button"
          onClick={() => setShowIdle((x) => !x)}
          aria-expanded={showIdle}
          className="mt-1 inline-flex items-center gap-1 rounded-full px-2 py-1 text-[12px] text-ink-3 hover:text-ink"
        >
          <ChevronDown size={13} className={cn("transition-transform", showIdle && "rotate-180")} />
          {showIdle ? t("live.hideIdle") : t("live.idleN", { n: idle })}
        </button>
      )}
    </Card>
  );
}

/**
 * Turn tokens, context occupancy and the prompt-cache countdown (contract 0.9.0). Each part only when the
 * backend knows it; the countdown turns amber under a minute and goes away once the cache expired.
 */
function LiveDetail({ s, now }: { s: LiveSession; now: number }) {
  const { t } = useTranslation();
  const ctx = contextPct(s);
  const cache = cacheLeftMs(s, now);
  return (
    <span className="num hidden items-center gap-3 text-[11.5px] whitespace-nowrap text-ink-3 sm:inline-flex">
      {isActive(s.activity) && s.turnOutputTokens > 0 && <span>{t("live.turnTokens", { n: tokens(s.turnOutputTokens) })}</span>}
      {ctx != null && ctx > 100 && s.activity !== "ended" && (
        // over the assumed window (a 1M session logged without "[1m]"): tokens, not a wrong %
        <span title={t("widget.contextOver", { used: tokens(s.contextTokens ?? 0), total: tokens(s.contextWindow ?? 0) })}>
          {t("widget.context")} {tokens(s.contextTokens ?? 0)}
        </span>
      )}
      {ctx != null && ctx <= 100 && s.activity !== "ended" && (
        <span className="inline-flex items-center gap-1.5" title={t("widget.contextHint", { used: tokens(s.contextTokens ?? 0), total: tokens(s.contextWindow ?? 0) })}>
          {t("widget.context")}
          <span className="relative block h-[3px] w-8 overflow-hidden rounded-full" style={{ background: `color-mix(in oklab, ${contextColor(ctx)} 18%, transparent)` }}>
            <span className="pl-bar-fill absolute inset-0 rounded-full" style={{ transform: `translateX(${Math.min(100, ctx) - 100}%)`, background: contextColor(ctx) }} />
          </span>
          <span className="inline-block w-7 text-right" style={{ color: ctx >= 75 ? contextColor(ctx) : undefined }}>
            <Units text={`${Math.round(ctx)}%`} />
          </span>
        </span>
      )}
      {cache > 0 && (
        <span style={{ color: cache < 60_000 ? "var(--warn)" : undefined }} title={t("widget.cacheHint")}>
          {t("widget.cache", { time: timer(cache) })}
        </span>
      )}
    </span>
  );
}
