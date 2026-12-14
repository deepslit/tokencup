import type { DataSource } from "@tokencup/contract";
import { isTauri } from "@tauri-apps/api/core";

/**
 * Picks the backend:
 *   VITE_DATA_SOURCE=mock|tauri forces one; otherwise Tauri when running inside
 *   the app shell, mock in a plain browser (`pnpm dev`).
 */
const forced = import.meta.env.VITE_DATA_SOURCE as "mock" | "tauri" | undefined;
export const sourceKind: "mock" | "tauri" = forced ?? (isTauri() ? "tauri" : "mock");

/**
 * Perf runs (docs/design/FRONTEND-PERF.md): `?source=mock-large`, `?source=mock-fast` or `?source=replay`, kept for
 * the tab's session.
 * Only in dev and `VITE_PERF=1` builds; a normal build drops this branch and the src/perf chunk entirely.
 */
const PERF_KEY = "tokencup.perfSource";
function perfMode(): "mock-large" | "mock-fast" | "replay" | null {
  if (sourceKind !== "mock") return null;
  const q = new URLSearchParams(location.search).get("source");
  if (q === "mock-large" || q === "mock-fast" || q === "replay") sessionStorage.setItem(PERF_KEY, q);
  if (q === "mock") sessionStorage.removeItem(PERF_KEY);
  const v = sessionStorage.getItem(PERF_KEY);
  return v === "mock-large" || v === "mock-fast" || v === "replay" ? v : null;
}

let ds: DataSource | null = null;
export async function loadSource(): Promise<DataSource> {
  if (ds) return ds;
  // the static check first, so a normal build drops the branch and the perf chunk
  if (import.meta.env.DEV || import.meta.env.VITE_PERF) {
    const perf = perfMode();
    if (perf) {
      ds = await (await import("../perf/source")).perfSource(perf);
      return ds;
    }
  }
  ds = sourceKind === "tauri" ? (await import("./tauri")).tauriSource : (await import("./mock")).mockSource;
  return ds;
}

/** Only valid after `loadSource()` resolved (main.tsx awaits it before rendering). */
export function source(): DataSource {
  if (!ds) throw new Error("data source not loaded");
  return ds;
}

/**
 * Open the main window on a route (widget → "/sessions?session=…", "/quotas").
 * Tauri: `open_main_window { path }` shows the window and routes it via `app://navigate`.
 * Mock: the other browser window is told over a BroadcastChannel.
 */
export async function openMainAt(path: string): Promise<void> {
  if (sourceKind === "tauri") {
    await source().openMainWindow({ path });
  } else {
    const { mockNavigateMain } = await import("./mock");
    mockNavigateMain(path);
    if (window.opener && !window.opener.closed) {
      window.opener.focus();
    } else if (!window.open(path, "tokencup-main")) {
      throw new Error("Preview blocked");
    }
  }
}
