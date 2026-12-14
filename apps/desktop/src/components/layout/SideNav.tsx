import { Boxes, Gauge, LayoutDashboard, MessagesSquare, PiggyBank, Settings, Sparkles, Trophy, Wrench } from "lucide-react";
import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { NavLink } from "react-router";
import { cn } from "@/lib/cn";
import { useRememberedSub, useRememberSubFromUrl, withSub } from "@/lib/subscriptionView";
import { routeStart } from "@/perf/marks";
import { wakePage } from "./KeptPages";

export const NAV = [
  { to: "/", key: "overview", icon: LayoutDashboard },
  { to: "/projects", key: "projects", icon: Boxes },
  { to: "/sessions", key: "sessions", icon: MessagesSquare },
  { to: "/models", key: "models", icon: Trophy },
  { to: "/quotas", key: "quotas", icon: Gauge },
  { to: "/harness", key: "tools", icon: Wrench },
  { to: "/payback", key: "payback", icon: PiggyBank },
  { to: "/recap", key: "recap", icon: Sparkles },
  { to: "/settings", key: "settings", icon: Settings },
] as const;

export type NavKey = (typeof NAV)[number]["key"];
/** Text remains the accessible name even when a narrow window shows just the glyph. */
export function SideNav() {
  const { t } = useTranslation();
  useRememberSubFromUrl();
  return (
    <nav aria-label={t("nav.main")} className="tc-navigation relative flex min-h-0 flex-col">
      {NAV.map((n) => (
        <NavItem key={n.to} to={n.to} navKey={n.key} Icon={n.icon} />
      ))}
    </nav>
  );
}

function NavItem({ to, navKey, Icon }: { to: string; navKey: NavKey; Icon: (typeof NAV)[number]["icon"] }) {
  const { t } = useTranslation();
  // a subscription chosen on Overview stays on Projects / Sessions / 模型榜 (SUBSCRIPTION-VIEW.md)
  const sub = useRememberedSub();
  const pending = useRef<(() => void) | null>(null);
  const cancel = () => {
    pending.current?.();
    pending.current = null;
  };
  useEffect(() => () => pending.current?.(), []);
  const prime = (link: HTMLAnchorElement, delay: number) => {
    cancel();
    if (!link.hasAttribute("aria-current")) pending.current = wakePage(to, delay);
  };
  return (
    <NavLink
      to={withSub(to, sub)}
      aria-label={t(`nav.${navKey}`)}
      title={t(`nav.${navKey}`)}
      onClick={() => { cancel(); routeStart(to); }}
      onPointerEnter={(e) => { if (e.pointerType !== "touch") prime(e.currentTarget, 40); }}
      onPointerLeave={cancel}
      onPointerCancel={cancel}
      onFocus={(e) => { if (e.currentTarget.matches(":focus-visible")) prime(e.currentTarget, 0); }}
      onBlur={cancel}
      end={to === "/"}
      className={({ isActive }) => cn(
        "tc-navigation-link group relative flex shrink-0 items-center gap-3 text-[13.5px] font-medium transition-colors",
        isActive ? "is-selected" : "text-white/75 hover:bg-white/[0.07] hover:text-white",
      )}
    >
      {({ isActive }) => (
        <>
          <Icon size={18} strokeWidth={isActive ? 2.05 : 1.75} aria-hidden className="shrink-0" />
          <span className="tc-rail-label min-w-0 truncate">{t(`nav.${navKey}`)}</span>
          <span aria-hidden className="tc-nav-hint">{t(`nav.${navKey}`)}</span>
        </>
      )}
    </NavLink>
  );
}
