import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { ALL_HARNESSES, HARNESS } from "@/lib/harness";

/** Dev-only (`/dev`): visual check of harness marks at several sizes. */
export function DevGallery() {
  const all = [...ALL_HARNESSES, "unknown" as const];
  return (
    <div className="flex h-full flex-col gap-6 overflow-auto p-8">
      <div className="flex flex-wrap gap-4">
        {all.map((h) => (
          <div key={h} className="flex w-[72px] flex-col items-center gap-1.5">
            <HarnessLogo harness={h} size={56} />
            <span className="text-center text-[10.5px] leading-tight text-ink-3">{HARNESS[h].name}</span>
          </div>
        ))}
      </div>
      {[28, 18, 14].map((s) => (
        <div key={s} className="flex items-center gap-3">
          <span className="num w-10 text-[12px] text-ink-3">{s}px</span>
          {all.map((h) => (
            <HarnessLogo key={h} harness={h} size={s} />
          ))}
        </div>
      ))}
    </div>
  );
}
