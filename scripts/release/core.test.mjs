import { spawnSync } from "node:child_process";
import assert from "node:assert/strict";
import { test } from "node:test";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { copyFileSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { assemble, bundleSources, check, checkKeyPaths, files, githubDownload, layout, logs, platformNames, releaseBody,
  verifyArtifact, versions } from "./core.mjs";
import { buildEnvironment, scanPaths } from "./paths.mjs";
import { makeTemp } from "../lib/temp.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));
test("bump a copy of the workspace, preserving every external lock entry", t => {
  const dir = makeTemp("tokencup-version-test-");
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

// A throwaway key that signs like Tauri: Minisign over BLAKE2b-512, with the version in the trusted comment.
function signer() {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const encode = data => Buffer.from(data).toString("base64");
  const packet = (mode, data) => encode(Buffer.concat([Buffer.from(mode + "12345678"), data]));
  const pub = encode("untrusted comment: test\n" + packet("Ed", publicKey.export({ format: "der", type: "spki" }).subarray(-32)));
  const text = (bytes, version, stamp = 1) => {
    const comment = "timestamp:" + stamp + "\tfile:test\tversion:" + version;
    const sig = sign(null, createHash("blake2b512").update(bytes).digest(), privateKey);
    const global = sign(null, Buffer.concat([sig, Buffer.from(comment)]), privateKey);
    return "untrusted comment: test\n" + packet("ED", sig) + "\ntrusted comment: " + comment + "\n" + encode(global);
  };
  return { pub, signature: (bytes, version, stamp) => encode(text(bytes, version, stamp)) };
}

// The files the three build jobs leave, signed for `version`.
function built(key, version, only = platformNames) {
  const files = new Map();
  for (const [platform, entry] of Object.entries(layout(version))) {
    if (!only.includes(platform)) continue;
    const bytes = Buffer.from(platform + " update " + version);
    files.set(entry.updater, bytes);
    files.set(entry.updater + ".sig", Buffer.from(key.signature(bytes, version)));
    for (const name of entry.extra) files.set(name, Buffer.from(name));
  }
  return files;
}

test("verify both Minisign signatures and the signed version of every platform", () => {
  const key = signer();
  const release = check(root);
  const files = built(key, release.version);
  const output = assemble(release, name => files.get(name), key.pub);
  const manifest = JSON.parse(output.get("latest.json"));
  assert.deepEqual(manifest.notesByLanguage, release.notesByLanguage);
  assert.deepEqual(Object.keys(manifest.platforms).sort(), ["darwin-aarch64", "darwin-x86_64", "linux-x86_64", "windows-x86_64"]);
  const plan = layout(release.version);
  for (const entry of Object.values(plan)) {
    for (const key of entry.keys) {
      assert.equal(manifest.platforms[key].url, githubDownload(release.version, entry.updater));
      assert.equal(manifest.platforms[key].signature, files.get(entry.updater + ".sig").toString());
    }
  }
  // SHA256SUMS covers every file, latest.json included.
  const sums = output.get("SHA256SUMS").trim().split("\n");
  assert.equal(sums.length, files.size + 1);
  assert.deepEqual(sums.map(line => line.split("  ")[1]).sort(), [...files.keys(), "latest.json"].sort());
  for (const [platform, entry] of Object.entries(plan)) {
    const changed = new Map(files).set(entry.updater, Buffer.from("changed"));
    assert.throws(() => assemble(release, name => changed.get(name), key.pub), /verification failed/, platform);
    const restamped = new Map(files).set(entry.updater + ".sig",
      Buffer.from(Buffer.from(files.get(entry.updater + ".sig").toString(), "base64").toString().replace("timestamp:1", "timestamp:2")).toString("base64"));
    assert.throws(() => assemble(release, name => restamped.get(name), key.pub), platform);
    const other = new Map(files).set(entry.updater + ".sig", Buffer.from(key.signature(files.get(entry.updater), "0.0.1")));
    assert.throws(() => assemble(release, name => other.get(name), key.pub), /another version/, platform);
    for (const name of [entry.updater, entry.updater + ".sig", ...entry.extra]) {
      const missing = new Map(files);
      missing.delete(name);
      assert.throws(() => assemble(release, file => missing.get(file), key.pub), /Missing release file/, name);
    }
  }
  assert.throws(() => assemble(release, name => files.get(name), signer().pub), /verification failed/);
  assert.throws(() => assemble({ ...release, version: "0.0.0" }, name => files.get(name), key.pub));
  // A partial set (a local Windows build) still needs Windows, and takes the other platforms whole or not at all.
  const windows = built(key, release.version, ["windows"]);
  assert.deepEqual(Object.keys(JSON.parse(assemble(release, name => windows.get(name), key.pub, { require: [] })
    .get("latest.json")).platforms), ["windows-x86_64"]);
  const noWindows = built(key, release.version, ["macos", "linux"]);
  assert.throws(() => assemble(release, name => noWindows.get(name), key.pub, { require: [] }), /Missing release file/);
  assert.throws(() => assemble(release, name => windows.get(name), key.pub), /Missing release file/);
});

test("old 0.1.x Windows clients find exactly the entry they always had", () => {
  const key = signer();
  const release = check(root);
  const files = built(key, release.version);
  const before = JSON.parse(assemble(release, name => built(key, release.version, ["windows"]).get(name) ?? undefined,
    key.pub, { require: [] }).get("latest.json"));
  const after = JSON.parse(assemble(release, name => files.get(name), key.pub).get("latest.json"));
  // Every released version uses tauri-plugin-updater 2.14.1. An installed copy (NSIS) asks for
  // `windows-x86_64-nsis`, then `windows-x86_64`; any other copy is pinned to `windows-x86_64`.
  const lookup = (manifest, keys) => manifest.platforms[keys.find(key => manifest.platforms[key])];
  for (const keys of [["windows-x86_64-nsis", "windows-x86_64"], ["windows-x86_64"]]) {
    assert.deepEqual(lookup(after, keys), before.platforms["windows-x86_64"]);
  }
  assert.ok(Object.keys(after.platforms).every(key => key === "windows-x86_64" || !key.startsWith("windows-")));
  const entry = after.platforms["windows-x86_64"];
  const name = layout(release.version).windows.updater;
  assert.equal(name, "Tokencup_" + release.version + "_x64-setup.exe");
  assert.equal(entry.url, "https://github.com/deepslit/tokencup/releases/download/v" + release.version + "/" + name);
  assert.deepEqual(Object.keys(entry), ["url", "signature"]);
  verifyArtifact(key.pub, entry.signature, files.get(name), release.version);
  // The fields the old client reads besides its platform are unchanged.
  const { pub_date: _a, platforms: _b, ...top } = after;
  const { pub_date: _c, platforms: _d, ...old } = before;
  assert.deepEqual(top, old);
  assert.deepEqual(Object.keys(after), ["version", "notesByLanguage", "notes", "pub_date", "platforms"]);
});

test("release files are picked from Tauri's bundle folders and renamed to stable names", () => {
  const pick = (platform, names) => bundleSources(platform, "1.2.3").map(({ dir, pick, to, signed }) =>
    [dir, names.filter(name => pick.test(name)), to, !!signed]);
  const tauri = ["Tokencup_1.2.3_x64-setup.exe", "Tokencup.app.tar.gz", "Tokencup_1.2.3_universal.dmg", "Tokencup_1.2.2_universal.dmg",
    "Tokencup_1.2.3_amd64.AppImage", "Tokencup_1.2.3_amd64.deb", "Tokencup_1.2.3_amd64.deb.sig", "Tokencup.app", "rw.123.Tokencup_1.2.3_universal.dmg.tmp"];
  assert.deepEqual(pick("windows", tauri), [["nsis", ["Tokencup_1.2.3_x64-setup.exe"], "Tokencup_1.2.3_x64-setup.exe", true]]);
  assert.deepEqual(pick("macos", tauri), [["macos", ["Tokencup.app.tar.gz"], "Tokencup_1.2.3_universal.app.tar.gz", true],
    ["dmg", ["Tokencup_1.2.3_universal.dmg"], "Tokencup_1.2.3_universal.dmg", false]]);
  assert.deepEqual(pick("linux", tauri), [["appimage", ["Tokencup_1.2.3_amd64.AppImage"], "Tokencup_1.2.3_amd64.AppImage", true],
    ["deb", ["Tokencup_1.2.3_amd64.deb"], "Tokencup_1.2.3_amd64.deb", false]]);
  assert.throws(() => bundleSources("android", "1.2.3"));
});

test("the GitHub release text lists every download and marks macOS and Linux as previews", () => {
  const key = signer();
  const release = { version: "1.2.3", notesByLanguage: { en: "English notes", "zh-CN": "中文说明" } };
  const all = JSON.parse(assemble(release, name => built(key, "1.2.3").get(name), key.pub).get("latest.json"));
  const body = releaseBody(all);
  for (const name of ["Tokencup_1.2.3_x64-setup.exe", "Tokencup_1.2.3_universal.dmg", "Tokencup_1.2.3_amd64.AppImage", "Tokencup_1.2.3_amd64.deb"]) {
    assert.equal(body.split(name).length, 3, name);
  }
  assert.match(body, /^English notes\n/);
  assert.match(body, /macOS \(Apple silicon and Intel\), preview/);
  assert.match(body, /Linux \(x86_64\), preview/);
  assert.match(body, /macOS（Apple 芯片和 Intel），预览版/);
  assert.match(body, /Linux（x86_64），预览版/);
  assert.ok(body.indexOf("English notes") < body.indexOf("中文说明"));
  const windows = JSON.parse(assemble(release, name => built(key, "1.2.3", ["windows"]).get(name), key.pub, { require: [] }).get("latest.json"));
  assert.doesNotMatch(releaseBody(windows), /preview|预览版/);
});
