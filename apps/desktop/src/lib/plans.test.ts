/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import type { AppSettings, Subscription } from "@tokencup/contract";
import { fromDateInput, parseMonthlyUsd, planPatch, removePlan, subscriptionsChanged, toDateInput } from "./plans.ts";

test("monthly USD accepts explicit zero, rejects blank, negative and non-decimal values", () => {
  for (const text of ["", " ", "-1", "1e3", "Infinity", "12m", "9".repeat(400), "0x11", "."]) {
    assert.equal(parseMonthlyUsd(text), null);
  }
  assert.equal(parseMonthlyUsd("0"), 0);
  assert.equal(parseMonthlyUsd(" 14.90 "), 14.9);
  assert.equal(parseMonthlyUsd(".5"), 0.5);
});

test("subscription dates round-trip as local calendar dates even during partial year edits", () => {
  for (const value of ["2024-02-29", "2026-11-01", "0008-01-20", "2026-03-08"]) {
    assert.equal(toDateInput(fromDateInput(value)), value);
  }
  for (const bad of ["2025-02-29", "2026-06-31", "", "0000-00-00", "2026-01-3", "2025-13-01"]) {
    assert.equal(fromDateInput(bad), null);
  }
});

test("changing the billing day does not let a deleted auto-added subscription return", () => {
  const detected: Subscription = { id: "codex:example", label: "Example", harnesses: ["codex"], modelPrefixes: [],
    sinceMs: null, billingDay: 1, billingSource: "detected", monthlyUsd: 20 };
  const manual = { ...detected, ...planPatch(detected, { billingDay: 19 }) };
  assert.equal(manual.billingSource, "manual");
  assert.deepEqual(planPatch(detected, { monthlyUsd: 10 }), { monthlyUsd: 10 });
  const local = { ...manual, id: "local" };
  const s = { subscriptions: [manual, local], dismissedPlans: ["claude:prior"] } as AppSettings;
  const removed = removePlan(s, manual.id);
  assert.deepEqual(removed, { subscriptions: [local], dismissedPlans: ["claude:prior", manual.id] });
  assert.deepEqual(removePlan(s, local.id), { subscriptions: [manual] });
  assert.equal(subscriptionsChanged(s, { ...s, dismissedPlans: [] }), true);
});
