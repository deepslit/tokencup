import type { DashboardVariant, WidgetSettings, WidgetSize } from "@tokencup/contract";
import { Check } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useSettings, useUpdateSettings } from "@/data/queries";
import { openMainAt, source } from "@/data/source";
import { cn } from "@/lib/cn";
import { menuPoint } from "./menuPoint";


const SIZES: WidgetSize[] = ["compact", "regular", "expanded"];
const VARIANTS: DashboardVariant[] = ["standard", "beta"];
const OPACITY = [1, 0.9, 0.8, 0.7];

/**
 * `pnpm dev` stand-in for the native widget menu (`showWidgetMenu`). Mirrors its
 * items: 尺寸 / 样式 / 不透明度 / 始终置顶 / 鼠标穿透 / 全屏时自动隐藏 / 打开 Tokencup /
 * 设置… / 隐藏浮窗 / 退出. Choices are saved as settings, like the backend does.
 * No module group: modules are edited in Settings → 浮窗 only (WIDGET-TIERS.md).
 */
export default function MockWidgetMenu() {
  const { t } = useTranslation();
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const settings = useSettings();
  const update = useUpdateSettings();
  const w = settings.data?.widget;
  const [failure, setFailure] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    const show = () => {
      menuPoint.pending = false;
      setFailure(null);
      setAt({ x: menuPoint.x, y: menuPoint.y });
    };
    const hide = () => setAt(null);
    const key = (e: KeyboardEvent) => e.key === "Escape" && hide();
    window.addEventListener("tokencup:widget-menu", show);
    if (menuPoint.pending) show();
    window.addEventListener("keydown", key);
    window.addEventListener("blur", hide);
    return () => {
      window.removeEventListener("tokencup:widget-menu", show);
      window.removeEventListener("keydown", key);
      window.removeEventListener("blur", hide);
    };
  }, []);

  if (!at || !w) return null;
  const set = (patch: Partial<WidgetSettings>) => update({ widget: { ...w, ...patch } });
  const close = () => setAt(null);
  const run = async (action: () => Promise<void>, error: string) => {
    if (busy) return;
    setBusy(true);
    setFailure(null);
    try {
      await action();
      close();
    } catch {
      setFailure(error);
    } finally {
      setBusy(false);
    }
  };
  const left = Math.max(4, Math.min(at.x, window.innerWidth - 230));
  // the menu is ~410 px tall: keep it on screen near the bottom edge
  const top = Math.max(0, Math.min(at.y, window.innerHeight - 420));

  return (
    <div className="fixed inset-0 z-50" onMouseDown={close} onContextMenu={(e) => (e.preventDefault(), close())}>
      <div
        role="menu"
        onMouseDown={(e) => e.stopPropagation()}
        aria-busy={busy}
        className="glass-strong absolute max-h-[calc(100vh-10px)] w-[220px] max-w-[calc(100vw-8px)] overflow-auto rounded-xl p-1 text-[12.5px] text-ink shadow-[var(--shadow-card)]"
        style={{ left, top }}
      >
        <Group label={t("widget.menu.size")}>
          {SIZES.map((s) => (
            <Pill key={s} on={w.size === s} onClick={() => set({ size: s })}>
              {t(`widget.sizes.${s}`)}
            </Pill>
          ))}
        </Group>
        {/* native: submenu 样式 with wm-variant-standard / wm-variant-beta; null counts as 正式版 */}
        <Group label={t("widget.menu.style")}>
          {VARIANTS.map((v) => (
            <Pill key={v} on={(w.variant ?? "standard") === v} onClick={() => set({ variant: v })}>
              {t(`beta.variant.${v}`)}
            </Pill>
          ))}
        </Group>
        <Group label={t("widget.menu.opacity")}>
          {OPACITY.map((o) => (
            <Pill key={o} on={Math.abs(w.opacity - o) < 0.025} onClick={() => set({ opacity: o })}>
              {Math.round(o * 100)}
            </Pill>
          ))}
        </Group>
        <Sep />
        <Item check={w.alwaysOnTop} onClick={() => set({ alwaysOnTop: !w.alwaysOnTop })}>
          {t("widget.menu.onTop")}
        </Item>
        <Item check={w.clickThrough} onClick={() => set({ clickThrough: !w.clickThrough })}>
          {t("widget.menu.clickThrough")}
        </Item>
        <Item check={w.hideOnFullscreen} onClick={() => set({ hideOnFullscreen: !w.hideOnFullscreen })}>
          {t("widget.menu.hideFullscreen")}
        </Item>
        <Sep />
        <Item onClick={() => void run(() => openMainAt("/"), t("widget.unavailable"))}>{t("widget.menu.open")}</Item>
        <Item onClick={() => void run(() => openMainAt("/settings#widget"), t("widget.unavailable"))}>{t("widget.menu.settings")}</Item>
        <Sep />
        <Item onClick={() => void run(() => source().hideWidget(), t("nav.widgetFailed"))}>{t("widget.menu.hide")}</Item>
        {failure && <div role="alert" className="px-2 py-1">{failure}</div>}
        <Item onClick={close}>{t("widget.menu.quit")}</Item>
      </div>
    </div>
  );
}

function Group({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="px-2 py-1.5">
      <div className="mb-1 text-[11px] text-ink-3">{label}</div>
      <div className="flex flex-wrap gap-1">{children}</div>
    </div>
  );
}

function Pill({ on, onClick, children }: { on: boolean; onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={on}
      className={cn("num rounded-md px-2 py-0.5 text-[11.5px]", on ? "bg-accent text-white" : "bg-[var(--ring-track)] text-ink-2 hover:text-ink")}
    >
      {children}
    </button>
  );
}

function Item({ check, onClick, children }: { check?: boolean; onClick: () => void; children: ReactNode }) {
  return (
    <button type="button" role="menuitem" onClick={onClick} className="flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left hover:bg-[var(--ring-track)]">
      <span className="grid size-3.5 place-items-center text-accent">{check && <Check size={13} />}</span>
      {children}
    </button>
  );
}

function Sep() {
  return <div className="mx-2 my-1 h-px bg-[var(--hairline-2)]" />;
}
