import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { makeTemp } from "../../scripts/lib/temp.mjs";
import { classify, isLight } from "./ci-scope.mjs";

test("only known non-application paths can use lightweight CI", () => {
  const light = ["site/release.json", "docs/design/UPDATES.md", "scripts/release/mirror.mjs",
    "scripts/release/site.test.mjs", "README.zh-CN.md", "CHANGELOG.md", "CONTRIBUTING.md"];
  assert.ok(isLight(light));
  assert.ok(!isLight([]));
  for (const path of ["apps/desktop/package.json", "crates/store/src/lib.rs", "packages/contract/a.ts",
    "fixtures/log", "scripts/ci/smoke.mjs", "scripts/lib/temp.mjs", "Cargo.lock", "pnpm-lock.yaml",
    ".github/workflows/ci.yml", ".github/scripts/ci-scope.mjs", "site-old/a", "unknown"]) {
    assert.ok(!isLight([...light, path]), path);
  }
  assert.ok(!isLight([...Array(301).fill("docs/page.md"), "apps/file"]));
});

test("compare the whole push or PR merge and include the source of a rename", t => {
  const cwd = makeTemp("ci-scope-");
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const git = (...args) => execFileSync("git", ["-c", "user.name=Test", "-c", "user.email=test@example.org",
    "-c", "commit.gpgSign=false", ...args], { cwd, encoding: "utf8" }).trim();
  const commit = () => {
    git("add", "-A");
    git("commit", "-qm", "test");
    return git("rev-parse", "HEAD");
  };
  git("init", "-q", "-b", "main");
  writeFileSync(join(cwd, "README.md"), "one");
  const base = commit();
  writeFileSync(join(cwd, "Cargo.toml"), "app");
  const app = commit();
  git("checkout", "-qb", "docs");
  writeFileSync(join(cwd, "README.md"), "two");
  commit();
  git("checkout", "-q", "main");
  git("merge", "--no-ff", "-qm", "merge", "docs");
  assert.equal(classify("pull_request", app, cwd), true);
  assert.equal(classify("pull_request", base, cwd), false);
  assert.equal(classify("push", app, cwd), true);
  assert.equal(classify("push", base, cwd), false);
  const before = git("rev-parse", "HEAD");
  mkdirSync(join(cwd, "docs"));
  renameSync(join(cwd, "Cargo.toml"), join(cwd, "docs", "example.md"));
  commit();
  assert.equal(classify("push", before, cwd), false);
  assert.equal(classify("push", "0".repeat(40), cwd), false);
  assert.equal(classify("push", "", cwd), false);
  assert.equal(classify("unknown", app, cwd), false);
});
