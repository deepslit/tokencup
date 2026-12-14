/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import type { WidgetSettings, WidgetSize } from "@tokencup/contract";
import { SIZE_MODULES, toggleModule, visibleModules } from "./modules.ts";

const base: WidgetSettings = {
  enabled: true, size: "regular", alwaysOnTop: true, clickThrough: false,
  hideOnFullscreen: false, opacity: 1, hiddenModules: [],
};
const sizes = Object.keys(SIZE_MODULES) as WidgetSize[];

test("each size keeps at least one module and leaves the other sizes alone", () => {
  for (const size of sizes) {
    const all = SIZE_MODULES[size];
    for (let mask = 0; mask < 1 << all.length; mask++) {
      const hidden = all.filter((_, i) => mask & (1 << i));
      const w = { ...base, hiddenModulesBySize: { compact: [], regular: [], expanded: [], [size]: hidden } };
      const on = visibleModules(w, size);
      assert.ok(on.length);
      for (const m of all) {
        const patch = toggleModule(w, size, m);
        if (on.length === 1 && on.includes(m)) {
          assert.equal(patch, null);
          continue;
        }
        const next = { ...w, ...patch };
        const shown = visibleModules(next, size);
        assert.deepEqual(shown, all.filter((id) => id === m ? !on.includes(m) : on.includes(id)));
        for (const other of sizes) if (size !== other) assert.deepEqual(visibleModules(next, other), SIZE_MODULES[other]);
        assert.deepEqual(next.hiddenModules, next.hiddenModulesBySize?.expanded);
      }
    }
  }
  assert.equal(toggleModule(base, "compact", "chart"), null);
});

test("old widget snapshots safely preserve the expanded preferences", () => {
  const w = { ...base, hiddenModules: ["speed"], hiddenModulesBySize: { compact: ["sessions"] } } as WidgetSettings;
  assert.deepEqual(visibleModules(w, "compact"), ["speed", "quota"]);
  assert.deepEqual(visibleModules(w, "regular"), SIZE_MODULES.regular);
  assert.ok(!visibleModules(w, "expanded").includes("speed"));
  assert.deepEqual(visibleModules({} as WidgetSettings, "expanded"), SIZE_MODULES.expanded);
});
