import { setLanguage } from "@/i18n";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { currentProfile, WRAP_PROFILES } from "./mockProfiles";

/**
 * Dev only (mock app): switch the synthetic Year Wrapped profile (docs/design/YEAR-WRAPPED.md "For every user, not
 * one") and the language. A profile switch reloads, so the scan and the visuals' reads start over.
 */
export function DevProfiles() {
  const { i18n } = useTranslation();
  const cur = currentProfile();
  const go = (p: string) => {
    const u = new URL(location.href);
    if (p === "heavy") u.searchParams.delete("wrap");
    else u.searchParams.set("wrap", p);
    location.assign(u.toString());
  };
  // a portal: the intro animates with transforms, which would pin a fixed bar to the slide instead of the window
  return createPortal(
    <div
      data-stop
      className="pointer-events-auto fixed bottom-4 left-1/2 z-50 flex -translate-x-1/2 items-center gap-2 rounded-full bg-black/60 px-3 py-1.5 text-[12px] text-white/80 ring-1 ring-white/15 backdrop-blur"
    >
      <span className="text-white/50">dev profile</span>
      <select
        aria-label="Wrapped dev profile"
        value={cur}
        onChange={(e) => go(e.target.value)}
        className="rounded bg-white/10 px-1.5 py-0.5 text-white outline-none"
      >
        {WRAP_PROFILES.map((p) => (
          <option key={p} value={p} className="text-black">
            {p}
          </option>
        ))}
      </select>
      {(["zh-CN", "en"] as const).map((l) => (
        <button
          key={l}
          type="button"
          onClick={() => setLanguage(l)}
          className={
            i18n.language === l ? "font-semibold text-white" : "text-white/50"
          }
        >
          {l === "en" ? "EN" : "中"}
        </button>
      ))}
    </div>,
    document.body,
  );
}
