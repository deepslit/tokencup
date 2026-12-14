/** Billing variants are part of the exact model key in rollups and prices.
 * Keep in sync with tokencup_model::ServiceTier. No guesses from a vendor's
 * model name, reasoning effort, throughput or a current app preference.
 */
export const tierLabels = {
  standard: "Standard",
  fast: "Fast",
  ultrafast: "Ultrafast",
  flex: "Flex",
  fastRequested: "Fast?",
  ultrafastRequested: "Ultrafast?",
} as const;
export type ServiceTier = keyof typeof tierLabels;
const keys = Object.keys(tierLabels) as ServiceTier[];
const suffixes = keys.map((tier) => ({ tier, suffix: ` [${tierLabels[tier]}]` }));
const raw = " [Raw]";

export function splitModelTier(model: string): { base: string; tier: ServiceTier | null; suffix: string } {
  if (model.endsWith("]")) {
    for (const { tier, suffix } of suffixes) {
      if (model.endsWith(suffix) && model.length > suffix.length) return { base: model.slice(0, -suffix.length), tier, suffix };
    }
    // A literal vendor ID with a reserved ending was escaped during ingestion.
    if (model.endsWith(raw)) return { base: model.slice(0, -raw.length), tier: null, suffix: raw };
  }
  return { base: model, tier: null, suffix: "" };
}

export function requestedOnly(tier: ServiceTier | null) {
  return tier === "fastRequested" || tier === "ultrafastRequested";
}

/** The row a stored key belongs to, as ServiceTier::identity: Standard counts as the plain model, and requested
 * and confirmed acceleration share one row. */
export function modelIdentity(model: string): string {
  const { base, tier } = splitModelTier(model);
  if (requestedOnly(tier)) return `${base} [${tierName(tier!)}]`;
  if (tier !== "standard") return model;
  return splitModelTier(base).suffix ? base + raw : base;
}

/** "Fast" for a requested and a confirmed key alike. */
export const tierName = (tier: ServiceTier) => tierLabels[tier].replace("?", "");

/** Models, not rows: a model and its Fast row count once. */
export const countModels = (models: readonly string[]) => new Set(models.map((m) => splitModelTier(m).base)).size;

/** The colour of an accelerated row: a tint of its model's colour, in both themes. */
export function tierShade(color: string, model: string): string {
  const { tier } = splitModelTier(model);
  if (!tier || tier === "standard" || tier === "flex") return color;
  return `color-mix(in oklab, ${color} ${tierName(tier) === "Fast" ? 55 : 35}%, var(--surface-strong))`;
}

type Count = { model: string; requests: number };

export function tierCounts(rows: readonly (Count & { billing?: Count[] })[]) {
  const counts = { standard: 0, fast: 0, ultrafast: 0, flex: 0, unknown: 0 };
  for (const { model, requests } of rows.flatMap((row) => row.billing ?? [row])) {
    const { tier } = splitModelTier(model);
    counts[(tier ? tierName(tier).toLowerCase() : "unknown") as keyof typeof counts] += requests;
  }
  return counts;
}
