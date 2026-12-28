import type { DeviceScope, SeriesBucket, TimeRange, UsageSeries } from "@tokencup/contract";
import { memo, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import { BucketTipLayer, useBucketTip, type TipRow } from "@/components/charts/bucketTip";
import { Sparkline } from "@/components/charts/Sparkline";
import { useElementSize } from "@/components/charts/useElementSize";
import { Cost } from "@/components/ui/Cost";
import { TokenTotal } from "@/components/ui/TokenTotal";
import { useBreakdown } from "@/data/queries";
import { ERROR_KINDS, errorsByKindOf, type ErrorKind } from "@/lib/errors";
import { ModelTokens } from "../ModelTokens";
import { int, shortModel, usd } from "@/lib/format";
import { HARNESS, harnessMeta } from "@/lib/harness";
import { mixOfSum } from "@/lib/price";
import { previousRange, type RangeKey } from "@/lib/range";
import { bucketTitle, nowIndex } from "../standard/buckets";
import { whenOf } from "./MoneyCards";
import { BxCard, CardSkeleton, Rich, useRangeName, type Light } from "./parts";

type Bucket = Exclude<SeriesBucket, "auto">;

const L_REQ: Light = { at: "100% 100%", at2: "0% 0%", hp: "45% 40%" };
const L_MODEL: Light = { at: "100% 0%", at2: "0% 110%", hp: "45% 55%" };

/** Share of failed requests at which a bucket counts as "失败多". */
const MANY = 0.05;

/* ---------- 请求顺不顺 ---------- */

export const BxHealthCard = memo(function BxHealthCard({ series, byHarness, rangeKey }: { series: UsageSeries | undefined; byHarness: UsageSeries | null | undefined; rangeKey: RangeKey }) {
  const { t } = useTranslation();
  const rangeName = useRangeName(rangeKey);
  const host = useRef<HTMLDivElement>(null);
  const { width } = useElementSize(host);
  const view = useMemo(() => {
    if (!series) return null;
    const bucket = series.bucket as Bucket;
    const nowIdx = nowIndex(series.points, bucket, Date.now());
    const kinds: Partial<Record<ErrorKind, number>> = {};
    let known = false;
    for (const p of series.points) {
      const k = errorsByKindOf(p);
      if (!k) continue;
      known = true;
      for (const [kind, n] of Object.entries(k)) kinds[kind as ErrorKind] = (kinds[kind as ErrorKind] ?? 0) + (n ?? 0);
    }
    const worst = series.points.reduce((a, p, i) => (p.errors > (series.points[a]?.errors ?? 0) ? i : a), 0);
    // the harness with the most failures in the worst bucket
    let harness: { name: string; n: number } | null = null;
    for (const g of byHarness?.groups ?? []) {
      const n = g.points[worst]?.errors ?? 0;
      if (g.key !== "other" && n > (harness?.n ?? 0)) harness = { name: g.key in HARNESS ? harnessMeta(g.key as keyof typeof HARNESS).name : g.label, n };
    }
    return { bucket, nowIdx, kinds: known ? kinds : null, worst, harness };
  }, [series, byHarness]);
  const n = series?.points.length ?? 0;
  const { tip, band } = useBucketTip(host, { n, left: 0, width, top: 42, height: 34 }, (i) => {
    const p = series?.points[i];
    if (!p || !view || (view.nowIdx != null && i > view.nowIdx)) return null;
    const rows: TipRow[] = [
      { color: "var(--c)", label: t("beta.req.requests"), value: int(p.requests) },
      { color: p.errors ? "var(--bad)" : undefined, label: t("beta.req.failed"), value: int(p.errors) },
    ];
    const k = errorsByKindOf(p);
    if (k) for (const kind of ERROR_KINDS) if (k[kind]) rows.push({ label: t(`std.log.kinds.${kind}`), value: int(k[kind]!), muted: true });
    return { title: bucketTitle(p.startMs, view.bucket), rows };
  });
  if (!series || !view) return <CardSkeleton span={6} role="req" light={L_REQ} />;
  const { requests: r, errors: e } = series.totals;
  const ok = r > 0 ? (1 - e / r) * 100 : null;
  const kindText = view.kinds
    ? ERROR_KINDS.filter((k) => view.kinds![k])
        .sort((a, b) => view.kinds![b]! - view.kinds![a]!)
        .slice(0, 3)
        .map((k) => t("beta.req.kind", { kind: t(`std.log.kinds.${k}`), n: view.kinds![k] }))
        .join(t("beta.req.sep"))
    : "";
  const cell = (i: number) => {
    const p = series.points[i];
    if (view.nowIdx != null && i > view.nowIdx) return { background: "var(--bx-track)", opacity: 0.6 };
    if (p.requests === 0) return { background: "var(--bx-track)" };
    if (p.errors === 0) return { background: "var(--c)", opacity: 0.75 };
    return { background: p.errors / p.requests >= MANY ? "var(--bad)" : "var(--warn)" };
  };
  const wp = series.points[view.worst];
  const foot =
    e === 0
      ? t("beta.req.footNone")
      : view.harness
        ? t("beta.req.foot", { when: whenOf(t, wp.startMs, view.bucket), n: wp.errors, harness: view.harness.name })
        : t("beta.req.footWhen", { when: whenOf(t, wp.startMs, view.bucket), n: wp.errors });
  return (
    <BxCard role="req" span={6} light={L_REQ} q={t("beta.req.q")} scope={`${rangeName} · ${t(`beta.cell.${view.bucket}`)}`} foot={<Rich text={foot} />}>
      <div className="bx-big">
        {ok == null ? "—" : ok >= 99.95 || ok === 0 ? Math.round(ok) : ok.toFixed(1)}
        <small>%</small>
        <small className="ml-2 text-[0.35em]">{t("beta.req.success")}</small>
      </div>
      <div className="bx-delta">
        {e === 0 ? (
          t("beta.req.allOk", { r: int(r) })
        ) : (
          <>
            <Rich text={t("beta.req.delta", { r: int(r), e: int(e) })} bClass="bx-up" />
            {kindText && `${t("beta.req.colon")}${kindText}`}
          </>
        )}
      </div>
      <div ref={host} className="relative mt-4">
        <div className="bx-cells flex h-[34px] gap-[3px]">
          {series.points.map((_, i) => (
            <i key={i} className="block flex-1 rounded-[3px]" style={cell(i)} />
          ))}
        </div>
        <BucketTipLayer tip={tip} band={band} top={0} height={34} />
      </div>
      <div className="bx-ends">
        <span>{whenOf(t, series.points[0]?.startMs ?? 0, view.bucket)}</span>
        <span className="flex gap-3">
          {(["ok", "some", "many"] as const).map((k) => (
            <span key={k} className="flex items-center gap-1">
              <i className="block size-2 rounded-[2px]" style={{ background: k === "ok" ? "var(--c)" : k === "some" ? "var(--warn)" : "var(--bad)" }} />
              {t(`beta.req.legend.${k}`)}
            </span>
          ))}
        </span>
        <span>{view.nowIdx != null ? t("std.now") : whenOf(t, series.points[n - 1]?.startMs ?? 0, view.bucket)}</span>
      </div>
    </BxCard>
  );
});


/* ---------- 钱花在哪个模型上 ---------- */

export const BxModelCard = memo(function BxModelCard({ range, scope, rangeKey }: { range: TimeRange; scope: DeviceScope | null; rangeKey: RangeKey }) {
  const { t } = useTranslation();
  const rangeName = useRangeName(rangeKey);
  const cur = useBreakdown(range, "model", { scope }).data;
  const prevRange = useMemo(() => previousRange(range), [range]);
  const prev = useBreakdown(prevRange, "model", { scope }).data;
  const rows = useMemo(() => {
    if (!cur) return null;
    const before = new Map((prev ?? []).map((r) => [r.key, r.costUsd]));
    return [...cur]
      .sort((a, b) => b.costUsd - a.costUsd)
      .slice(0, 5)
      .map((r) => {
        const p = before.get(r.key);
        return { r, d: p != null && p > 0 ? ((r.costUsd - p) / p) * 100 : null };
      });
  }, [cur, prev]);
  if (cur === undefined) return <CardSkeleton span={6} role="neu" light={L_MODEL} />;
  if (cur === null || !rows) return null;
  const total = cur.reduce((a, r) => a + r.costUsd, 0);
  const top = rows[0];
  const when = rangeKey === "today" ? t("beta.model.yesterday") : t("beta.model.previous");
  const foot = !top || total <= 0 ? t("beta.model.footNone") : top.d == null ? t("beta.model.footNew", { model: shortModel(top.r.label), p: Math.round((top.r.costUsd / total) * 100) }) : t(top.d >= 0 ? "beta.model.footUp" : "beta.model.footDown", { model: shortModel(top.r.label), p: Math.round((top.r.costUsd / total) * 100), when, d: Math.round(Math.abs(top.d)) });
  return (
    <BxCard role="neu" span={6} light={L_MODEL} q={t("beta.model.q")}
      scope={<span className="flex items-center gap-3 text-[12px]">
        <ModelTokens rows={cur} rangeKey={rangeKey} />
        <span className="bx-scope">{rangeName}</span>
      </span>}
      foot={<Rich text={foot} />}>
      <div className="mt-2.5">
        {rows.map(({ r, d }) => (
          <div key={r.key} className="bx-row" style={{ gridTemplateColumns: "minmax(0, 1fr) 110px 98px 58px" }}>
            <div className="min-w-0">
              <div className="truncate text-[13px]">{shortModel(r.label)}</div>
              <div className="bx-meta truncate">
                {r.harnesses.map((h) => harnessMeta(h).short).join(" · ")}
                {" · "}<TokenTotal counts={r.tokens} /> tok
                {r.speed != null && ` · ${Math.round(r.speed)} tok/s`}
              </div>
            </div>
            <Sparkline values={r.trendCost} width={110} height={26} color="var(--c)" />
            <span className="num font-display text-right text-[14px]">
              <Cost mix={mixOfSum(r.costUsd, r)} text={usd(r.costUsd, { decimals: r.costUsd >= 100 ? 0 : 2 })} />
            </span>
            <span className={`bx-pill ${d == null ? "bx-pill-eq" : d > 0.5 ? "bx-pill-up" : d < -0.5 ? "bx-pill-down" : "bx-pill-eq"}`}>{d == null ? t("beta.model.new") : `${d > 0 ? "+" : ""}${Math.round(d)}%`}</span>
          </div>
        ))}
      </div>
    </BxCard>
  );
});
