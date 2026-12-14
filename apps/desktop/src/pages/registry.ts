import type { ComponentType } from "react";
import { preloadable, type Preloadable } from "@/lib/preloadable";

export { retry } from "@/lib/retry";

const page = <K extends string>(f: () => Promise<Record<K, ComponentType>>, name: K) => preloadable(() => f().then((m) => m[name]));

/**
 * The sidebar pages, by path (KeptPages mounts the current one and the ones just left). Each loads its chunk once;
 * once loaded it renders without suspending (lib/preloadable.ts), so a preloaded page appears in the same pass.
 */
export const PAGES: Record<string, Preloadable<ComponentType>> = {
  "/": page(() => import("./overview/OverviewPage"), "OverviewPage"),
  "/projects": page(() => import("./projects/ProjectsPage"), "ProjectsPage"),
  "/sessions": page(() => import("./sessions/SessionsPage"), "SessionsPage"),
  "/models": page(() => import("./models/ModelsPage"), "ModelsPage"),
  "/quotas": page(() => import("./quotas/QuotasPage"), "QuotasPage"),
  "/harness": page(() => import("./tools/ToolsPage"), "ToolsPage"),
  "/payback": page(() => import("./payback/PaybackPage"), "PaybackPage"),
  "/recap": page(() => import("./recap/RecapPage"), "RecapPage"),
  "/settings": page(() => import("./settings/SettingsPage"), "SettingsPage"),
};
export const PAGE_PATHS = Object.keys(PAGES);

/** Loads a page's chunk (once); resolves when it can render without suspending on its code. */
export const preloadPage = (path: string): Promise<unknown> => PAGES[path]?.preload() ?? Promise.resolve();
