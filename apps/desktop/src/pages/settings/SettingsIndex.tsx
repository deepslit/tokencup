import { AlertTriangle, Bell, BookOpen, CircleGauge, CreditCard, Database, FolderGit2, MonitorSmartphone, Palette, PanelsTopLeft, Search, Terminal, X } from "lucide-react";
import { memo, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, useLocation, useNavigate } from "react-router";
import { usePageShown } from "@/components/layout/pageReady";
import { useDesktopStatus } from "@/data/queries";
import { shortcutLabel } from "@/lib/shortcuts";
import { Download } from "lucide-react";

/** Only public setting names and help keywords are indexed. No account, host, folder or credential values. */
const categories = [
  { id: "appearance", title: "settings.appearanceGeneral", icon: Palette,
    fields: ["settings.theme", "settings.palette", "settings.motion", "settings.language", "settings.launchOnStartup", "settings.redact"],
    terms: "theme color dark light language startup privacy redact animation 中文 英文 深色 浅色 自动开启 自启动 开机启动 开机自启 隐私 脱敏 分享 动画 颜色" },
  { id: "widget", title: "settings.widget", icon: PanelsTopLeft,
    fields: ["settings.hotkey", "settings.widgetEnabled", "settings.widgetSize", "settings.widgetVariant", "settings.alwaysOnTop", "settings.clickThrough", "settings.hideOnFullscreen", "settings.opacity"],
    terms: "widget float shortcut hotkey modules size opacity transparent 快捷键 热键 悬浮窗 大小 模块 透明度 穿透 置顶" },
  { id: "subscriptions", title: "settings.subscriptions", icon: CreditCard,
    fields: ["settings.planName", "settings.billingDay", "settings.modelPrefixes", "settings.add"],
    terms: "subscription price billing plan roi 计划 月费 回本 账单 扣费 套餐" },
  { id: "budget", title: "settings.budget", icon: Bell,
    fields: ["settings.budgetDaily", "settings.budgetMonthly", "settings.alertPercent"],
    terms: "alerts limits notifications 费用 通知 预警 提醒 额度" },
  { id: "quota", title: "settings.quotaNetwork", icon: CircleGauge,
    fields: ["settings.quotaAuto", "settings.pollMinutes", "settings.manualAdd"],
    terms: "providers api key login refresh poll quota network 供应商 手动添加 登录 密钥 轮询 刷新 额度 联网" },
  { id: "prices", title: "prices.title", icon: BookOpen,
    fields: ["prices.online", "prices.model"],
    terms: "price cost token usd custom 模型 价格 单价 自定义 费用 估算" },
  { id: "projects", title: "settings.projects.title", icon: FolderGit2,
    fields: [], terms: "git rename hidden workspace folder merge groups 项目 文件夹 路径 工作区 重命名 隐藏 合并 分组" },
  { id: "sources", title: "settings.sources", icon: Database,
    fields: ["settings.readCcSwitch", "settings.syncNow", "history.title", "settings.claudeCollection", "settings.codexCollection"],
    terms: "cc-switch ccusage import logs harness history sources claude codex ephemeral otel telemetry CLI 数据源 采集 遥测 临时会话 历史 导入 记录 日志 去重 扫描 同步" },
  { id: "devices", title: "devices.title", icon: MonitorSmartphone,
    fields: ["devices.thisName", "devices.paired", "devices.fingerprint", "devices.shareNames", "devices.anyNetwork"],
    terms: "sync device pair network 多设备 同步 配对 局域网 共享" },
  { id: "statusline", title: "settings.statusline.title", icon: Terminal,
    fields: [], terms: "cli console statusline terminal install 终端 状态栏 安装 命令行" },
  { id: "updates", title: "updates.title", icon: Download,
    fields: ["updates.current", "updates.daily", "updates.check", "updates.releases"],
    terms: "about version releases download install update changelog 关于 版本 更新 下载 安装 发布 日志" },
] as const;

export type Category = (typeof categories)[number]["id"];
const targets = new Map<string, Category>([
  ["desktop-startup", "appearance"], ["general", "appearance"], ["desktop-hotkey", "widget"],
  ["history-sources", "sources"], ["providers", "quota"], ["manual-add", "quota"],
]);

export function categoryFor(hash: string): Category {
  const id = hash.slice(1);
  return targets.get(id) ?? categories.find((entry) => entry.id === id)?.id ?? "appearance";
}

const normalize = (s: string) => s.toLocaleLowerCase().replace(/[\s._-]/g, "");

export const SettingsIndex = memo(function SettingsIndex({ active }: { active: Category }) {
  const { t } = useTranslation();
  const { search } = useLocation();
  const navigate = useNavigate();
  const shown = usePageShown();
  const desktop = useDesktopStatus().data;
  const warning = (id: Category) => id === "appearance" ? desktop?.startupFailed : id === "widget" ? desktop?.hotkeyFailed : false;
  const field = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const word = normalize(query);
  const words = query.trim().split(/\s+/).map(normalize).filter(Boolean);
  const list = categories.flatMap((entry) => {
    const title = t(entry.title);
    if (!word || normalize(title).includes(word)) return [{ ...entry, title, hint: "", rank: 0 }];
    const fields = entry.fields.map((key) => t(key));
    const hint = fields.find((v) => normalize(v).includes(word));
    const terms = normalize([title, ...fields, entry.terms].join(" "));
    if (!words.every((part) => terms.includes(part))) return [];
    return [{ ...entry, title, hint: hint ?? "", rank: hint ? 1 : 2 }];
  }).sort((a, b) => a.rank - b.rank);
  useEffect(() => {
    if (!shown) return;
    const find = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || document.querySelector("dialog[open]")) return;
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "f") {
        event.preventDefault();
        field.current?.focus();
        field.current?.select();
      }
    };
    window.addEventListener("keydown", find);
    return () => window.removeEventListener("keydown", find);
  }, [shown]);
  const target = (id: Category) => ({ pathname: "/settings", search, hash: "#" + id });
  return (
    <div className="tc-settings-index">
      <div className="flex h-9 shrink-0 items-center gap-2 rounded-xl border border-hairline-2 bg-surface-strong px-2.5 text-ink-3 focus-within:border-ink-3">
        <Search size={15} className="shrink-0" />
        <input ref={field} type="text" autoComplete="off" spellCheck={false} value={query}
          className="min-w-0 flex-1 bg-transparent text-[12.5px] text-ink outline-none placeholder:text-ink-4 focus-visible:outline-none"
          aria-label={t("settings.find")} placeholder={t("settings.find")} aria-keyshortcuts="Control+F Meta+F"
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing) return;
            if (event.key === "Escape") setQuery("");
            if (event.key === "Enter" && list[0]) {
              navigate(target(list[0].id));
              setQuery("");
            }
          }}
        />
        {query ? (
          <button type="button" aria-label={t("settings.clearSearch")} className="grid size-6 place-items-center rounded-md hover:bg-hairline-2"
            onClick={() => { setQuery(""); field.current?.focus(); }}>
            <X size={14} />
          </button>
        ) : <kbd className="text-[10px]">{shortcutLabel("CmdOrCtrl+F", undefined, " ")}</kbd>}
      </div>
      <nav aria-label={t("settings.categories")} className="mt-3 flex flex-col gap-0.5">
        {list.map(({ id, title, icon: Icon, hint }) => (
          <Link key={id} to={target(id)} aria-current={id === active ? "location" : undefined}
            className="tc-settings-link" onClick={() => setQuery("")}>
            <Icon size={16} className="shrink-0" />
            <span className="min-w-0">
              {title}
              {hint && <span className="block truncate text-[11.5px] font-normal text-ink-3" title={hint}>{hint}</span>}
            </span>
            {warning(id) && (
              <span title={t("settings.desktopWarning")} className="ml-auto shrink-0 text-warn">
                <AlertTriangle size={15} /><span className="sr-only">{t("settings.desktopWarning")}</span>
              </span>
            )}
          </Link>
        ))}
      </nav>
      <div role="status" className="text-[12px] leading-relaxed text-ink-3">
        {!list.length ? t("settings.noResults") : word && <span className="sr-only">{t("settings.matches", { n: list.length })}</span>}
      </div>
    </div>
  );
});
