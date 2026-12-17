import { useEffect, useLayoutEffect, useRef } from "react";
import { useReducedMotion } from "@/lib/motionPref";
import "@/styles/dashboardGlass.css";

/** Scope the surface to the shell, including its portals but excluding the widget and Wrapped. */
export function useDashboardGlass(active: boolean, path: string) {
  const main = useRef<HTMLElement>(null);
  const reduced = useReducedMotion();

  useLayoutEffect(() => {
    const root = document.documentElement;
    root.dataset.surface = "dashboard";
    return () => { delete root.dataset.surface; };
  }, []);

  useEffect(() => {
    const panel = main.current;
    if (!active || reduced || !panel || !CSS.supports("mask-composite", "exclude")) return;

    // KeptPages retains hidden cards. Only measure the hit card, at most once per frame.
    let lit: HTMLElement | null = null;
    let rim: HTMLElement | null = null;
    let frame = 0, x = 0, y = 0;
    function clear() {
      if (frame) cancelAnimationFrame(frame);
      frame = 0;
      lit?.removeAttribute("data-lit");
      lit = null;
      rim = null;
    }
    function paint() {
      frame = 0;
      if (!lit?.isConnected || !rim || document.hidden) return clear();
      const rect = lit.getBoundingClientRect();
      rim.style.setProperty("--rim-x", Math.round(x - rect.left) + "px");
      rim.style.setProperty("--rim-y", Math.round(y - rect.top) + "px");
      if (!lit.hasAttribute("data-lit")) lit.setAttribute("data-lit", "");
    }
    function move(event: PointerEvent) {
      if (event.pointerType === "touch" || event.buttons || !(event.target instanceof Element)) return clear();
      const card = event.target.closest<HTMLElement>(".ccp-card");
      if (card !== lit) {
        clear();
        if (!card) return;
        rim = card.querySelector<HTMLElement>(":scope > .tc-rim");
        lit = card;
      }
      if (!rim) return;
      x = event.clientX;
      y = event.clientY;
      if (!frame) frame = requestAnimationFrame(paint);
    }
    panel.addEventListener("pointermove", move, { passive: true });
    panel.addEventListener("pointerleave", clear);
    panel.addEventListener("pointercancel", clear);
    panel.addEventListener("scroll", clear, true);
    window.addEventListener("blur", clear);
    return () => {
      clear();
      panel.removeEventListener("pointermove", move);
      panel.removeEventListener("pointerleave", clear);
      panel.removeEventListener("pointercancel", clear);
      panel.removeEventListener("scroll", clear, true);
      window.removeEventListener("blur", clear);
    };
  }, [active, reduced, path]);
  return main;
}
