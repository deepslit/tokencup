import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { VendorMark } from "@/components/ui/VendorMark";
import { vendorMeta } from "@/lib/accounts";
import { ALL_HARNESSES, harnessMeta } from "@/lib/harness";
import { cn } from "@/lib/cn";
import { LAB_VENDORS, VendorIcon, hasColor, type Status } from "./vendors";

const STATUS: Record<Status, { text: string; cls: string }> = {
  ok: { text: "已有", cls: "text-good" },
  wrong: { text: "用错", cls: "text-bad" },
  missing: { text: "缺（字母）", cls: "text-warn" },
  new: { text: "新增", cls: "text-ink-3" },
};

/** VENDOR_META keys + harness ids that VendorMark understands today (for the "now" column). */
const KNOWN_NOW = new Set(["anthropic", "openai", "google", "kimi", "moonshot", "deepseek", "xai", "zhipu", "minimax", "mimo", "volcengine", "openrouter", "stepfun", "siliconflow", "ollama", "claude", "codex", "gemini", "copilot", "qoder", "codebuddy"]);

/** Icon set grid: per vendor — today's mark, proposed colour, mono in ink, mono in brand colour. */
export function IconGrid() {
  return (
    <div className="grid grid-cols-[repeat(auto-fill,minmax(132px,1fr))] gap-2">
      {LAB_VENDORS.map((v) => (
        <div key={v.key} className="lab-lift rounded-[14px] border border-hairline-2 bg-surface px-2.5 py-2" title={v.note}>
          <div className="flex items-center justify-between gap-1">
            <span className="truncate text-[11.5px] font-medium text-ink">{v.name}</span>
            <span className={cn("shrink-0 text-[10px]", STATUS[v.status].cls)}>{STATUS[v.status].text}</span>
          </div>
          <div className="mt-2 flex items-center gap-2.5">
            <span className="grid size-6 place-items-center rounded-md border border-dashed border-hairline-2" title="现在">
              {KNOWN_NOW.has(v.key) ? <VendorMark vendor={v.key} size={16} /> : <span className="text-[10px] text-ink-4">—</span>}
            </span>
            <span className="text-[10px] text-ink-4">→</span>
            <VendorIcon k={v.key} size={24} variant="color" />
            <VendorIcon k={v.key} size={18} variant="ink" />
            <VendorIcon k={v.key} size={18} variant="brand" />
          </div>
          <div className="mt-1 truncate text-[9.5px] text-ink-4">{hasColor(v.key) ? "彩色 + 单色" : "仅单色"} · {v.now}</div>
        </div>
      ))}
    </div>
  );
}

/** Small sizes as used in widget rows (14) and chips (16), on one line, to judge legibility. */
export function IconStrip() {
  return (
    <div className="flex flex-col gap-2">
      {[14, 16, 20].map((s) => (
        <div key={s} className="flex flex-wrap items-center gap-2">
          <span className="num w-8 text-[11px] text-ink-3">{s}px</span>
          {LAB_VENDORS.map((v) => (
            <VendorIcon key={v.key} k={v.key} size={s} variant={v.key === "openai" || v.key === "xai" || v.key === "ollama" || v.key === "cursor" ? "ink" : "color"} />
          ))}
        </div>
      ))}
    </div>
  );
}

const SHIPPED = ["mimo", "openai", "anthropic", "google", "zhipu", "minimax", "volcengine", "openrouter", "stepfun", "siliconflow", "ollama", "deepseek", "xai", "kimi"];

/** The shipping marks as list rows at 16 / 20 px (quota rows, widget, overview): vendors, then every harness. */
export function ShippedRows() {
  return (
    <div className="grid grid-cols-2 gap-x-6 gap-y-3">
      {[16, 20].map((s) => (
        <div key={s} className="flex flex-col gap-1">
          <span className="num text-[11px] text-ink-3">{s}px</span>
          {SHIPPED.map((v) => (
            <span key={v} className="flex items-center gap-2 text-[12.5px] text-ink">
              <VendorMark vendor={v} size={s} />
              {vendorMeta(v).name}
            </span>
          ))}
          <span className="mt-1 flex flex-wrap items-center gap-2">
            {ALL_HARNESSES.map((h) => (
              <HarnessLogo key={h} harness={h} size={s} title={harnessMeta(h).name} />
            ))}
          </span>
        </div>
      ))}
    </div>
  );
}
