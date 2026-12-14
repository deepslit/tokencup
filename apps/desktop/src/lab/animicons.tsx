import { Boxes, Gauge, LayoutDashboard, MessagesSquare, PiggyBank, Settings, Sparkles, Trophy, Wrench, type LucideIcon } from "lucide-react";
import { useRef, useState, type ForwardRefExoticComponent, type HTMLAttributes, type RefAttributes } from "react";
import { cn } from "@/lib/cn";
import * as A from "./anim-icons";
import { CostBadge } from "./micro";

/**
 * lucide-animated (pqoqubbw/icons, MIT) mapped onto Tokencup's nav, actions and states. Every icon is static
 * until something happens: hover (actions), the whole nav row's hover via the imperative handle (nav), or a
 * one-off state change (states). Nothing runs on mount; `terminal` is the only one here that loops while
 * hovered (marked).
 */

type Handle = { startAnimation: () => void; stopAnimation: () => void };
type AnimIcon = ForwardRefExoticComponent<HTMLAttributes<HTMLDivElement> & { size?: number } & RefAttributes<Handle>>;

const NAV: {
  label: string;
  now: LucideIcon;
  anim: AnimIcon | null;
  note?: string;
}[] = [
  { label: "概览", now: LayoutDashboard, anim: A.LayoutGridIcon },
  { label: "项目", now: Boxes, anim: A.BoxesIcon },
  { label: "会话", now: MessagesSquare, anim: A.MessageSquareIcon },
  { label: "模型", now: Trophy, anim: null, note: "无对应，保持静态" },
  { label: "配额", now: Gauge, anim: A.GaugeIcon },
  { label: "工具", now: Wrench, anim: A.WrenchIcon },
  {
    label: "回本",
    now: PiggyBank,
    anim: A.HandCoinsIcon,
    note: "hand-coins 代替存钱罐",
  },
  { label: "回顾", now: Sparkles, anim: A.SparklesIcon },
  { label: "设置", now: Settings, anim: A.SettingsIcon },
];

/** A nav row: hovering the row (not just the glyph) plays the icon once through its handle. */
function NavRow({ label, still, anim, active }: { label: string; still: LucideIcon; anim: AnimIcon | null; active?: boolean }) {
  const ref = useRef<Handle>(null);
  const Still = still;
  const Anim = anim;
  return (
    <div
      onMouseEnter={() => ref.current?.startAnimation()}
      onMouseLeave={() => ref.current?.stopAnimation()}
      className={cn(
        "flex h-9 items-center gap-2.5 rounded-[12px] px-3 text-[13px]",
        active ? "bg-capsule text-on-ink" : "text-ink-2 hover:bg-[var(--surface-sunken)] hover:text-ink",
      )}
    >
      {Anim ? <Anim ref={ref} size={17} className="inline-flex" /> : <Still size={17} strokeWidth={1.8} />}
      {label}
    </div>
  );
}

export function NavCompare() {
  return (
    <div className="flex flex-wrap gap-6">
      {(["now", "anim"] as const).map((k) => (
        <div key={k} className="w-[188px] rounded-[20px] border border-hairline-2 bg-surface p-2">
          <div className="hud px-3 pt-1 pb-2">{k === "now" ? "现在 · lucide 静态" : "提议 · 悬停整行播一次"}</div>
          {NAV.map((n, i) => (
            <NavRow key={n.label} label={n.label} active={i === 4} still={n.now} anim={k === "now" ? null : n.anim} />
          ))}
        </div>
      ))}
      <ul className="max-w-[300px] self-center text-[11.5px] leading-relaxed text-ink-3">
        {NAV.filter((n) => n.note).map((n) => (
          <li key={n.label}>
            {n.label}：{n.note}
          </li>
        ))}
        <li>线宽：动画版固定 2，现在是 1.8；落地时改成 1.8 一致。</li>
        <li>没有挂载动画；路由切换时不播。</li>
      </ul>
    </div>
  );
}

const ACTIONS: [string, AnimIcon, boolean?][] = [
  ["刷新", A.RefreshCWIcon],
  ["搜索", A.SearchIcon],
  ["复制", A.CopyIcon],
  ["导出", A.DownloadIcon],
  ["添加", A.PlusIcon],
  ["编辑", A.SquarePenIcon],
  ["删除", A.DeleteIcon],
  ["撤销", A.RotateCCWIcon],
  ["显示", A.EyeIcon],
  ["隐藏", A.EyeOffIcon],
  ["打开", A.ArrowUpRightIcon],
  ["展开", A.ChevronDownIcon],
  ["主题", A.SunMoonIcon],
  ["提醒", A.BellIcon],
  ["筛选", A.SlidersHorizontalIcon],
  ["密钥", A.KeyCircleIcon],
  ["关闭", A.XIcon],
  ["确认", A.CheckIcon],
  ["终端", A.TerminalIcon, true],
];

export function ActionIcons() {
  return (
    <div className="flex flex-wrap gap-2">
      {ACTIONS.map(([label, Icon, loops]) => (
        <span key={label} className="flex flex-col items-center gap-1">
          <span
            className={cn(
              "grid size-10 place-items-center rounded-full border border-hairline-2 bg-surface-strong text-ink-2 hover:text-ink",
              loops && "ring-1 ring-bad/40",
            )}
          >
            <Icon size={18} className="inline-flex" />
          </span>
          <span className={cn("text-[10.5px]", loops ? "text-bad" : "text-ink-3")}>{loops ? `${label}·循环` : label}</span>
        </span>
      ))}
    </div>
  );
}

const STATES: { label: string; Icon: AnimIcon; tone: string; when: string }[] = [
  {
    label: "同步成功",
    Icon: A.CheckIcon,
    tone: "text-good",
    when: "配额刷新完成",
  },
  {
    label: "已授权",
    Icon: A.ShieldCheckIcon,
    tone: "text-good",
    when: "联网模式开启",
  },
  {
    label: "燃烧加速",
    Icon: A.FlameIcon,
    tone: "text-accent",
    when: "tok/s 比平时高 2 倍",
  },
  { label: "速度", Icon: A.ZapIcon, tone: "text-warn", when: "tok/s 新高" },
  {
    label: "配额重置",
    Icon: A.HourglassIcon,
    tone: "text-cyan",
    when: "5h 窗口刚重置",
  },
  {
    label: "倒计时",
    Icon: A.ClockIcon,
    tone: "text-ink-2",
    when: "离重置 < 10 分钟",
  },
  {
    label: "警告",
    Icon: A.BadgeAlertIcon,
    tone: "text-bad",
    when: "预计重置前用完",
  },
  {
    label: "网络恢复",
    Icon: A.WifiIcon,
    tone: "text-good",
    when: "离线 → 在线",
  },
  {
    label: "数据更新",
    Icon: A.ChartLineIcon,
    tone: "text-ink-2",
    when: "usage-updated 事件",
  },
  {
    label: "新纪录",
    Icon: A.ChartColumnIncreasingIcon,
    tone: "text-violet",
    when: "今日花费超过昨天",
  },
  {
    label: "活动",
    Icon: A.ActivityIcon,
    tone: "text-good",
    when: "会话开始",
  },
  {
    label: "资源",
    Icon: A.CpuIcon,
    tone: "text-ink-2",
    when: "Tokencup 自身占用（大组件）",
  },
  {
    label: "点赞",
    Icon: A.UpvoteIcon,
    tone: "text-ink-2",
    when: "回顾里给模型打分",
  },
  { label: "喜欢", Icon: A.HeartIcon, tone: "text-bad", when: "回顾结尾" },
  {
    label: "日历",
    Icon: A.CalendarDaysIcon,
    tone: "text-ink-2",
    when: "账单日到了",
  },
  {
    label: "回本",
    Icon: A.HandCoinsIcon,
    tone: "text-good",
    when: "本月回本",
  },
  {
    label: "庆祝",
    Icon: A.PartyPopperIcon,
    tone: "text-accent",
    when: "年度回顾入口",
  },
];

/** States: each icon plays once when its state changes (here: the button), via the handle. */
export function StateIcons() {
  const refs = useRef<(Handle | null)[]>([]);
  const [n, setN] = useState(0);
  const fire = () => {
    setN((x) => x + 1);
    refs.current.forEach((r, i) => setTimeout(() => r?.startAnimation(), i * 60));
  };
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center gap-2">
        <button type="button" onClick={fire} className="rounded-full bg-capsule px-3 py-1.5 text-[11.5px] text-on-ink">
          模拟状态变化（全部播一次）
        </button>
        <span className="text-[11px] text-ink-3">已触发 {n} 次 · 每个图标播完即停；悬停单个也会播</span>
      </div>
      <div className="grid grid-cols-[repeat(auto-fill,minmax(150px,1fr))] gap-2">
        {STATES.map((s, i) => (
          <div key={s.label} className="flex items-center gap-2.5 rounded-[12px] border border-hairline-2 bg-surface px-2.5 py-2">
            <span className={s.tone}>
              <s.Icon
                ref={(h: Handle | null) => {
                  refs.current[i] = h;
                }}
                size={20}
                className="inline-flex"
                onMouseEnter={() => refs.current[i]?.startAnimation()}
              />
            </span>
            <span className="min-w-0">
              <span className="block text-[12px] text-ink">{s.label}</span>
              <span className="block truncate text-[10px] text-ink-3">{s.when}</span>
            </span>
          </div>
        ))}
      </div>
    </div>
  );
}

export function IconCosts() {
  return (
    <div className="flex flex-wrap items-center gap-2 text-[11px] text-ink-3">
      <CostBadge c="js" /> 每个图标用 motion 的 useAnimation，悬停 / 状态变化时跑 0.3–2s，之后静止；挂载时不动。
      <CostBadge c="loop" /> terminal、battery-warning、alarm-clock 悬停期间循环（47 个图标有 repeat: Infinity），只能挂在悬停上。
    </div>
  );
}
