import "./lab.css";
import { MotionConfig } from "motion/react";
import { useEffect, useId, useState, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import { setMotionOverride } from "@/lib/motionPref";
import { DitherDefs, DitherId, DitherShare, HourHeatmap, HoverBoard, LoadingBoard, NumberBoard, QuotaBoard, UptimeStrip, YearHeatmap } from "./amicro";
import { ActionIcons, IconCosts, NavCompare, StateIcons } from "./animicons";
import { IconGrid, IconStrip, ShippedRows } from "./icons";
import { CostBadge, MicroBoard, type Cost } from "./micro";
import { TopPicks } from "./picks";
import { ChartBoard, HeatmapBoard, LiveBoard, NumberTypeBoard, PageSwapBoard, QuotaTrailBoard, RingsBoard, SkeletonSwapBoard, WrappedBoard } from "./remocn";
import { QuotaCardHud, QuotaCardPorcelain, QuotaCardStrip, QuotaCardTicks, StatTileArea, StatTileHud, StatTileModels } from "./tiles";
import { MiniWidget, StandardWidget, type Candidate } from "./widgets";

/**
 * `/lab` — dev-only style gallery for the visual pass (2026-12). Not in the nav, not in production builds
 * (the route is behind `import.meta.env.DEV`). Mock data only. Every section is drawn twice: the light
 * theme (the page) and the dark theme (`data-theme="dark"` on the right pane). Widgets sit on a fake
 * wallpaper with `data-backdrop="acrylic"`, so they use the real glass rules from index.css.
 */
export function LabPage() {
  // the page itself is the light pane; restore the user's theme when leaving
  useEffect(() => {
    const el = document.documentElement;
    const prev = el.dataset.theme;
    el.dataset.theme = "light";
    return () => {
      if (prev) el.dataset.theme = prev;
    };
  }, []);
  const [glass, setGlass] = useState(true);
  // The OS may ask for reduced motion (this machine's preview does). The gallery is for judging motion, so by
  // default it plays everything: CSS fallbacks are keyed off html[data-motion="full"], motion off MotionConfig.
  const [full, setFull] = useState(true);
  const osReduced = typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;
  // the same switch the Motion setting uses ("always"); leaving /lab hands back to the setting
  useEffect(() => {
    setMotionOverride(full ? "always" : null);
    return () => setMotionOverride(null);
  }, [full]);
  const only = new URLSearchParams(location.search).get("s");
  const show = (k: string) => !only || only === k;

  return (
    <MotionConfig reducedMotion={full ? "never" : "user"}>
      <div className="h-full overflow-auto bg-bg text-ink">
        <div className="mx-auto flex max-w-[1360px] flex-col gap-10 px-8 py-8">
          <header className="flex items-end gap-4">
            <div>
              <div className="hud">Tokencup · lab</div>
              <h1 className="font-display text-[26px] font-semibold">视觉方案对比</h1>
              <p className="mt-1 text-[12.5px] text-ink-3">
                左：浅色 · 右：深色。只是参考样式，没有改真实页面。数据全是假的。大部分样例来自三个仓库（Remocn / Amicro / lucide-animated），截图方向在后面。
              </p>
            </div>
            <div className="ml-auto flex flex-col items-end gap-1 text-[12px] text-ink-2">
              <label className="flex items-center gap-2">
                <input type="checkbox" checked={full} onChange={(e) => setFull(e.target.checked)} />
                完整动效（忽略系统“减少动态效果”）
              </label>
              {osReduced && <span className="text-[10.5px] text-warn">这台电脑开了“减少动态效果”：真实应用里大部分动画现在是关着的</span>}
              <label className="flex items-center gap-2">
                <input type="checkbox" checked={glass} onChange={(e) => setGlass(e.target.checked)} />
                小组件放在毛玻璃壁纸上
              </label>
            </div>
          </header>

          {show("picks") && <TopPicks />}

          {show("numbers") && (
            <Section id="numbers" title="A · 数字" desc="实时数字、首次显示、长数字。每个都和现在的 RollingNumber 并排。">
              <Row name="实时更新：Remocn live-dashboard" note="花费 / tok/s 频繁变化：只动变了的那几位；新金额弹一个气泡；最新一行亮一下。" cost={["css"]}>
                {() => <LiveBoard />}
              </Row>
              <Row
                name="首次显示 / 长数字：Remocn stat-sequence · diminuendo · compact-stat"
                note="SlotText 给年度回顾和首屏；diminuendo 是纯样式。"
                cost={["css", "static"]}
              >
                {() => <NumberTypeBoard />}
              </Row>
              <Row name="Amicro：AnimatedNumber · VerticalWheelCounter" note="弹簧数值每帧都改文字（JS 帧）；滚轮只动变了的位（motion）。" cost={["js"]}>
                {() => <NumberBoard />}
              </Row>
            </Section>
          )}

          {show("quota") && (
            <Section id="quota" title="B · 配额条和配额环" desc="同一份数据，现在的画法和仓库里的画法并排。点按钮看变化时的动效。">
              <Row name="Remocn boss-bar 拖尾" note="用量增加时浅色先跳到新值，实色停 233ms 再追上；到 80% 以上闪一下。不抖动。" cost={["css"]}>
                {() => <QuotaTrailBoard />}
              </Row>
              <Row name="Amicro 子弹图 · 分段条 · 单环" note="子弹图：实色 = 已用，斜线 = 预测到重置还会用掉，竖线 = 上限。" cost={["css"]}>
                {() => <QuotaBoard />}
              </Row>
              <Row name="Remocn activity-rings vs 现在的双环" note="环表示已用；超过 100%（额外用量）时浅色再绕一圈。" cost={["css"]}>
                {() => <RingsBoard />}
              </Row>
            </Section>
          )}

          {show("charts") && (
            <Section id="charts" title="C · 图表" desc="柱图、折线、热力图、抖动纹理。只在挂载 / 新数据时动一次。">
              <Row name="Remocn animated-bar-chart · sparkline-thread" note="柱子错开 25ms 弹起；折线画一次，端点在新样本时绽放。" cost={["css"]}>
                {() => <ChartBoard />}
              </Row>
              <Row name="Remocn contribution-heatmap" note="一年 371 格在一个 SVG 里，按对角线弹出一次。" cost={["css"]}>
                {() => <HeatmapBoard />}
              </Row>
              <Row
                name="Amicro 单色热力图 · 年历 · 90 天条 · 抖动纹理"
                note="静态 SVG；悬停格子放大。斜线 / 点阵 / 点刻纹理来自 DitherPatternDefs。"
                cost={["static"]}
              >
                {() => (
                  <div className="flex flex-wrap items-start gap-4">
                    <HourHeatmap />
                    <UptimeStrip />
                    <DitherShare />
                    <YearHeatmap />
                  </div>
                )}
              </Row>
            </Section>
          )}

          {show("wrapped") && (
            <Section
              id="wrapped"
              title="D · 年度回顾和换页"
              desc="Remocn year-in-review 的结构：分段进度条、每页不同封面、大数字砸入、标题从遮罩里升起。点卡片右侧 = 下一页，左侧 = 上一页。"
            >
              <Row
                name="回顾页（Remocn year-in-review + push-through / focus-pull / slide-swap + mask-reveal-up）"
                note="回顾页有自己的配色，只画一份。"
                cost={["css", "loop"]}
                single
              >
                {() => <WrappedBoard />}
              </Row>
              <Row name="侧边栏换页（slide-swap 缩小版）" note="点上面的标签。" cost={["css"]}>
                {() => <PageSwapBoard />}
              </Row>
            </Section>
          )}

          {show("loading") && (
            <Section id="loading" title="E · 加载和同步" desc="循环动画只在 active 时挂载，窗口隐藏时暂停（html[data-paused]），减少动态效果时关闭。">
              <Row name="Remocn skeleton：叠放 + 交叉淡化" note="骨架和内容在同一格，盒子不跳；数据到了 400ms 淡化，之后卸载骨架。" cost={["loop", "css"]}>
                {() => <SkeletonSwapBoard />}
              </Row>
              <Row name="Amicro 骨架 / 同步指示" note="关掉 active，所有循环都卸载。" cost={["loop"]}>
                {() => <LoadingBoard />}
              </Row>
            </Section>
          )}

          {show("hover") && (
            <Section id="hover" title="F · 悬停和按钮" desc="Amicro SpotlightCard、card-hover、IconSwap。">
              <Row name="悬停样例" note="Spotlight 只在悬停时监听指针，每帧最多改一次 CSS 变量；只给主窗口。" cost={["css", "js"]}>
                {() => <HoverBoard />}
              </Row>
            </Section>
          )}

          {show("anim") && (
            <Section
              id="anim"
              title="G · 动画图标（lucide-animated）"
              desc="pqoqubbw/icons（MIT），469 个。映射到导航、操作和状态；只在悬停或状态变化时播一次。"
            >
              <Row name="导航：现在 vs 提议" note="悬停整行时通过 ref 播放；选中项是“配额”。" cost={["js"]}>
                {() => <NavCompare />}
              </Row>
              <Row name="操作按钮" note="悬停播一次。红圈 = 悬停期间循环。" cost={["js"]}>
                {() => <ActionIcons />}
              </Row>
              <Row name="状态" note="状态变化时播一次（点按钮模拟）。" cost={["js"]}>
                {() => (
                  <div className="flex flex-col gap-3">
                    <StateIcons />
                    <IconCosts />
                  </div>
                )}
              </Row>
            </Section>
          )}

          {!only && (
            <div className="border-t border-hairline-2 pt-6">
              <div className="hud">以下：参考截图方向（第一轮）</div>
            </div>
          )}

          {show("widget") && (
            <Section
              id="widget"
              title="1 · 小组件：替换双环"
              desc="同一份数据（Claude 38%/71%，ChatGPT 12%/54% 且会在重置前用完，Kimi 86%/93%），每行一种画法，Mini 240×80 + Standard 320×168。"
            >
              {(
                [
                  ["ring", "现在：双环", "外环 5h、内环每周，两环同粗同色，读不出主次；3 个 42px 环把 tok/s 挤到 80px。", ["css"]],
                  ["ticks", "A · 刻度环", "24 根刻度 = 5h 剩余，暗刻度 = 按预测在重置前会用掉的部分；内圈细线 = 每周。主次分明。", ["static", "css"]],
                  ["pill", "B · 发光胶囊 + 标记", "每个账号一行：粗条 5h（渐变 + 白色标记点），细条每周。比 3 个环窄，tok/s 多 50px。", ["static", "css"]],
                  ["arc", "C · 弧形仪表", "240° 开口弧，渐变 + 宽低透明度描边当光晕，端点白点；内圈细弧 = 每周。", ["static", "css"]],
                  ["strip", "D · 密集柱条", "5h 窗口 30 个 10 分钟桶：已过的桶是柱（用了多少），未来是点，虚线 = 可持续速度。需要后端给每桶用量。", ["static"]],
                ] as [Candidate, string, string, Cost[]][]
              ).map(([k, name, note, cost]) => (
                <Row key={k} name={name} note={note} cost={cost}>
                  {() => (
                    <div className={cn("flex items-center gap-4 rounded-[18px] p-4", glass && "lab-wall")} data-backdrop={glass ? "acrylic" : undefined}>
                      <MiniWidget kind={k} />
                      <StandardWidget kind={k} />
                    </div>
                  )}
                </Row>
              ))}
            </Section>
          )}

          {show("cards") && (
            <Section id="cards" title="2 · 配额卡片：三个方向" desc="同一个账号（ChatGPT Pro，5h 剩 12%，预计 38 分钟后用完）。">
              <Row
                name="1 瓷白+ · 2 HUD 黑卡 · 3 刻度 · （附）柱条"
                note="HUD 黑卡在两个主题里都是黑底（Live Activity 风格），适合放在概览顶部当主角；其余跟随主题。"
                cost={["static"]}
              >
                {() => (
                  <div className="flex flex-wrap items-start gap-4">
                    <QuotaCardPorcelain />
                    <QuotaCardHud />
                    <QuotaCardTicks />
                    <QuotaCardStrip />
                  </div>
                )}
              </Row>
            </Section>
          )}

          {show("tiles") && (
            <Section id="tiles" title="3 · 概览数字块：今日花费" desc="面积折线 · HUD 密集柱（紫→粉）· 按模型分段条。">
              <Row name="1 面积线 · 2 HUD 柱 · 3 按模型" note="数字用 Outfit 细体 + 等宽数字；标签用小号灰色。每块只有一个强调色。" cost={["static"]}>
                {() => (
                  <div className="flex flex-wrap items-start gap-4">
                    <StatTileArea />
                    <StatTileHud />
                    <StatTileModels />
                  </div>
                )}
              </Row>
            </Section>
          )}

          {show("icons") && (
            <Section id="icons" title="4 · 厂商图标" desc="每格：现在 → 提议的彩色 · 单色（主题墨色）· 单色（品牌色）。来源 Lobe Icons 1.107.0（MIT）。">
              <Row name="正式应用里的图标（16 / 20 px）" note="真实的 VendorMark 和 HarnessLogo，厂商行之后是全部 harness。" cost={["static"]}>
                {() => <ShippedRows />}
              </Row>
              <Row name="全部厂商" note="绿 = 已有，红 = 用错，黄 = 现在是字母，灰 = 以后可能用到。" cost={["static"]}>
                {() => (
                  <div className="flex flex-col gap-4">
                    <IconGrid />
                    <IconStrip />
                  </div>
                )}
              </Row>
            </Section>
          )}

          {show("micro") && (
            <Section id="micro" title="5 · 微交互" desc="悬停、数字滚动、标签滑动、数值变化时的过渡，以及需要严格限制的持续动画。">
              <Row name="交互样例" note="点按钮 / 悬停试试。徽章标出每种做法的开销。" cost={[]}>
                {() => <MicroBoard />}
              </Row>
            </Section>
          )}
        </div>
      </div>
    </MotionConfig>
  );
}

function Section({ id, title, desc, children }: { id: string; title: string; desc: string; children: ReactNode }) {
  return (
    <section id={id} className="flex flex-col gap-4">
      <div>
        <h2 className="font-display text-[19px] font-semibold">{title}</h2>
        <p className="text-[12px] text-ink-3">{desc}</p>
      </div>
      {children}
    </section>
  );
}

/** One candidate drawn in both themes side by side. */
function Row({ name, note, cost, children, single }: { name: string; note: string; cost: Cost[]; children: () => ReactNode; single?: boolean }) {
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-[13px] font-semibold">{name}</span>
        {cost.map((c) => (
          <CostBadge key={c} c={c} />
        ))}
        <span className="text-[11.5px] text-ink-3">{note}</span>
      </div>
      {single ? (
        <Pane>{children()}</Pane>
      ) : (
        <div className="grid grid-cols-2 gap-3 max-[1100px]:grid-cols-1">
          <Pane>{children()}</Pane>
          <Pane dark>{children()}</Pane>
        </div>
      )}
    </div>
  );
}

/** `--logo-ink: var(--ink)` is resolved on :root; a nested theme must re-declare it or mono marks keep the outer ink. */
const THEMED = { ["--logo-ink" as string]: "var(--ink)" };

function Pane({ dark, children }: { dark?: boolean; children: ReactNode }) {
  const id = `dz${useId().replace(/[^a-zA-Z0-9]/g, "")}`;
  return (
    <div
      data-theme={dark ? "dark" : undefined}
      className="relative min-w-0 overflow-x-auto rounded-[20px] border border-hairline-2 bg-bg p-3 text-ink"
      style={THEMED}
    >
      <DitherId.Provider value={id}>
        <DitherDefs id={id} />
        {children}
      </DitherId.Provider>
    </div>
  );
}
