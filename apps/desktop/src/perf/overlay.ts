import { pagesWarm } from "@/components/layout/KeptPages";
import { tour, type TourResult } from "./tour";

/**
 * Perf builds only (`VITE_PERF=1`, main.tsx): Ctrl+Alt+Shift+P in the main window runs the route tour
 * (docs/design/FRONTEND-PERF.md) in the real WebView2, timed to painted frames, then shows the numbers with a copy
 * button. Plain DOM outside the app's tree and outside `<main>`, so it neither re-renders the app nor gets clicked
 * by the tour, and nothing in it changes while the tour runs (the idle phase counts DOM mutations). The result
 * holds timings only: no usage data.
 */

const WAIT_WARM_MS = 60_000;
let box: HTMLDivElement | null = null;
let running = false;

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

function panel(): HTMLDivElement {
  box?.remove();
  const el = document.createElement("div");
  el.setAttribute("data-ccp-perf", "");
  Object.assign(el.style, {
    position: "fixed",
    right: "16px",
    bottom: "16px",
    zIndex: "2147483647",
    maxWidth: "min(720px, calc(100vw - 32px))",
    maxHeight: "80vh",
    overflow: "auto",
    padding: "12px 14px",
    borderRadius: "12px",
    background: "#111418",
    color: "#e9e7e2",
    font: "12px/1.5 ui-monospace, Consolas, monospace",
    boxShadow: "0 12px 40px rgb(0 0 0 / 0.45)",
    border: "1px solid rgb(255 255 255 / 0.12)",
    userSelect: "text",
  } satisfies Partial<CSSStyleDeclaration>);
  document.body.appendChild(el);
  return (box = el);
}

function button(label: string, onClick: () => void): HTMLButtonElement {
  const b = document.createElement("button");
  b.type = "button";
  b.textContent = label;
  Object.assign(b.style, {
    marginRight: "8px",
    padding: "4px 10px",
    borderRadius: "8px",
    border: "1px solid rgb(255 255 255 / 0.2)",
    background: "rgb(255 255 255 / 0.08)",
    color: "inherit",
    font: "inherit",
    cursor: "pointer",
  } satisfies Partial<CSSStyleDeclaration>);
  b.onclick = onClick;
  return b;
}

const env = () => ({
  at: new Date().toISOString(),
  userAgent: navigator.userAgent,
  window: `${innerWidth}x${innerHeight}@${devicePixelRatio}`,
  visible: document.visibilityState,
  focused: document.hasFocus(),
  nodes: document.getElementsByTagName("*").length,
});

/** The copied text: a readable table, then the full JSON. */
function report(r: TourResult, e: ReturnType<typeof env>): string {
  const ms = (x: number) => (Number.isFinite(x) ? `${x} ms` : "–");
  const rows: [string, string][] = [
    ["route paint p50 / p95", `${ms(r.routePaintP50)} / ${ms(r.routePaintP95)}`],
    ["route ready p95 (cold / warm)", `${ms(r.routeColdP95)} / ${ms(r.routeWarmP95)}`],
    ["interaction p95", ms(r.interactionP95)],
    ["long tasks", `${r.longTasks} (${r.longTaskMs} ms)`],
    ["idle: mutations / animations / long tasks", `${r.idleMutations} / ${r.idleAnimations} / ${r.idleLongTasks}`],
    ["heap per round", `${r.heapMb.join(" / ")} MB`],
    ["timeouts", String(r.timeouts)],
  ];
  const routes = Object.entries(r.perRoute).map(([p, v]) => `${p.padEnd(10)} ${ms(v.paint ?? NaN).padStart(9)} ${ms(v.cold).padStart(9)} ${ms(v.warm).padStart(9)}`);
  return [
    "Tokencup perf tour (Ctrl+Alt+Shift+P)",
    ...rows.map(([k, v]) => `${k.padEnd(42)} ${v}`),
    "",
    `${"route".padEnd(10)} ${"paint".padStart(9)} ${"cold".padStart(9)} ${"warm".padStart(9)}  (p50: paint = click → painted frame; cold / warm = click → ready)`,
    ...routes,
    "",
    JSON.stringify({ env: e, result: r }, null, 1),
  ].join("\n");
}

async function copy(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const t = document.createElement("textarea");
    t.value = text;
    document.body.appendChild(t);
    t.select();
    const ok = document.execCommand("copy");
    t.remove();
    return ok;
  }
}

export async function runOverlay(): Promise<void> {
  if (running) return;
  running = true;
  const el = panel();
  try {
    if (!document.querySelector("nav a")) throw new Error("run it in the main window (no sidebar here)");
    el.textContent = "Tokencup perf: waiting for the pages to pre-render… / 等待页面预渲染…";
    const t0 = performance.now();
    while (!pagesWarm() && performance.now() - t0 < WAIT_WARM_MS) await sleep(500);
    el.textContent = "Tokencup perf: tour running (~45 s), please don't touch the window / 正在测量（约 45 秒），请勿操作窗口";
    const r = await tour({ warmup: false, paint: document.visibilityState === "visible" });
    const text = report(r, env());
    el.textContent = "";
    const pre = document.createElement("pre");
    pre.style.margin = "0 0 10px";
    pre.style.whiteSpace = "pre-wrap";
    pre.textContent = text.slice(0, text.indexOf("\n{"));
    const done = document.createElement("span");
    el.append(
      pre,
      button("Copy / 复制", () => void copy(text).then((ok) => (done.textContent = ok ? "copied / 已复制" : "copy failed: select the text"))),
      button("Close / 关闭", () => el.remove()),
      done,
    );
  } catch (err) {
    el.textContent = `Tokencup perf: ${String(err)}`;
    el.append(document.createElement("br"), button("Close / 关闭", () => el.remove()));
  } finally {
    running = false;
  }
}
