import { spawnSync } from "node:child_process";
import assert from "node:assert/strict";
import { test } from "node:test";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { assets, check, checkKeyPaths, files, logs, versions } from "./core.mjs";
import { buildEnvironment, scanPaths } from "./paths.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));
test("bump a copy of the workspace, preserving every external lock entry", t => {
  const dir = mkdtempSync(join(tmpdir(), "tokencup-version-test-"));
  t.after(() => rmSync(dir, { recursive: true }));
  const { json, crates } = files(root);
  for (const name of [...json, ...crates, "Cargo.toml", "Cargo.lock", ...logs, "scripts/release/index.mjs", "scripts/release/core.mjs", "scripts/release/paths.mjs", "scripts/release/mirror.mjs"]) {
    mkdirSync(dirname(join(dir, name)), { recursive: true });
    copyFileSync(join(root, name), join(dir, name));
  }
  const { version } = check(dir);
  const next = (Number(version.split(".")[0]) + 1) + ".0.0";
  const external = () => readFileSync(join(dir, "Cargo.lock"), "utf8").split("[[package]]").filter(p => /^source = /m.test(p));
  const before = external();
  for (const bad of ["0.0.0", version, "1.0", "01.1.1", next + "-rc.1"]) assert.throws(() => versions(dir, bad));
  const cli = (...args) => spawnSync(process.execPath, ["scripts/release/index.mjs", ...args],
    { cwd: dir, encoding: "utf8" });
  const rejected = cli("key", "--password", "dummy-argument");
  assert.equal(rejected.status, 1);
  assert.doesNotMatch(rejected.stdout + rejected.stderr, /dummy-argument/);
  assert.equal(cli("version", next).status, 0);
  assert.equal(cli("version", next).status, 1);
  assert.equal(versions(dir), next);
  assert.deepEqual(before, external());
  for (const file of logs) {
    assert.throws(() => check(dir));
    writeFileSync(join(dir, file), "## " + next + " - 2026-12-14\n\nTest notes.");
  }
  assert.throws(() => check(dir, "v" + version));
  assert.equal(cli("check", "--tag", "v" + next).status, 0);
  assert.equal(cli("check", "--tag", "v" + version).status, 1);
  assert.equal(check(dir, "v" + next).version, next);
  writeFileSync(join(dir, "package.json"), "{}");
  assert.throws(() => check(dir));
});

const paths = { repo: "X:\\Test App\\中文", cargo: "Y:/tool chain/cargo", home: "Z:\\Profiles\\TestUser" };

test("remaps keep encoded arguments and support spaces and Unicode in both compilers", () => {
  const original = "--cfg\x1ffeature=\"example arg\"";
  const env = buildEnvironment({ CARGO_ENCODED_RUSTFLAGS: original, CFLAGS: "/O2" }, paths);
  const flags = env.CARGO_ENCODED_RUSTFLAGS.split("\x1f");
  assert.deepEqual(flags.slice(0, 2), original.split("\x1f"));
  for (const [name, path] of Object.entries(paths)) {
    assert.ok(flags.includes("--remap-path-prefix=" + path + "=" + name));
    for (const key of ["CFLAGS", "CXXFLAGS"]) {
      assert.ok(env[key].includes('"/d1trimfile:' + path.replaceAll("\\", "/") + '/"'));
    }
  }
  assert.ok(env.CFLAGS.startsWith("/O2 "));
  assert.ok(buildEnvironment({ RUSTFLAGS: "-C opt-level=2" }, paths).CARGO_ENCODED_RUSTFLAGS.startsWith("-C\x1fopt-level=2\x1f"));
});

test("binary path gate covers either slash, mixed case, unaligned wide strings and the Windows code page", () => {
  for (const encoding of ["utf8", "utf16le"]) {
    for (const leaked of ["x:/tEST aPP\\中文", "Y:\\TOOL CHAIN/Cargo", "z:/profiles/testUSER", "Q:\\other/testuser\\src"]) {
      const bytes = Buffer.concat([Buffer.of(0x81), Buffer.from(leaked, encoding)]);
      assert.ok(scanPaths(bytes, paths, 936) > 0);
    }
  }
  const ansi = Buffer.concat([Buffer.of(0x81), Buffer.from("x:\\test app/"), Buffer.from("d6d0cec4", "hex")]);
  assert.equal(scanPaths(ansi, paths, 936), 1);
  assert.equal(scanPaths(ansi, paths, 65001), 0);
  assert.equal(scanPaths(Buffer.from("TestUser /notTestUser/ /testuser-data/ repo/src"), paths, 936), 0);
});

test("key path guards cover the private file and its public companion", () => {
  const repo = join(tmpdir(), "example-repo");
  const inside = join(repo, "test.key");
  const outside = join(tmpdir(), "example-repo-other", "test.key");
  const never = () => false;
  assert.throws(() => checkKeyPaths(repo, inside, never, never));
  assert.throws(() => checkKeyPaths(repo, outside, path => path === outside, never));
  assert.throws(() => checkKeyPaths(repo, outside, path => path === outside + ".pub", never));
  checkKeyPaths(repo, outside, never, never);
  checkKeyPaths(repo, inside, never, () => true);
});

test("verify both Minisign signatures and the signed version before making assets", () => {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const encode = data => Buffer.from(data).toString("base64");
  const packet = (mode, data) => encode(Buffer.concat([Buffer.from(mode + "12345678"), data]));
  const pub = encode("untrusted comment: test\n" + packet("Ed", publicKey.export({ format: "der", type: "spki" }).subarray(-32)));
  const bytes = Buffer.from("test only");
  const release = check(root);
  const comment = "timestamp:1\tfile:test\tversion:" + release.version;
  const sig = sign(null, createHash("blake2b512").update(bytes).digest(), privateKey);
  const global = sign(null, Buffer.concat([sig, Buffer.from(comment)]), privateKey);
  const text = "untrusted comment: test\n" + packet("ED", sig) + "\ntrusted comment: " + comment + "\n" + encode(global);
  const output = assets(release, "test.exe", bytes, encode(text), pub);
  const manifest = JSON.parse(output.get("latest.json"));
  assert.deepEqual(manifest.notesByLanguage, release.notesByLanguage);
  assert.equal(manifest.platforms["windows-x86_64"].signature, encode(text));
  assert.equal(output.get("SHA256SUMS").trim().split("\n").length, 3);
  assert.throws(() => assets(release, "test.exe", Buffer.from("changed"), encode(text), pub));
  assert.throws(() => assets(release, "test.exe", bytes, encode(text.replace("timestamp:1", "timestamp:2")), pub));
  assert.throws(() => assets({ ...release, version: "0.0.0" }, "test.exe", bytes, encode(text), pub));
});
