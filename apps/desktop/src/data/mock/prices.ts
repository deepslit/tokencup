import type { Priced } from "@/lib/price";
import { HOUR } from "@/lib/range";
import type { Harness, ManualPrice, ManualPriceInput, PriceStatus } from "@tokencup/contract";
import { MODEL_BY_ID, NEW_MODELS } from "./catalog";
import { BOOT, eachSlice, repriceModel } from "./generator";

/**
 * Mock of the 0.29.0 price commands (docs/design/PRICES.md). Two models came out yesterday and aren't in the price
 * table: one estimated from its previous version, one private with no price at all. Typing a price for either reprices
 * its mock usage. Synthetic data only; kept until a reload.
 */
const manual = new Map<string, ManualPrice>();
const original = new Map(Object.keys(NEW_MODELS).map((id) => [id, MODEL_BY_ID[id].price]));
let updatedMs = BOOT - 5 * HOUR;
let lastAttemptMs = BOOT - 2 * HOUR;

/** `priceSource` / `priceFrom` of a model. */
export function priceFields(model: string): Priced {
  if (manual.has(model)) return { priceSource: "manual" };
  const from = NEW_MODELS[model];
  return from === undefined ? { priceSource: "listed" } : from ? { priceSource: "estimated", priceFrom: from } : { priceSource: "none" };
}

/** Adds one slice's part to the `estimatedCostUsd` / `unpricedRequests` of a sum. */
export function addPriced(a: Priced, model: string, costUsd: number, requests: number) {
  const s = priceFields(model).priceSource;
  if (s === "estimated") a.estimatedCostUsd = (a.estimatedCostUsd ?? 0) + costUsd;
  else if (s === "none") a.unpricedRequests = (a.unpricedRequests ?? 0) + requests;
}
/** Whole requests, like the backend. */
export const roundPriced = (a: Priced): Priced => ({ ...a, ...(a.unpricedRequests ? { unpricedRequests: Math.ceil(a.unpricedRequests) } : null) });

export function mockPriceStatus(online: boolean): PriceStatus {
  const seen = new Map<string, { harness: Harness; requests: number; first: number }>();
  eachSlice(BOOT - 72 * HOUR, Date.now(), Date.now(), (s, sl, k, a) => {
    if (!(sl.model in NEW_MODELS) || manual.has(sl.model)) return;
    const x = seen.get(sl.model);
    if (!x) seen.set(sl.model, { harness: s.harness, requests: sl.requests * k, first: a });
    else {
      x.requests += sl.requests * k;
      x.first = Math.min(x.first, a);
    }
  });
  return {
    updatedMs,
    source: "models_dev",
    lastAttemptMs,
    lastError: online ? undefined : "disabled",
    unlisted: [...seen].map(([model, x]) => ({ harness: x.harness, model, requests: Math.ceil(x.requests), firstSeenMs: x.first, priceSource: NEW_MODELS[model] ? "estimated" : "none", priceFrom: NEW_MODELS[model] ?? undefined })),
    manual: [...manual.values()],
  };
}

export function mockRefreshPrices(online: boolean): PriceStatus {
  if (online) updatedMs = lastAttemptMs = Date.now();
  return mockPriceStatus(online);
}

export function mockSetManualPrice(model: string, harness: Harness | null, price: ManualPriceInput | null) {
  if (price) manual.set(model, { ...price, model, harness: harness ?? undefined, setMs: Date.now() });
  else manual.delete(model);
  if (MODEL_BY_ID[model]) {
    if (!original.has(model)) original.set(model, MODEL_BY_ID[model].price);
    repriceModel(model, price ? { input: price.inputPerM, output: price.outputPerM, cacheRead: price.cacheReadPerM ?? 0, cacheWrite: price.cacheWritePerM ?? 0 } : original.get(model)!);
  }
}
