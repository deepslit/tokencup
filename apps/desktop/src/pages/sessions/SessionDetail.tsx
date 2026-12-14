import type { SessionSummary } from "@tokencup/contract";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { ThumbsDown, ThumbsUp, Wrench } from "lucide-react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { source } from "@/data/source";
import { cn } from "@/lib/cn";
import { duration, int, tokens } from "@/lib/format";

/** One session's numbers: tokens by kind, requests, tool calls, duration, busy / waiting, id. */
export function SessionDetailGrid({ s, className }: { s: SessionSummary; className?: string }) {
  const { t } = useTranslation();
  return (
    <div className={cn("grid grid-cols-2 gap-x-8 gap-y-2 text-[12px] md:grid-cols-4", className)}>
      <Detail label={t("overview.input")} value={tokens(s.tokens.input)} />
      <Detail label={t("overview.output")} value={tokens(s.tokens.output)} />
      <Detail label={t("overview.cacheRead")} value={tokens(s.tokens.cacheRead)} />
      <Detail label={t("overview.cacheWrite")} value={tokens(s.tokens.cacheWrite + s.tokens.cacheWrite1h)} />
      <Detail label={t("common.requests")} value={int(s.requests)} />
      <Detail
        label={t("sessions.toolCalls")}
        value={
          <span className="inline-flex items-center gap-1">
            <Wrench size={11} />
            {int(s.toolCalls)}
          </span>
        }
      />
      <Detail label={t("sessions.duration")} value={duration(s.lastActiveMs - s.startedMs)} />
      {s.busyMs != null && <Detail label={t("sessions.busy")} value={duration(s.busyMs)} />}
      {s.awaitingUserMs != null && <Detail label={t("sessions.awaiting")} value={duration(s.awaitingUserMs)} />}
      <Detail label={t("sessions.sessionId")} value={<span className="font-mono text-[11px] select-text break-all">{s.sessionId}</span>} />
    </div>
  );
}

export function Detail({ label, value }: { label: string; value: ReactNode }) {
  return (
    <div className="min-w-0">
      <div className="text-[11px] text-ink-4">{label}</div>
      <div className="num mt-0.5 text-ink">{value}</div>
    </div>
  );
}

/** Persist first. A rejected or out-of-scope rating must not look saved, even for a moment. */
export function RatingControls({ s }: { s: SessionSummary }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const rate = useMutation({
    mutationKey: ["session-rating", s.harness, s.sessionId],
    scope: { id: `rating:${s.harness}:${s.sessionId}` },
    mutationFn: (rating: 1 | -1 | null) =>
      source().rateSession({ harness: s.harness, sessionId: s.sessionId, rating }),
    onSuccess: async (_, rating) => {
      const key = ["usage", "sessions"];
      const match = (r: SessionSummary) => !r.deviceId && r.sessionId === s.sessionId && r.harness === s.harness;
      // Do not allow a refresh already in flight to undo a confirmed write.
      await qc.cancelQueries({ queryKey: key, predicate: (q) => (q.state.data as SessionSummary[] | undefined)?.some(match) ?? false });
      qc.setQueriesData<SessionSummary[]>({ queryKey: key }, (rows) => rows?.some(match)
        ? rows.map((r) => match(r) ? { ...r, rating } : r)
        : undefined);
      for (const name of ["models", "recap"]) void qc.invalidateQueries({ queryKey: ["usage", name] });
    },
  });
  // Peer summaries carry an opaque hash and are read-only.
  if (s.deviceId) return null;
  return (
    <span className="flex shrink-0 items-center gap-0.5" aria-busy={rate.isPending}>
      {([1, -1] as const).map((value) => {
        const Icon = value === 1 ? ThumbsUp : ThumbsDown;
        const active = s.rating === value;
        const label = t(value === 1 ? "sessions.good" : "sessions.bad");
        return (
          <button
            type="button"
            key={value}
            aria-label={label}
            title={label}
            aria-pressed={active}
            disabled={rate.isPending}
            onClick={() => rate.mutate(active ? null : value)}
            className={cn(
              "grid size-8 place-items-center rounded-full transition-colors enabled:active:scale-90 disabled:opacity-45",
              active ? value === 1 ? "bg-[color-mix(in_oklab,var(--good)_16%,transparent)] text-good" : "bg-accent-soft text-accent"
                : "text-ink-4 hover:bg-[var(--hairline-2)] hover:text-ink-2",
            )}
          >
            <Icon size={14} fill={active ? "currentColor" : "none"} fillOpacity={0.25} />
          </button>
        );
      })}
    </span>
  );
}
