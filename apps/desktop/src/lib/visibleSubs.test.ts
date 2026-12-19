/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import type { QuotaView, Subscription } from "@tokencup/contract";
import { accountTags, planLabel, rowsOfVisible, splitSubscriptions, subscriptionState, subscriptionTags, subscriptionViews, usageSubscriptions, visibleSubscriptions } from "./visibleSubs.ts";

test("an account-bound plan never displays a different login's quota, even after billing edits", () => {
  const own = { snapshot: { harness: "codex", accountKey: "merged" }, aliases: ["codex:one"] } as QuotaView;
  const other = { snapshot: { harness: "codex", accountKey: "two" } } as QuotaView;
  const key = { snapshot: { harness: "codex", accountKey: "three", providerId: "fixture" } } as QuotaView;
  const plan = { id: "codex:one", harnesses: ["codex"], billingSource: "manual" } as Subscription;
  assert.deepEqual(subscriptionViews([other, key], plan), []);
  assert.deepEqual(subscriptionViews([other, key, own], plan), [own]);
  assert.deepEqual(subscriptionViews([other, key], { ...plan, id: "local" }), [other]);
  assert.equal(subscriptionViews([other], undefined), undefined);
  assert.deepEqual(subscriptionViews([other], null), []);
});

test("same-label choices, payback and destructive actions can distinguish aliases without showing keys", () => {
  const group = [{ id: "codex:b", label: "Pro" }, { id: "codex:a", label: "PRO" }, { id: "local", label: "Unique" }];
  const account = (letter: string) => "Account " + letter;
  const tags = subscriptionTags(group, [], {}, account);
  assert.deepEqual(group.map((s) => planLabel(s, tags)), ["Account B · Pro", "Account A · PRO", "Unique"]);
  const alias = { snapshot: { harness: "codex", accountKey: "merged" }, aliases: ["codex:b"] };
  const names = subscriptionTags([...group].reverse(), [alias], { "codex:merged": "Work", "codex:a": "Home" }, account);
  assert.deepEqual(group.map((s) => planLabel(s, names)), ["Work · Pro", "Home · PRO", "Unique"]);
  assert.deepEqual(subscriptionTags(group, [alias], { "codex:a": "Work", "codex:b": "Work" }, account), tags);
  assert.equal(accountTags(["codex:a", "codex:a"], [], {}, account).size, 0);
  const many = Array.from({ length: 27 }, (_, i) => String(i).padStart(2, "0"));
  assert.equal(accountTags(many, [], {}, account).get("26"), "Account AA");
});

const subs = [{ id: "claude:acct-a" }, { id: "sub-manual" }, { id: "codex:acct-b" }];
const ids = (xs: { id: string }[]) => xs.map((x) => x.id);

test("the widget leaves hidden subscriptions out, order kept", () => {
  assert.deepEqual(ids(visibleSubscriptions(subs, { hidden: ["claude:acct-a"] })), ["sub-manual", "codex:acct-b"]);
  assert.equal(subscriptionState("claude:acct-a", { hidden: ["claude:acct-a"] }), "hidden");
  assert.equal(subscriptionState("sub-manual", { hidden: ["claude:acct-a"] }), "shown");
});

test("nothing hidden (or settings not loaded): all of them", () => {
  assert.deepEqual(ids(visibleSubscriptions(subs, { hidden: [] })), ids(subs));
  assert.deepEqual(ids(visibleSubscriptions(subs, {})), ids(subs));
});

test("unhiding brings it back in its place", () => {
  const hidden = ["claude:acct-a", "codex:acct-b"];
  assert.deepEqual(ids(visibleSubscriptions(subs, { hidden })), ["sub-manual"]);
  const unhidden = hidden.filter((x) => x !== "claude:acct-a");
  assert.deepEqual(ids(visibleSubscriptions(subs, { hidden: unhidden })), ["claude:acct-a", "sub-manual"]);
});

test("hidden Claude history stays selectable even if it is the only subscription and its quota is gone", () => {
  const [claude] = subs;
  const ctx = { hidden: [claude.id] };
  assert.deepEqual(usageSubscriptions([claude], ctx), [{ sub: claude, state: "hidden" }]);
  assert.deepEqual(splitSubscriptions([claude], ctx), { shown: [], stale: [], hidden: [claude] });
  assert.deepEqual(visibleSubscriptions([claude], ctx), []);
  assert.deepEqual(usageSubscriptions(subs, ctx, "sub-manual").map(({ sub }) => sub.id), ids(subs));
});

test("hiding a stale account keeps its history available after clearing the selection", () => {
  const views = [{ snapshot: { harness: "claude", accountKey: "acct-a" }, stale: true }];
  assert.deepEqual(usageSubscriptions(subs, { views }, "claude:acct-a").map(({ sub }) => sub.id), ids(subs));
  assert.deepEqual(usageSubscriptions(subs, { views }, null).map(({ sub }) => sub.id), ["sub-manual", "codex:acct-b"]);
  const ctx = { views, hidden: ["claude:acct-a"] };
  assert.deepEqual(usageSubscriptions(subs, ctx, null)[0], { sub: subs[0], state: "hidden" });
  assert.deepEqual(visibleSubscriptions(subs, ctx), subs.slice(1));
});

test("a stale account's subscription: out of the filter, folded on 订阅回本; hidden wins over stale", () => {
  const views = [
    { snapshot: { harness: "claude", accountKey: "acct-a" }, stale: true },
    { snapshot: { harness: "codex", accountKey: "acct-b" }, stale: true },
  ];
  assert.equal(subscriptionState("claude:acct-a", { views }), "stale");
  const { shown, stale, hidden } = splitSubscriptions(subs, { views, hidden: ["codex:acct-b"] });
  assert.deepEqual(ids(shown), ["sub-manual"]);
  assert.deepEqual(ids(stale), ["claude:acct-a"]);
  assert.deepEqual(ids(hidden), ["codex:acct-b"]);
});

test("merged accounts: a subscription on an alias key follows its view", () => {
  // claude:acct-a was merged into the Kimi login's view
  const views = [{ snapshot: { harness: "kimi", accountKey: "login" }, aliases: ["claude:acct-a"] }];
  // only the alias key hidden: the view is not hidden, so neither is the subscription
  assert.equal(subscriptionState("claude:acct-a", { views, hidden: ["claude:acct-a"] }), "shown");
  // every key hidden: hidden
  assert.equal(subscriptionState("claude:acct-a", { views, hidden: ["claude:acct-a", "kimi:login"] }), "hidden");
  const ctx = { views, hidden: ["claude:acct-a", "kimi:login"] };
  assert.deepEqual(usageSubscriptions(subs, ctx)[0], { sub: subs[0], state: "hidden" });
  assert.deepEqual(splitSubscriptions(subs, ctx).hidden, [subs[0]]);
  assert.equal(subscriptionState("claude:acct-a", { views: [{ ...views[0], stale: true }] }), "stale");
});

test("totals use only the rows of the given subscriptions", () => {
  const rows = [
    { subscription: { id: "claude:acct-a" }, apiEquivalentUsd: 900 },
    { subscription: { id: "sub-manual" }, apiEquivalentUsd: 50 },
    { subscription: { id: "sub-manual" }, apiEquivalentUsd: 40 },
  ];
  const visible = visibleSubscriptions(subs, { hidden: ["claude:acct-a"] });
  assert.equal(rowsOfVisible(rows, visible).reduce((s, r) => s + r.apiEquivalentUsd, 0), 90);
});
