import assert from "node:assert/strict";
import { test } from "node:test";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { layout } from "./core.mjs";
import { folderSizes, update, urls } from "./site.mjs";
import { makeTemp } from "../lib/temp.mjs";

const data = JSON.parse(readFileSync(fileURLToPath(new URL("../../site/release.json", import.meta.url)), "utf8"));

test("the site offers the files the release workflow makes", () => {
  const plan = layout("1.2.3");
  const next = update(data, "v1.2.3", { date: "2026-12-20" });
  assert.equal(next.platforms.windows.file, plan.windows.updater);
  assert.equal(next.platforms.macos.file, plan.macos.extra[0]);
  assert.equal(next.platforms.linux.file, plan.linux.updater);
  assert.deepEqual(next.platforms.linux.more.map(item => item.file), plan.linux.extra);
  assert.ok(!next.platforms.windows.preview && next.platforms.macos.preview && next.platforms.linux.preview);
});

test("a new version fills every file and size, and the check covers every file on both hosts", t => {
  const dir = makeTemp("tokencup-site-test-");
  t.after(() => rmSync(dir, { recursive: true }));
  const names = ["Tokencup_1.2.3_x64-setup.exe", "Tokencup_1.2.3_universal.dmg", "Tokencup_1.2.3_amd64.AppImage", "Tokencup_1.2.3_amd64.deb"];
  names.forEach((name, i) => writeFileSync(join(dir, name), Buffer.alloc(10 + i)));
  const sizes = folderSizes(data, "1.2.3", dir);
  assert.deepEqual(Object.values(sizes), [10, 11, 12, 13]);
  // This case exercises a full mirror, independent of the live release's capacity.
  const full = structuredClone(data);
  for (const entry of Object.values(full.platforms)) {
    for (const file of [entry, ...(entry.more ?? [])]) delete file.gitee;
  }
  const next = update(full, "v1.2.3", { date: "2026-12-20", sizes: { ...sizes, macos: 99 } });
  assert.equal(next.platforms.windows.size, 10);
  assert.equal(next.platforms.macos.size, 99);
  assert.equal(next.platforms.linux.more[0].size, 13);
  const list = urls(next);
  assert.equal(list.length, 8);
  for (const name of names) {
    for (const host of ["https://github.com/", "https://gitee.com/"]) {
      assert.ok(list.some(item => item.url === host + "deepslit/tokencup/releases/download/v1.2.3/" + name), host + name);
    }
  }
  // A file that stayed on GitHub is checked there only, and keeps that mark in the next version.
  next.platforms.linux.gitee = false;
  const later = update(next, "v1.2.4", { date: "2026-12-21" });
  assert.equal(later.platforms.linux.gitee, false);
  assert.equal(later.platforms.linux.size, undefined);
  assert.equal(urls(later).filter(item => item.name === "linux").length, 1);
  assert.equal(urls(later).length, 7);
  later.platforms.macos.gitee = false;
  later.platforms.linux.more[0].gitee = false;
  const partial = update(later, "v1.2.5");
  assert.deepEqual(urls(partial).filter(item => item.host === "gitee").map(item => item.name), ["windows"]);
  assert.deepEqual(urls(partial).filter(item => item.host === "github").map(item => item.name),
    ["windows", "macos", "linux", "linux deb"]);
  partial.platforms.windows.gitee = false;
  assert.equal(urls(partial).length, 4);
  assert.ok(urls(partial).every(item => item.host === "github"));
  // A platform without a pattern stays hidden.
  assert.equal(urls(update({ ...data, platforms: { macos: null } }, "v1.2.3")).length, 0);
  assert.throws(() => folderSizes(data, "1.2.4", dir), /No Tokencup_1\.2\.4/);
});
