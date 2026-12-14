import { DatabaseZap } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useTranslation } from "react-i18next";
import { Card } from "@/components/ui/Card";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { useSyncStatus } from "@/data/queries";
import { int } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { spring } from "@/lib/motion";

/**
 * The first sync reads every harness log on the machine and can take a couple
 * of minutes. While it runs (and nothing has finished syncing yet) show what
 * is being read instead of a dashboard full of zeros.
 */
export function FirstSyncBanner() {
  const { t } = useTranslation();
  const { data } = useSyncStatus(true);
  const first = !!data?.syncing && data.sources.every((s) => !s.lastSyncMs);
  const found = (data?.sources ?? []).filter((s) => s.detected);
  const total = found.reduce((n, s) => n + s.eventsTotal, 0);
  return (
    <AnimatePresence>
      {first && (
        <motion.div initial={{ opacity: 0, height: 0 }} animate={{ opacity: 1, height: "auto" }} exit={{ opacity: 0, height: 0 }} transition={spring.smooth} className="px-2 pt-3">
          <Card variant="ink" padded={false} glow={[{ tone: "amber", className: "-top-20 right-10", size: 260 }]}>
            <div className="flex flex-wrap items-center gap-4 p-4 pl-5">
              <span className="flex size-10 shrink-0 items-center justify-center rounded-full bg-white/10 text-accent">
                <DatabaseZap size={18} />
              </span>
              <div className="min-w-0 flex-1">
                <div className="text-[14px]">{t("sync.firstTitle")}</div>
                <div className="mt-0.5 text-[12px] opacity-60">{t("sync.firstDesc", { n: int(total) })}</div>
                <div className="mt-2.5 h-1 overflow-hidden rounded-full bg-white/10">
                  <div className="skeleton h-full w-full rounded-full" />
                </div>
              </div>
              <ul className="flex flex-wrap gap-1.5">
                {found.map((s) => (
                  <li key={s.harness} className="inline-flex h-7 items-center gap-1.5 rounded-full bg-white/[0.07] py-0.5 pr-2.5 pl-0.5 text-[11.5px]" title={harnessMeta(s.harness).name}>
                    <HarnessLogo harness={s.harness} size={22} />
                    <span className="num opacity-80">{int(s.eventsTotal)}</span>
                  </li>
                ))}
              </ul>
            </div>
          </Card>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
