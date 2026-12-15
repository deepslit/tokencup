import { createHash, createPublicKey, verify } from "node:crypto";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { isAbsolute, join, relative, sep } from "node:path";

export const config = "apps/desktop/src-tauri/tauri.conf.json";
export const logs = ["CHANGELOG.md", "CHANGELOG.zh-CN.md"];
const read = (root, name) => readFileSync(join(root, name), "utf8");
export function requireValid(ok, message) {
  if (!ok) throw new Error(message);
}

// Resolve the destination parent before calling this, so a directory symlink
// cannot turn an external path into a tracked private key.
export function checkKeyPaths(root, dest, exists, ignored) {
  for (const path of [dest, dest + ".pub"]) {
    requireValid(!exists(path), "Refusing to overwrite a key");
    const rel = relative(root, path);
    if (!isAbsolute(rel) && !rel.startsWith(".." + sep)) {
      requireValid(ignored(rel), "Use an output path outside the repository or a git-ignored path");
    }
  }
}

function manifests(root, dir, file) {
  return readdirSync(join(root, dir)).map(name => dir + "/" + name + "/" + file)
    .filter(path => existsSync(join(root, path)));
}

export function files(root) {
  const json = ["package.json", config, ...["apps", "packages"].flatMap(dir => manifests(root, dir, "package.json"))];
  const crates = ["apps/desktop/src-tauri/Cargo.toml", "crates/store/paths/Cargo.toml", ...manifests(root, "crates", "Cargo.toml")];
  return { json, crates };
}

function parts(version) {
  requireValid(/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version), "Expected x.y.z");
  return version.split(".").map(BigInt);
}

// Negative when a is lower than b. Throws unless both are x.y.z.
export function compareVersions(a, b) {
  const other = parts(b);
  return Number(parts(a).map((n, i) => n - other[i]).find(n => n !== 0n) ?? 0n);
}

// Validate every input before changing any file. Preserve formatting and third-party lock entries.
export function versions(root, next) {
  const { json, crates } = files(root);
  const cargo = read(root, "Cargo.toml");
  const field = /(\[workspace\.package\]\s+version = ")([^"]+)"/;
  const current = cargo.match(field)?.[2];
  const version = next ?? current;
  requireValid(compareVersions(version, current) > 0 || next === undefined, "Version must increase");
  const changes = new Map([["Cargo.toml", cargo.replace(field, (_, prefix) => prefix + version + '"')]]);
  for (const file of json) {
    const text = read(root, file);
    requireValid(JSON.parse(text).version === current, "Version mismatch in " + file);
    const updated = text.replace(/("version"\s*:\s*")[^"]+"/, (_, prefix) => prefix + version + '"');
    requireValid(JSON.parse(updated).version === version, "Invalid version field in " + file);
    changes.set(file, updated);
  }
  const names = new Set(crates.map(file => {
    const text = read(root, file);
    requireValid(/^version\.workspace = true\s*$/m.test(text), "Expected workspace version in " + file);
    return text.match(/^name = "([^"]+)"/m)?.[1];
  }));
  const lock = read(root, "Cargo.lock").split("[[package]]").map(entry => {
    const name = entry.match(/^name = "([^"]+)"/m)?.[1];
    if (/^source = /m.test(entry) || !names.delete(name)) return entry;
    requireValid(entry.match(/^version = "([^"]+)"/m)?.[1] === current, "Cargo.lock mismatch for " + name);
    return entry.replace(/^version = "[^"]+"/m, 'version = "' + version + '"');
  }).join("[[package]]");
  requireValid(names.size === 0, "Missing workspace crate in Cargo.lock");
  changes.set("Cargo.lock", lock);
  if (next !== undefined) for (const [file, text] of changes) writeFileSync(join(root, file), text);
  return version;
}

export function check(root, tag) {
  const version = versions(root);
  requireValid(tag === undefined || tag === "v" + version, "Tag does not match workspace version");
  const [en, zh] = logs.map(file => {
    const sections = read(root, file).split(/^## /m).slice(1)
      .filter(section => section.startsWith(version + " - "));
    const body = sections[0]?.split(/\r?\n/);
    requireValid(sections.length === 1 && / - \d{4}-\d\d-\d\d$/.test(body[0]) &&
      body.slice(1).join("").trim(), "Missing or invalid release section in " + file);
    return body.slice(1).join("\n").trim();
  });
  requireValid(Buffer.byteLength(en + zh) <= 20480, "Release notes exceed 20 KiB");
  return { version, notesByLanguage: { en, "zh-CN": zh } };
}

function lines(text) {
  return Buffer.from(text.trim(), "base64").toString("utf8").trimEnd().split(/\r?\n/);
}

export function publicKey(text) {
  const raw = Buffer.from(lines(text)[1] ?? "", "base64");
  requireValid(raw.length === 42 && raw.toString("ascii", 0, 2) === "Ed", "Invalid updater public key");
  return raw;
}

// Minisign signs the file (ED uses BLAKE2b-512) and separately authenticates
// the raw signature concatenated with the trusted comment.
export function verifyArtifact(pubkey, signature, bytes, version) {
  const raw = publicKey(pubkey);
  const [, packet, trusted, global] = lines(signature);
  const sig = Buffer.from(packet ?? "", "base64");
  const mode = sig.toString("ascii", 0, 2);
  requireValid(sig.length === 74 && ["Ed", "ED"].includes(mode) &&
    sig.subarray(2, 10).equals(raw.subarray(2, 10)) && trusted?.startsWith("trusted comment: ") && global,
    "Invalid signature or wrong signing key");
  const key = createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), raw.subarray(10)]),
    format: "der", type: "spki" });
  const comment = trusted.slice("trusted comment: ".length);
  const data = mode === "ED" ? createHash("blake2b512").update(bytes).digest() : bytes;
  requireValid(verify(null, data, key, sig.subarray(10)) &&
    verify(null, Buffer.concat([sig.subarray(10), Buffer.from(comment)]), key, Buffer.from(global, "base64")),
    "Installer signature verification failed");
  requireValid(comment.split("\t").find(s => s.startsWith("version:")) === "version:" + version,
    "Installer signed for another version");
}

export const repo = "deepslit/tokencup";
export const githubDownload = (version, name) =>
  "https://github.com/" + repo + "/releases/download/v" + version + "/" + encodeURIComponent(name);

// What each platform ships, with stable file names: the site, the mirror and installed copies depend
// on them. `updater` is the file the app installs (signed, named in latest.json under every key), `extra`
// are the other downloads. Keys are those of Tauri's updater: old Windows clients look up
// windows-x86_64-nsis and then windows-x86_64, so the Windows entry must stay exactly as it was.
export function layout(version) {
  return {
    windows: { keys: ["windows-x86_64"], updater: "Tokencup_" + version + "_x64-setup.exe", extra: [] },
    // One universal build for Apple silicon and Intel.
    macos: { keys: ["darwin-aarch64", "darwin-x86_64"], updater: "Tokencup_" + version + "_universal.app.tar.gz",
      extra: ["Tokencup_" + version + "_universal.dmg"] },
    // Only the AppImage installs updates by itself. The deb is offered on the download page.
    linux: { keys: ["linux-x86_64"], updater: "Tokencup_" + version + "_amd64.AppImage",
      extra: ["Tokencup_" + version + "_amd64.deb"] },
  };
}
export const platformNames = Object.keys(layout("0.0.0"));

// Where Tauri leaves each release file, relative to target/<triple>/release/bundle, and the name it gets
// in the release. Tauri's own names differ between platforms (the macOS update has no version in it).
export function bundleSources(platform, version) {
  const plan = layout(version)[platform];
  requireValid(plan, "Unknown platform " + platform);
  const escaped = text => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const exact = name => new RegExp("^" + escaped(name) + "$");
  const versioned = suffix => new RegExp("^Tokencup_" + escaped(version) + "_[^/\\\\]+\\." + suffix + "$");
  return {
    windows: [{ dir: "nsis", pick: exact(plan.updater), to: plan.updater, signed: true }],
    macos: [{ dir: "macos", pick: exact("Tokencup.app.tar.gz"), to: plan.updater, signed: true },
      { dir: "dmg", pick: versioned("dmg"), to: plan.extra[0] }],
    linux: [{ dir: "appimage", pick: versioned("AppImage"), to: plan.updater, signed: true },
      { dir: "deb", pick: versioned("deb"), to: plan.extra[0] }],
  }[platform];
}

export function sha256sums(files) {
  return Array.from(files, ([name, data]) => createHash("sha256").update(data).digest("hex") + "  " + name + "\n").join("");
}

/**
 * Checks the files of one release and adds latest.json and SHA256SUMS. `read(name)` returns the bytes of a
 * file or undefined. `require` names the platforms that must be there; Windows always is, and the others are
 * taken when their updater file is present. Every updater signature is verified, for this version.
 */
export function assemble(release, read, pubkey, { require = platformNames } = {}) {
  const plan = layout(release.version);
  const output = new Map();
  const platforms = {};
  for (const [platform, entry] of Object.entries(plan)) {
    const wanted = platform === "windows" || require.includes(platform);
    if (!wanted && read(entry.updater) === undefined) continue;
    for (const name of [entry.updater, entry.updater + ".sig", ...entry.extra]) {
      const data = read(name);
      requireValid(data?.length, "Missing release file " + name);
      output.set(name, data);
    }
    const signature = output.get(entry.updater + ".sig").toString("utf8");
    verifyArtifact(pubkey, signature, output.get(entry.updater), release.version);
    for (const key of entry.keys) platforms[key] = { url: githubDownload(release.version, entry.updater), signature: signature.trim() };
  }
  const manifest = { ...release, notes: release.notesByLanguage.en, pub_date: new Date().toISOString(), platforms };
  output.set("latest.json", JSON.stringify(manifest, null, 2) + "\n");
  output.set("SHA256SUMS", sha256sums(output));
  return output;
}

// The text of the GitHub release: notes in both languages, each followed by the downloads.
export function releaseBody(manifest) {
  const { version, platforms } = manifest;
  const plan = layout(version);
  const has = name => plan[name].keys.every(key => platforms[key]);
  const docs = "https://github.com/" + repo + "/blob/main/docs/";
  const list = lines => Object.keys(plan).filter(has).map(name => "- " + lines[name]).join("\n");
  const en = {
    windows: "**Windows 10 / 11 (x64):** `" + plan.windows.updater + "`",
    macos: "**macOS (Apple silicon and Intel), preview:** `" + plan.macos.extra[0] + "`. Not notarized by Apple: "
      + "the first open needs **Open Anyway** in System Settings → Privacy & Security ([how](" + docs + "INSTALL-macOS.md)).",
    linux: "**Linux (x86_64), preview:** `" + plan.linux.updater + "` (updates itself, needs `libfuse2`) or `"
      + plan.linux.extra[0] + "` ([how](" + docs + "INSTALL-linux.md)).",
  };
  const zh = {
    windows: "**Windows 10 / 11（x64）：** `" + plan.windows.updater + "`",
    macos: "**macOS（Apple 芯片和 Intel），预览版：** `" + plan.macos.extra[0] + "`。没有经过 Apple 公证，"
      + "第一次打开要在“系统设置 → 隐私与安全性”里点“仍要打开”（[说明](" + docs + "INSTALL-macOS.md)）。",
    linux: "**Linux（x86_64），预览版：** `" + plan.linux.updater + "`（能自动更新，需要 `libfuse2`）或 `"
      + plan.linux.extra[0] + "`（[说明](" + docs + "INSTALL-linux.md)）。",
  };
  const notes = manifest.notesByLanguage;
  return notes.en + "\n\n### Downloads\n\n" + list(en)
    + "\n\n---\n\n" + notes["zh-CN"] + "\n\n### 下载\n\n" + list(zh) + "\n";
}
