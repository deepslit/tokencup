import { useReportZone } from "@/hooks";
import { readSettingsSnapshot } from "@/data/queries";
import { BetaWidget, WidgetPage } from "./WidgetPage";

/** main.tsx renders once this is in: the Beta tiles' code, when the settings snapshot says Beta (no suspend, no
 *  300 ms reveal throttle; lib/preloadable.ts). */
export const ready: Promise<unknown> | null = readSettingsSnapshot()?.widget?.variant === "beta" ? BetaWidget.preload().catch(() => {}) : null;

/**
 * The widget window's root (main.tsx): the widget page alone, without the router, the motion library or any
 * dashboard code, so its webview holds only what it shows (PERF-10X.md). It has one URL (`/widget`) and opens the
 * dashboard through the backend (`openMainAt`), not through links.
 */
export default function WidgetRoot() {
  const zone = useReportZone();
  return <WidgetPage key={zone} />;
}
