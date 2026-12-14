import { Bell, Flame, Gauge, RefreshCw, Zap } from "lucide-react";
import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { RollingNumber } from "@/components/ui/RollingNumber";
import { Segmented } from "@/components/ui/Segmented";
import { cn } from "@/lib/cn";
import { LAB_SUBS, type LabSlot } from "./data";
import { ArcGauge, BarStrip, DoubleRing, PillBar, TickRing } from "./marks";

/* ───────────── cost badges ───────────── */

export type Cost = "static" | "css" | "js" | "loop";
const COST: Record<Cost, { text: string; cls: string }> = {
  static: { text: "静态", cls: "bg-[color-mix(in_oklab,var(--good)_16%,transparent)] text-good" },
  css: { text: "CSS 过渡 · 仅变化时", cls: "bg-[color-mix(in_oklab,var(--cyan)_16%,transparent)] text-cyan" },
  js: { text: "JS 帧 · 仅变化时 ~0.6s", cls: "bg-[color-mix(in_oklab,var(--warn)_18%,transparent)] text-warn" },
  loop: { text: "持续动画", cls: "bg-[color-mix(in_oklab,var(--bad)_16%,transparent)] text-bad" },
};
export function CostBadge({ c }: { c: Cost }) {
  return <span className={cn("rounded-full px-2 py-[3px] text-[10.5px] font-medium whitespace-nowrap", COST[c].cls)}>{COST[c].text}</span>;
}

function Demo({ title, cost, children, note }: { title: string; cost: Cost[]; children: ReactNode; note?: string }) {
  return (
    <div className="flex flex-col gap-2 rounded-[16px] border border-hairline-2 bg-surface p-3">
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="mr-auto text-[12px] font-semibold text-ink">{title}</span>
        {cost.map((c) => (
          <CostBadge key={c} c={c} />
        ))}
      </div>
      <div className="flex min-h-[56px] flex-wrap items-center gap-4">{children}</div>
      {note && <p className="text-[10.5px] leading-snug text-ink-3">{note}</p>}
    </div>
  );
}

/* ───────────── number roll: motion springs (today) vs CSS-only ───────────── */

const DIG = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
/** Same look as RollingNumber, but each column is a CSS `transform` transition: no JS per frame. */
function CssRoll({ text, className }: { text: string; className?: string }) {
  const chars = [...text];
  return (
    <span className={cn("num inline-flex items-baseline whitespace-nowrap", className)} aria-label={text}>
      {chars.map((ch, i) =>
        /\d/.test(ch) ? (
          <span key={chars.length - i} className="relative inline-block h-[1em] w-[0.6em] overflow-hidden leading-none">
            <span className="lab-roll absolute inset-x-0 top-0 flex flex-col items-center" style={{ transform: `translateY(${-Number(ch) * 10}%)` }}>
              {DIG.map((d) => (
                <span key={d} className="block h-[1em] leading-none">
                  {d}
                </span>
              ))}
            </span>
          </span>
        ) : (
          <span key={`s${chars.length - i}`} className="inline-block leading-none">
            {ch}
          </span>
        ),
      )}
    </span>
  );
}

/* ───────────── underline tabs: CSS transform indicator ───────────── */

function UnderlineTabs({ tabs, value, onChange }: { tabs: string[]; value: number; onChange: (i: number) => void }) {
  const refs = useRef<(HTMLButtonElement | null)[]>([]);
  const [box, setBox] = useState({ x: 0, w: 0 });
  useLayoutEffect(() => {
    const el = refs.current[value];
    if (el) setBox({ x: el.offsetLeft, w: el.offsetWidth });
  }, [value]);
  return (
    <div className="relative flex gap-4 border-b border-hairline-2">
      {tabs.map((t, i) => (
        <button
          key={t}
          ref={(el) => {
            refs.current[i] = el;
          }}
          type="button"
          onClick={() => onChange(i)}
          className={cn("pb-2 text-[12.5px] transition-colors", i === value ? "text-ink" : "text-ink-3 hover:text-ink-2")}
        >
          {t}
        </button>
      ))}
      {/* 100 px bar scaled to the tab: transform only */}
      <span className="lab-tab-ind absolute bottom-[-1px] left-0 h-[2px] w-[100px] origin-left rounded-full bg-accent" style={{ transform: `translateX(${box.x}px) scaleX(${box.w / 100})` }} />
    </div>
  );
}

/* ───────────── marker easing on a value change ───────────── */

function useSlots(): [LabSlot, LabSlot, () => void] {
  const base = LAB_SUBS[0].slots;
  const [k, setK] = useState(0);
  const steps = [0, -12, -24, -30];
  const d = steps[k % steps.length];
  const five = { ...base[0], left: Math.max(0, base[0].left + d), forecastLeft: base[0].forecastLeft + d };
  const week = { ...base[1], left: base[1].left + d / 4 };
  return [five, week, () => setK((x) => x + 1)];
}

/* ───────────── the micro-interaction board ───────────── */

export function MicroBoard() {
  const [n, setN] = useState(1284);
  const [seg, setSeg] = useState<"d" | "w" | "m">("d");
  const [tab, setTab] = useState(0);
  const [five, week, step] = useSlots();
  const c = LAB_SUBS[0].color;
  const bump = () => setN((v) => (v > 3000 ? 812 : v + 437 + (v % 97)));
  return (
    <div className="grid grid-cols-[repeat(auto-fill,minmax(300px,1fr))] gap-3">
      <Demo title="数字滚动" cost={["js", "css"]} note="上：现在的 RollingNumber（motion 弹簧，变化时约 0.6s 的 JS 帧）。下：同样的样子，纯 CSS transform 过渡，合成线程完成，不占 JS。">
        <div className="flex flex-col gap-1">
          <RollingNumber value={n} format={(v) => v.toLocaleString("en-US")} className="text-[30px] font-light text-ink" />
          <CssRoll text={n.toLocaleString("en-US")} className="text-[30px] font-light text-ink" />
        </div>
        <button type="button" onClick={bump} className="rounded-full bg-capsule px-3 py-1.5 text-[11.5px] text-on-ink">
          变化
        </button>
      </Demo>

      <Demo title="标签滑动" cost={["js", "css"]} note="上：现在的胶囊（motion layoutId）。下：下划线指示条，translateX + scaleX 的 CSS 过渡。">
        <div className="flex flex-col gap-3">
          <Segmented<"d" | "w" | "m">
            size="sm"
            value={seg}
            onChange={setSeg}
            options={[
              { value: "d", label: "今日" },
              { value: "w", label: "本周" },
              { value: "m", label: "本月" },
            ]}
          />
          <UnderlineTabs tabs={["概览", "模型", "项目", "配额"]} value={tab} onChange={setTab} />
        </div>
      </Demo>

      <Demo title="悬停" cost={["css"]} note="卡片上浮 2px（transform）+ 预先画好的光晕层只改 opacity；不动画 filter / box-shadow。图标一次性动作（lucide-animated 的做法：悬停触发，播完即停）。">
        <div className="lab-lift lab-glow grid h-[52px] w-[92px] place-items-center rounded-[14px] border border-hairline-2 bg-surface-strong text-[11px] text-ink-2" style={{ ["--chip" as string]: c }}>
          卡片
        </div>
        <span className="flex items-center gap-3 text-ink-2">
          <RefreshCw size={18} className="lab-ico-spin" />
          <Bell size={18} className="lab-ico-ring" />
          <Gauge size={18} className="lab-ico-pop" />
          <Zap size={18} className="lab-ico-pop" />
          <Flame size={18} className="lab-ico-pop" />
        </span>
      </Demo>

      <Demo title="用量变化时" cost={["css"]} note="刻度环 / 弧形仪表 / 发光胶囊在一次数值变化时的过渡（400ms，之后静止；柱条是静态的，不做过渡）。">
        <span className="lab-chip" style={{ ["--chip" as string]: c }}>
          <TickRing five={five} week={week} color={c} />
        </span>
        <ArcGauge slot={five} week={week} color={c} />
        <PillBar slot={five} color={c} width={70} height={5} />
        <button type="button" onClick={step} className="rounded-full bg-capsule px-3 py-1.5 text-[11.5px] text-on-ink">
          消耗
        </button>
      </Demo>

      <Demo title="持续动画（只在需要时）" cost={["loop"]} note="运行中的会话脉冲点、加载闪光：只允许在“有会话在跑 + 窗口可见”时播放，窗口隐藏 / html[data-paused] 时暂停；减少动态效果时关闭。">
        <span className="relative grid size-4 place-items-center">
          <span className="live-ping absolute inset-0 rounded-full bg-good/50" />
          <span className="relative size-2 rounded-full bg-good" />
        </span>
        <span className="skeleton block h-3 w-28 rounded-full" />
      </Demo>

      <Bench />
    </div>
  );
}

/* ───────────── measurements ───────────── */

const N = 200;
const SAMPLES: { name: string; el: () => ReactNode }[] = [
  { name: "双环（现在）", el: () => <DoubleRing five={LAB_SUBS[0].slots[0]} week={LAB_SUBS[0].slots[1]} color="#d97757" /> },
  { name: "刻度环", el: () => <TickRing five={LAB_SUBS[0].slots[0]} week={LAB_SUBS[0].slots[1]} color="#d97757" /> },
  { name: "发光胶囊", el: () => <PillBar slot={LAB_SUBS[0].slots[0]} color="#d97757" /> },
  { name: "弧形仪表", el: () => <ArcGauge slot={LAB_SUBS[0].slots[0]} week={LAB_SUBS[0].slots[1]} color="#d97757" /> },
  { name: "密集柱条", el: () => <BarStrip slot={LAB_SUBS[0].slots[0]} color="#d97757" /> },
];

/**
 * Mount cost: render 200 copies of each candidate synchronously into a hidden node and time it (median of 5),
 * plus an idle probe: DOM mutations and running animations on this page over 5 s with no input.
 */
function Bench() {
  const [rows, setRows] = useState<{ name: string; ms: number; nodes: number }[] | null>(null);
  const [idle, setIdle] = useState<string | null>(null);
  const run = () => {
    const host = document.createElement("div");
    host.style.cssText = "position:absolute;left:-9999px;top:0;visibility:hidden";
    document.body.appendChild(host);
    const out = SAMPLES.map((s) => {
      const times: number[] = [];
      let nodes = 0;
      for (let k = 0; k < 5; k++) {
        const box = host.appendChild(document.createElement("div"));
        const root = createRoot(box);
        const t0 = performance.now();
        flushSync(() => root.render(<>{Array.from({ length: N }, (_, i) => <span key={i}>{s.el()}</span>)}</>));
        box.getBoundingClientRect();
        times.push(performance.now() - t0);
        nodes = box.querySelectorAll("*").length / N - 1;
        root.unmount();
        box.remove();
      }
      times.sort((a, b) => a - b);
      return { name: s.name, ms: times[2] / N, nodes };
    });
    host.remove();
    setRows(out);
  };
  const probe = () => {
    setIdle("测量中…（5 秒别动）");
    let muts = 0;
    const mo = new MutationObserver((l) => (muts += l.length));
    mo.observe(document.body, { subtree: true, childList: true, attributes: true, characterData: true });
    setTimeout(() => {
      mo.disconnect();
      const running = document.getAnimations().filter((a) => a.playState === "running");
      setIdle(`5 秒内 DOM 变更 ${muts - 1} 次 · 运行中的动画 ${running.length} 个（${[...new Set(running.map((a) => (a as CSSAnimation).animationName ?? "transition"))].join(", ") || "无"}）`);
    }, 5000);
  };
  return (
    <Demo title="测量" cost={["static"]} note="每个候选挂载 200 份的单份耗时（中位数，含布局）；空闲探针统计本页 5 秒内的 DOM 变更和运行中的动画。">
      <div className="flex w-full flex-col gap-2">
        <div className="flex gap-2">
          <button type="button" onClick={run} className="rounded-full bg-capsule px-3 py-1.5 text-[11.5px] text-on-ink">
            挂载耗时
          </button>
          <button type="button" onClick={probe} className="rounded-full border border-hairline-2 px-3 py-1.5 text-[11.5px] text-ink-2">
            空闲探针
          </button>
        </div>
        {rows && (
          <table className="lab-bench w-full text-[11px]">
            <tbody>
              {rows.map((r) => (
                <tr key={r.name}>
                  <td className="text-ink-2">{r.name}</td>
                  <td className="num text-right text-ink">{(r.ms * 1000).toFixed(0)} µs</td>
                  <td className="num text-right text-ink-3">{r.nodes.toFixed(0)} 节点</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
        {idle && <p className="lab-idle text-[11px] text-ink-2">{idle}</p>}
      </div>
    </Demo>
  );
}
