import type { MotionPref } from "@tokencup/contract";
import { useSyncExternalStore } from "react";

/**
 * The one resolved motion preference for this window (contract 0.12.2, `AppSettings.motion`):
 *   - `system`: follow the OS `prefers-reduced-motion` (CSS media query + MotionConfig "user");
 *   - `always`: play the play-once animations even when the OS asks to reduce motion — adds no loop;
 *   - `off`:    no decorative motion; values still update instantly.
 * It is mirrored onto `<html data-motion="full" | "off">` (absent for `system`) so the CSS reduced-motion
 * rules (index.css, wrapped.css) follow the same value. `override` is for the dev-only /lab switch.
 */
let setting: MotionPref = "system";
let override: MotionPref | null = null;
const listeners = new Set<() => void>();

const resolved = (): MotionPref => override ?? setting;

function apply() {
  const p = resolved();
  const el = document.documentElement;
  if (p === "always") el.dataset.motion = "full";
  else if (p === "off") el.dataset.motion = "off";
  else delete el.dataset.motion;
  listeners.forEach((l) => l());
}

export function setMotionSetting(p: MotionPref | null | undefined) {
  const next = p ?? "system";
  if (next === setting) return;
  setting = next;
  apply();
}

/** Dev-only /lab: force a preference while the gallery is open (null = back to the setting). */
export function setMotionOverride(p: MotionPref | null) {
  override = p;
  apply();
}

const REDUCE = "(prefers-reduced-motion: reduce)";
const subscribeOs = (cb: () => void) => {
  const m = matchMedia(REDUCE);
  m.addEventListener("change", cb);
  return () => m.removeEventListener("change", cb);
};
/** The OS asks to reduce motion (for the Settings hint). */
export const useOsReducedMotion = () => useSyncExternalStore(subscribeOs, () => matchMedia(REDUCE).matches);

const subscribe = (cb: () => void) => {
  listeners.add(cb);
  return () => listeners.delete(cb);
};

export const useMotionPref = (): MotionPref => useSyncExternalStore(subscribe, resolved);

/** True when decorative motion should not run — the hook every hand-made animation reads. */
export function useReducedMotion(): boolean {
  const p = useMotionPref();
  const os = useOsReducedMotion();
  return p === "off" || (p === "system" && os);
}

/** Motion's own switch for the same value. */
export const motionConfigValue = (p: MotionPref) => (p === "always" ? "never" : p === "off" ? "always" : "user");
