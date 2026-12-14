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

export function assets(release, filename, bytes, signature, pubkey) {
  verifyArtifact(pubkey, signature, bytes, release.version);
  const url = "https://github.com/deepslit/tokencup/releases/download/v" + release.version + "/" + encodeURIComponent(filename);
  const manifest = { ...release, notes: release.notesByLanguage.en, pub_date: new Date().toISOString(),
    platforms: { "windows-x86_64": { url, signature: signature.trim() } } };
  const output = new Map([[filename, bytes], [filename + ".sig", signature], ["latest.json", JSON.stringify(manifest, null, 2) + "\n"]]);
  output.set("SHA256SUMS", Array.from(output, ([name, data]) =>
    createHash("sha256").update(data).digest("hex") + "  " + name + "\n").join(""));
  return output;
}
