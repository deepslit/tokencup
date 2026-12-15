import assert from "node:assert/strict";
import { test } from "node:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { layout } from "./core.mjs";
import { folderSizes, update, urls } from "./site.mjs";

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
  const dir = mkdtempSync(join(tmpdir(), "tokencup-site-test-"));
  t.after(() => rmSync(dir, { recursive: true }));
  const names = ["Tokencup_1.2.3_x64-setup.exe", "Tokencup_1.2.3_universal.dmg", "Tokencup_1.2.3_amd64.AppImage", "Tokencup_1.2.3_amd64.deb"];
  names.forEach((name, i) => writeFileSync(join(dir, name), Buffer.alloc(10 + i)));
  const sizes = folderSizes(data, "1.2.3", dir);
  assert.deepEqual(Object.values(sizes), [10, 11, 12, 13]);
  const next = update(data, "v1.2.3", { date: "2026-12-20", sizes: { ...sizes, macos: 99 } });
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
  // A platform without a pattern stays hidden.
  assert.equal(urls(update({ ...data, platforms: { macos: null } }, "v1.2.3")).length, 0);
  assert.throws(() => folderSizes(data, "1.2.4", dir), /No Tokencup_1\.2\.4/);
});
