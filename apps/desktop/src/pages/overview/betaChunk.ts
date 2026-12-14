import { preloadable } from "@/lib/preloadable";

/** The Beta overview chunk (cards + beta.css). Its own module so DashboardRoot can start it at a cold open when the
 *  settings snapshot says Beta, without loading the overview page first. */
export const BetaOverview = preloadable(() => import("./beta/BetaOverview").then((m) => m.default));
