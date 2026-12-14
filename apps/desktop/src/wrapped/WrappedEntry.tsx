import "./i18n";
import { ArrowUpRight, Gift, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { NavLink } from "react-router";
import { useToday } from "@/hooks";
import { inSeason, setWrappedHidden, useWrappedHidden, wrappedYear } from "./season";

/** Sidebar entry for the year-end easter egg: only Dec 1 – Jan 31, and the user can hide it. */
export function WrappedEntry() {
  const { t } = useTranslation();
  const today = new Date(useToday());
  const year = wrappedYear(today);
  const hidden = useWrappedHidden(year);
  if (!inSeason(today) || hidden) return null;
  const name = t("wrapped.title", { year });
  return (
    <div className="tc-wrapped-entry group relative">
      <NavLink to="/wrapped" aria-label={name} title={name} className="tc-wrapped-link relative flex items-center gap-2.5 overflow-hidden">
        <Gift size={18} strokeWidth={1.8} />
        <span className="tc-rail-label relative text-[13px] font-medium">{year} {t("nav.wrapped")}</span>
        <ArrowUpRight size={14} className="tc-rail-label ml-auto transition-opacity group-hover:opacity-0 group-focus-within:opacity-0" />
      </NavLink>
      <span aria-hidden className="tc-nav-hint">{name}</span>
      <button
        type="button"
        title={t("wrapped.hide")}
        aria-label={t("wrapped.hide")}
        onClick={() => setWrappedHidden(year, true)}
        className="tc-wrapped-hide absolute z-10 grid size-7 place-items-center rounded-full bg-[#393238] text-white/80 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 hover:text-white"
      >
        <X size={14} />
      </button>
    </div>
  );
}
