import { useContext, type ComponentPropsWithRef, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import { PageAgain } from "@/components/layout/pageReady";

export type GlowTone = "violet" | "coral" | "amber" | "cyan";

const GLOW: Record<GlowTone, string> = {
  violet: "var(--glow-violet)",
  coral: "var(--glow-coral)",
  amber: "var(--glow-amber)",
  cyan: "rgb(63 182 211 / 0.3)",
};

/**
 * Soft colour bloom behind / inside a card (img 1/4). A radial gradient, not a
 * CSS blur filter, so it costs nothing to composite.
 */
export function Glow({ tone, className, size = 260 }: { tone: GlowTone; className?: string; size?: number }) {
  return (
    <div
      aria-hidden
      className={cn("tc-glow pointer-events-none absolute rounded-full", className)}
      style={{
        width: size,
        height: size,
        background: `radial-gradient(closest-side, ${GLOW[tone]}, transparent)`,
      }}
    />
  );
}

interface CardProps extends Omit<ComponentPropsWithRef<"section">, "children"> {
  children: ReactNode;
  index?: number;
  /** Give panels at the top of the page their real height in the first layout. */
  eager?: boolean;
  glow?: { tone: GlowTone; className: string; size?: number }[];
  variant?: "glass" | "solid" | "ink";
  padded?: boolean;
}

export function Card({ children, className, index = 0, eager, glow, variant = "glass", padded = true, style, ...rest }: CardProps) {
  const again = useContext(PageAgain);
  return (
    <section
      style={again ? style : { animationDelay: `${Math.min(index, 5) * 8}ms`, ...style }}
      className={cn(
        "ccp-card relative overflow-hidden rounded-[var(--radius-card)]",
        eager && "ccp-card-eager",
        !again && "pl-enter",
        variant === "glass" && "glass",
        variant === "solid" && "glass-strong",
        variant === "ink" && "bg-capsule text-on-ink shadow-float dark:bg-[rgb(9_12_15/0.78)] dark:text-ink dark:ring-1 dark:ring-white/[0.06] dark:[--logo-ink:var(--ink)]",
        padded && "p-5",
        className,
      )}
      {...rest}
    >
      <span aria-hidden="true" className="tc-rim hidden" />
      {glow?.map((g, i) => <Glow key={i} {...g} />)}
      <div className="relative h-full">{children}</div>
    </section>
  );
}

export function CardHeader({ title, extra, hud }: { title: ReactNode; extra?: ReactNode; hud?: ReactNode }) {
  return (
    <header className="mb-3 flex items-center justify-between gap-3">
      <div className="min-w-0">
        {hud && <div className="hud mb-0.5">{hud}</div>}
        <h2 className="truncate font-display text-[15px] font-medium tracking-tight text-ink">{title}</h2>
      </div>
      {extra}
    </header>
  );
}
