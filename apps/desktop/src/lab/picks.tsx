import { CostBadge, type Cost } from "./micro";

/** Top pick per area, so the gallery doesn't have to be browsed end to end. Links jump to the section. */
const PICKS: {
  area: string;
  pick: string;
  from: string;
  cost: Cost[];
  href: string;
  why: string;
}[] = [
  {
    area: "小组件",
    pick: "保留现在的环，只打磨细节（5h 外环 4px / 每周内环 2px、本色轨道、末端光点、厂商色统一）",
    from: "已落地到正式组件（2026-12）",
    cost: ["static", "css"],
    href: "#widget",
    why: "用户 2026-12：不改版，只改细节。第一轮的胶囊 / HUD / 瓦楞玻璃 / bento 方向不再推荐，仅作细节参考。",
  },
  {
    area: "实时数字",
    pick: "live-dashboard Rolling（只换变了的位）+ 金额气泡",
    from: "Remocn",
    cost: ["css"],
    href: "#numbers",
    why: "替换 RollingNumber：每次变化只动 1–2 位、267ms、合成线程完成；不再跑 motion JS 帧。",
  },
  {
    area: "首屏 / 长数字",
    pick: "SlotText（首屏、回顾）· diminuendo（精确 token 数）",
    from: "Remocn",
    cost: ["css", "static"],
    href: "#numbers",
    why: "SlotText 一个原语覆盖所有回顾数字；diminuendo 零开销，表格里的 12,483,920 一眼读出量级。",
  },
  {
    area: "配额条",
    pick: "Amicro 子弹图（已用 + 预测斜线 + 上限）+ Remocn boss-bar 拖尾",
    from: "Amicro + Remocn",
    cost: ["css"],
    href: "#quota",
    why: "预测斜线把 BurnForecast 画进条里；拖尾让“刚刚用了多少”一眼可见，没有持续动画。",
  },
  {
    area: "配额环（若保留环）",
    pick: "activity-rings：已用 + 超额再绕一圈",
    from: "Remocn",
    cost: ["css"],
    href: "#quota",
    why: "额外用量 / 超过 100% 有明确画法；三环错开 133ms。",
  },
  {
    area: "图表",
    pick: "animated-bar-chart（挂载弹起）· sparkline-thread（数字块）· 年历热力图对角线弹出",
    from: "Remocn + Amicro 外观",
    cost: ["css"],
    href: "#charts",
    why: "全是一次性 transform；热力图的样子用 Amicro 单色圆角格，入场用 Remocn 扫入。缓存 / 预测部分用 Amicro 抖动纹理（静态）。",
  },
  {
    area: "加载 / 空状态",
    pick: "Remocn skeleton 叠放交叉淡化 + 骨架闪光只在加载时",
    from: "Remocn + Amicro",
    cost: ["loop", "css"],
    href: "#loading",
    why: "盒子不跳；闪光是 translateX，只在 loading 时挂载，窗口隐藏时暂停。",
  },
  {
    area: "悬停 / 按钮",
    pick: "IconSwap（复制 → 勾）· card-hover 滑动高亮",
    from: "Amicro",
    cost: ["js"],
    href: "#hover",
    why: "只在点击 / 悬停时跑 0.25s。Spotlight 可选，只给主窗口。",
  },
  {
    area: "导航和状态图标",
    pick: "lucide-animated：悬停整行播一次；状态变化播一次",
    from: "pqoqubbw/icons",
    cost: ["js"],
    href: "#anim",
    why: "9 个导航里 8 个有对应（模型/奖杯没有）；不挂载就不动。不用会循环的 3 个。",
  },
  {
    area: "年度回顾",
    pick: "year-in-review 结构 + push-through 换页 + focus-pull 到分享卡 + mask-reveal-up 标题",
    from: "Remocn",
    cost: ["css", "loop"],
    href: "#wrapped",
    why: "进度条是唯一的循环，只在回顾可见且自动播放时跑。另外：现在的回顾页背景一直跑 wb-drift（14s 循环），标题 wb-shine 每帧重绘 background-position，落地时可以一起收紧。",
  },
  {
    area: "页面切换",
    pick: "slide-swap 缩小版（24px + 淡入 220ms）",
    from: "Remocn",
    cost: ["css"],
    href: "#wrapped",
    why: "只有 transform / opacity，无回弹、无模糊。",
  },
];

export function TopPicks() {
  return (
    <section id="picks" className="flex flex-col gap-3">
      <div>
        <h2 className="font-display text-[19px] font-semibold">细节库：每个位置的首选</h2>
        <p className="text-[12px] text-ink-3">点“看样例”跳到对应一节。徽章：static 不动 · css 一次性 CSS · js 一次性 JS 帧 · loop 持续动画（有条件）。</p>
      </div>
      <div className="overflow-hidden rounded-[20px] border border-hairline-2 bg-surface">
        {PICKS.map((p, i) => (
          <div
            key={p.area}
            className={`grid grid-cols-[120px_minmax(0,1.3fr)_minmax(0,1.6fr)_80px] items-start gap-3 px-4 py-2.5 text-[12px] ${i ? "border-t border-hairline-2" : ""}`}
          >
            <span className="font-semibold text-ink">{p.area}</span>
            <span className="flex flex-col gap-1">
              <span className="text-ink">{p.pick}</span>
              <span className="flex flex-wrap items-center gap-1.5">
                <span className="text-[10.5px] text-ink-3">{p.from}</span>
                {p.cost.map((c) => (
                  <CostBadge key={c} c={c} />
                ))}
              </span>
            </span>
            <span className="text-[11.5px] leading-relaxed text-ink-2">{p.why}</span>
            <a href={p.href} className="text-right text-[11.5px] text-accent hover:underline">
              看样例 →
            </a>
          </div>
        ))}
      </div>
    </section>
  );
}
