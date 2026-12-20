import { createHash } from "node:crypto";
import { isDeepStrictEqual } from "node:util";
import { readFileSync } from "node:fs";
import { request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { join } from "node:path";
import { compareVersions, githubDownload, layout, repo, requireValid, verifyArtifact } from "./core.mjs";

const MB = 1024 * 1024;
// Gitee's limits for a free repository: files up to 100 MB, 1 GB for all release files together.
export const limits = { file: 100 * MB, total: 1024 * MB, warn: 800 * MB };
export const hosts = { github: "https://github.com", githubApi: "https://api.github.com", gitee: "https://gitee.com" };
const sha256 = bytes => createHash("sha256").update(bytes).digest("hex");

async function bytes(response) {
  return Buffer.from(await response.arrayBuffer());
}

async function githubReleases(host, githubToken, suffix) {
  const url = host.githubApi + "/repos/" + repo + "/releases" + suffix;
  const response = await fetch(url, { signal: AbortSignal.timeout(60_000), redirect: "error",
    headers: githubToken ? { Authorization: "Bearer " + githubToken } : {} });
  requireValid(response.ok, "No published GitHub release found (HTTP " + response.status + ")");
  return response.json();
}

// Only files GitHub shows to everybody are mirrored. Drafts are invisible here.
async function published(tag, host, githubToken) {
  const release = await githubReleases(host, githubToken, tag ? "/tags/" + tag : "/latest");
  requireValid(!release.draft && !release.prerelease && (!tag || release.tag_name === tag),
    "Only a published stable release can be mirrored");
  return async name => {
    const file = await fetch(host.github + "/" + repo + "/releases/download/" + release.tag_name + "/" + encodeURIComponent(name),
      { signal: AbortSignal.timeout(600_000) });
    requireValid(file.ok, "Could not download " + name + " from GitHub (HTTP " + file.status + ")");
    return bytes(file);
  };
}

// Returns the checked release files and manifest, or throws. Nothing is uploaded before this succeeds.
// A release holds Windows and, from 0.1.3 on, macOS and Linux; each platform with all of its files.
async function verified(read, tag, pubkey) {
  const manifestBytes = await read("latest.json");
  const manifest = JSON.parse(manifestBytes.toString("utf8"));
  const { version } = manifest;
  compareVersions(version, version);
  requireValid(!tag || tag === "v" + version, "latest.json is for another version");
  const keys = Object.keys(manifest.platforms ?? {});
  const shipped = Object.entries(layout(version)).filter(([, entry]) => entry.keys.some(key => keys.includes(key)))
    .map(([platform, entry]) => ({ platform, ...entry }));
  requireValid(shipped[0]?.platform === "windows" && shipped.every(entry => entry.keys.every(key => keys.includes(key)))
    && keys.length === shipped.reduce((sum, entry) => sum + entry.keys.length, 0), "Unexpected platforms in latest.json");
  const files = new Map();
  for (const entry of shipped) {
    for (const name of [entry.updater, entry.updater + ".sig", ...entry.extra]) files.set(name, await read(name));
  }
  files.set("latest.json", manifestBytes);
  const sums = (await read("SHA256SUMS")).toString("utf8").trim().split(/\r?\n/).sort();
  const expected = Array.from(files, ([file, data]) => sha256(data) + "  " + file).sort();
  requireValid(sums.join("\n") === expected.join("\n"), "SHA256SUMS does not match the release files");
  for (const entry of shipped) {
    entry.signature = files.get(entry.updater + ".sig").toString("utf8").trim();
    for (const key of entry.keys) {
      requireValid(manifest.platforms[key].signature === entry.signature, "latest.json has another signature");
      requireValid(manifest.platforms[key].url === githubDownload(version, entry.updater), "latest.json names another file");
    }
    verifyArtifact(pubkey, entry.signature, files.get(entry.updater), version);
  }
  return { version, manifest, files, shipped };
}

// The mirror's checks on a local folder of release files.
export function localFiles(dir, pubkey) {
  return verified(async name => readFileSync(join(dir, name)), undefined, pubkey);
}

// fetch gives up after 5 minutes without response headers, whatever its signal says, and an upload
// from a GitHub runner to Gitee can take longer. Uploads go through node:http(s) with their own limit.
function upload(url, form, headers, timeout) {
  return new Promise((resolve, reject) => {
    const boundary = "----tokencup" + createHash("sha256").update(String(Math.random())).digest("hex").slice(0, 24);
    const parts = [];
    for (const [key, value] of form) {
      const file = typeof value !== "string";
      parts.push(Buffer.from("--" + boundary + "\r\nContent-Disposition: form-data; name=\"" + key + "\""
        + (file ? "; filename=\"" + value.name + "\"\r\nContent-Type: application/octet-stream" : "") + "\r\n\r\n"));
      parts.push(file ? value.data : Buffer.from(value), Buffer.from("\r\n"));
    }
    parts.push(Buffer.from("--" + boundary + "--\r\n"));
    const body = Buffer.concat(parts);
    const send = url.startsWith("https:") ? httpsRequest : httpRequest;
    const request = send(url, { method: "POST", headers: { ...headers, "Content-Type": "multipart/form-data; boundary=" + boundary,
      "Content-Length": body.length } }, response => {
      const chunks = [];
      response.on("data", chunk => chunks.push(chunk));
      response.on("end", () => resolve({ ok: response.statusCode >= 200 && response.statusCode < 300, status: response.statusCode,
        text: Buffer.concat(chunks).toString("utf8") }));
      response.on("error", reject);
    });
    const timer = setTimeout(() => request.destroy(Object.assign(new Error("timeout"), { code: "TIMEOUT" })), timeout);
    request.on("close", () => clearTimeout(timer));
    request.on("error", error => reject(Object.assign(new Error("upload failed"), { cause: error })));
    request.end(body);
  });
}

function client(base, token) {
  const api = base + "/api/v5/repos/" + repo;
  // The token travels in a header, and in the form body of writes. Redirects
  // are refused so that it can't reach another host.
  return async (method, path, fields, { missing = false, timeout = 60_000 } = {}) => {
    let body;
    if (fields) {
      body = fields.file ? new Map() : new URLSearchParams();
      body.set("access_token", token);
      for (const [key, value] of Object.entries(fields)) body.set(key, value);
    }
    const label = "Gitee " + method + " " + path.split("?")[0];
    const headers = { Authorization: "Bearer " + token };
    let response, text;
    try {
      if (fields?.file) ({ text, ...response } = await upload(api + path, body, headers, timeout));
      else {
        response = await fetch(api + path, { method, body, redirect: "error", signal: AbortSignal.timeout(timeout), headers });
        text = await response.text();
      }
    } catch (error) {
      throw new Error(label + " failed: " + (error.cause?.code ?? error.name));
    }
    if (missing && response.status === 404) return null;
    let data = null;
    try {
      data = text ? JSON.parse(text) : null;
    } catch {
      requireValid(!response.ok, label + " returned no JSON");
    }
    if (!response.ok) {
      const reason = typeof data?.message === "string" ? ": " + data.message.replaceAll(token, "***").slice(0, 200) : "";
      throw new Error(label + " failed (HTTP " + response.status + ")" + reason);
    }
    return data;
  };
}

async function pages(api, path) {
  const all = [];
  for (let page = 1; ; page++) {
    const items = await api("GET", path + "?per_page=100&page=" + page);
    requireValid(Array.isArray(items), "Unexpected Gitee list");
    all.push(...items);
    if (items.length < 100) return all;
  }
}

async function contents(api, path) {
  // Gitee answers a missing file with 404 or an empty list.
  const file = await api("GET", "/contents/" + path + "?ref=master", undefined, { missing: true });
  if (!file || Array.isArray(file)) return null;
  requireValid(file.sha && file.encoding === "base64", "Unexpected Gitee file");
  return { sha: file.sha, text: Buffer.from(file.content, "base64").toString("utf8") };
}

async function write(api, path, text, message) {
  const current = await contents(api, path);
  if (current?.text === text) return;
  await api(current ? "PUT" : "POST", "/contents/" + path, {
    content: Buffer.from(text).toString("base64"), message, branch: "master", ...(current && { sha: current.sha }),
  });
}

export const readme = version => `# Tokencup

这里是 Tokencup 的下载镜像，给访问 GitHub 不方便的用户使用。安装包与 GitHub 上的完全相同。

- [下载最新版本 ${version}](https://gitee.com/${repo}/releases/tag/v${version})：Windows 10 / 11（x64）；macOS 和 Linux 是预览版
- Gitee 保留最近三个正式版本的安装包和更新包。[全部历史版本](https://github.com/${repo}/releases)可在 GitHub 下载。
- [源码、说明和问题反馈](https://github.com/${repo})

Download mirror for users who can't reach GitHub. The files are the same as on
[GitHub](https://github.com/${repo}), where the source code and issues are. macOS and Linux are previews.
Gitee keeps packages for the three latest stable versions. [All releases](https://github.com/${repo}/releases) remain on GitHub.
`;

const keepStable = 3;
const stableTag = /^v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/;

// Only the published GitHub history decides which versions may expire.
// A missing mirror, a draft or an out-of-order retry must not advance the cutoff.
async function pruneAttachments({ api, host, githubToken, inventory, feed, log }) {
  const current = "v" + feed.version;
  const stable = new Map();
  for (let page = 1; ; page++) {
    const list = await githubReleases(host, githubToken, "?per_page=100&page=" + page);
    requireValid(Array.isArray(list), "Unexpected GitHub release list");
    for (const item of list) {
      if (item.draft || item.prerelease || !stableTag.test(item.tag_name)) continue;
      requireValid(!stable.has(item.tag_name), "Duplicate GitHub release, refusing cleanup");
      stable.set(item.tag_name, item);
    }
    if (list.length < 100) break;
  }
  const tags = [...stable.keys()].sort((a, b) => compareVersions(b.slice(1), a.slice(1)));
  if (tags[0] !== current || tags.length <= keepStable) return 0;
  const expired = new Set(tags.slice(keepStable));
  const removals = [];
  for (const { release, attachments } of inventory) {
    const tag = release.tag_name;
    if (!expired.has(tag) || release.draft || release.prerelease || !attachments.length) continue;
    const names = new Set(Object.values(layout(tag.slice(1))).flatMap(item => [item.updater, ...item.extra]));
    const assets = stable.get(tag).assets;
    for (const file of attachments) {
      if (!names.has(file.name)) continue; // Never delete a user-supplied extra file.
      const asset = assets?.find(item => item.name === file.name);
      requireValid(Number.isSafeInteger(release.id) && release.id > 0 && Number.isSafeInteger(file.id) && file.id > 0
        && asset?.state === "uploaded" && asset.size > 0 && asset.size === Number(file.size)
        && /^sha256:[0-9a-f]{64}$/.test(asset.digest), "No verified GitHub copy of " + file.name);
      const url = host.gitee + "/" + repo + "/releases/download/" + tag + "/" + encodeURIComponent(file.name);
      const response = await fetch(url, { signal: AbortSignal.timeout(600_000) });
      requireValid(response.ok && "sha256:" + sha256(await bytes(response)) === asset.digest,
        "Keeping unverified Gitee attachment " + file.name);
      removals.push({ release, file });
    }
  }
  if (!removals.length) return 0;

  // Finish all network checks before the first DELETE. Both the public feed
  // and the branch must still point to the exact update we just verified.
  // This unauthenticated URL can redirect to Gitee's raw file host.
  const response = await fetch(host.gitee + "/" + repo + "/raw/master/latest.json",
    { signal: AbortSignal.timeout(60_000) });
  const saved = await contents(api, "latest.json");
  requireValid(response.ok && isDeepStrictEqual(await response.json(), feed)
    && saved && isDeepStrictEqual(JSON.parse(saved.text), feed), "Gitee feed changed or not yet public, refusing cleanup");
  let freed = 0;
  for (const { release, file } of removals) {
    await api("DELETE", "/releases/" + release.id + "/attach_files/" + file.id);
    freed += Number(file.size);
    log("Removed old Gitee attachment " + release.tag_name + "/" + file.name);
  }
  for (const id of new Set(removals.map(({ release }) => release.id))) {
    const remaining = await pages(api, "/releases/" + id + "/attach_files");
    requireValid(!remaining.some(item => removals.some(({ release, file }) =>
      release.id === id && item.id === file.id)), "Gitee still lists expired attachments, retry cleanup");
  }
  return freed;
}

/**
 * Copies one verified release to Gitee. Each step first looks at what is there, so an interrupted
 * run can be repeated. latest.json comes after the public downloads were checked: clients never see
 * a version whose installer is missing. A file Gitee can't hold (too large, or no room left) stays on
 * GitHub only, with a warning, and Gitee's latest.json names its GitHub address. A later run, after old
 * files were deleted there, copies it and switches the address.
 */
export async function mirror({ root, tag, local = false, pubkey, token, githubToken, host = hosts, log = console.log, limit = limits }) {
  requireValid(token?.trim(), "Set GITEE_TOKEN in the environment");
  requireValid(pubkey, "Configure the updater public key first");
  requireValid(!tag || /^v\d+\.\d+\.\d+$/.test(tag), "Expected a tag like v1.2.3");
  const read = local ? async name => readFileSync(join(root, "target/release-assets", name)) : await published(tag, host, githubToken);
  const { version, manifest, files, shipped } = await verified(read, tag, pubkey);
  const release = "v" + version;
  log("Verified " + shipped.map(entry => entry.platform).join(", ") + " of " + release);

  const api = client(host.gitee, token.trim());
  const offered = async () => {
    const file = await contents(api, "latest.json");
    if (!file) return;
    const current = JSON.parse(file.text);
    const order = compareVersions(current.version, version);
    requireValid(order <= 0, "Gitee already offers a newer version");
    const changed = order === 0 && shipped.some(entry => entry.keys.some(key =>
      current.platforms?.[key] && current.platforms[key].signature !== entry.signature));
    requireValid(!changed, "Gitee already offers this version with another installer");
  };
  await offered();

  const releases = await pages(api, "/releases");
  let target = releases.find(r => r.tag_name === release);
  let attached = [];
  let used = 0;
  const inventory = [];
  for (const item of releases) {
    const list = await pages(api, "/releases/" + item.id + "/attach_files");
    inventory.push({ release: item, attachments: list });
    if (item === target) attached = list;
    used += list.reduce((sum, file) => sum + (Number(file.size) || 0), 0);
  }
  if (!target) {
    const notes = manifest.notesByLanguage;
    target = await api("POST", "/releases", { tag_name: release, name: "Tokencup " + release, target_commitish: "master",
      prerelease: false, body: notes["zh-CN"] + "\n\n---\n\n" + notes.en });
    requireValid(target?.id, "Gitee did not create the release");
    log("Created Gitee release " + release);
  }

  const giteeUrl = name => "https://gitee.com/" + repo + "/releases/download/" + release + "/" + encodeURIComponent(name);
  // Anonymous on purpose: this is the request an installed copy makes.
  const matches = async (name, data) => {
    const response = await fetch(giteeUrl(name).replace(hosts.gitee, host.gitee), { signal: AbortSignal.timeout(600_000) });
    requireValid(response.ok, "The public Gitee download of " + name + " failed (HTTP " + response.status + "). Run this again");
    return sha256(await bytes(response)) === sha256(data);
  };
  // Updates first, so that when room runs out the in-app updates are still served from Gitee.
  const order = [...shipped.map(entry => entry.updater), ...shipped.flatMap(entry => entry.extra)];
  const mirrored = new Set();
  for (const name of order) {
    const data = files.get(name);
    const existing = attached.filter(file => file.name === name);
    // Replace a file only when it was read and is wrong, never because the network failed.
    if (existing.length === 1 && await matches(name, data)) {
      mirrored.add(name);
      continue;
    }
    const freed = existing.reduce((sum, file) => sum + (Number(file.size) || 0), 0);
    if (data.length > limit.file || used - freed + data.length > limit.total) {
      log("Warning: " + name + " (" + Math.round(data.length / MB) + " MB) " + (data.length > limit.file
        ? "is larger than Gitee's 100 MB limit" : "does not fit into Gitee's 1 GB, retry after verified cleanup")
        + ". Gitee names its GitHub address.");
      continue;
    }
    for (const file of existing) {
      await api("DELETE", "/releases/" + target.id + "/attach_files/" + file.id);
      used -= Number(file.size) || 0;
    }
    await api("POST", "/releases/" + target.id + "/attach_files", { file: { name, data } }, { timeout: 1_200_000 });
    used += data.length;
    log("Uploaded " + name);
    requireValid(await matches(name, data), "The public Gitee download of " + name + " doesn't match the release file");
    mirrored.add(name);
  }
  log("Checked the public Gitee downloads");
  // Another run may have finished during the upload.
  await offered();
  const platforms = {};
  for (const entry of shipped) {
    const url = mirrored.has(entry.updater) ? giteeUrl(entry.updater) : githubDownload(version, entry.updater);
    for (const key of entry.keys) platforms[key] = { url, signature: entry.signature };
  }
  const feed = { ...manifest, platforms };
  await write(api, "latest.json", JSON.stringify(feed, null, 2) + "\n", "Release " + release);
  await write(api, "README.md", readme(version), "Release " + release);
  log("Gitee offers " + release);
  if (!local && inventory.some(({ release: item, attachments }) =>
    attachments.length && stableTag.test(item.tag_name) && item.tag_name !== release)) {
    used -= await pruneAttachments({ api, host, githubToken, inventory, feed, log });
  }
  log("Gitee releases use " + Math.round(used / MB) + " MB");
  if (used >= limit.warn) log("Warning: Gitee releases use " + Math.round(used / MB) + " MB of 1024 MB.");
  return version;
}
