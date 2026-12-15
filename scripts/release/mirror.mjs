import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { join } from "node:path";
import { compareVersions, requireValid, verifyArtifact } from "./core.mjs";

const MB = 1024 * 1024;
const repo = "deepslit/tokencup";
const platform = "windows-x86_64";
export const hosts = { github: "https://github.com", githubApi: "https://api.github.com", gitee: "https://gitee.com" };
const sha256 = bytes => createHash("sha256").update(bytes).digest("hex");

async function bytes(response) {
  return Buffer.from(await response.arrayBuffer());
}

// Only files GitHub shows to everybody are mirrored. Drafts are invisible here.
async function published(tag, host, githubToken) {
  const url = host.githubApi + "/repos/" + repo + "/releases/" + (tag ? "tags/" + tag : "latest");
  const response = await fetch(url, { signal: AbortSignal.timeout(60_000), redirect: "error",
    headers: githubToken ? { Authorization: "Bearer " + githubToken } : {} });
  requireValid(response.ok, "No published GitHub release found (HTTP " + response.status + ")");
  const release = await response.json();
  requireValid(!release.draft && !release.prerelease && (!tag || release.tag_name === tag),
    "Only a published stable release can be mirrored");
  return async name => {
    const file = await fetch(host.github + "/" + repo + "/releases/download/" + release.tag_name + "/" + encodeURIComponent(name),
      { signal: AbortSignal.timeout(600_000) });
    requireValid(file.ok, "Could not download " + name + " from GitHub (HTTP " + file.status + ")");
    return bytes(file);
  };
}

// Returns the checked installer and its manifest, or throws. Nothing is uploaded before this succeeds.
async function verified(read, tag, pubkey) {
  const manifestBytes = await read("latest.json");
  const manifest = JSON.parse(manifestBytes.toString("utf8"));
  const { version } = manifest;
  compareVersions(version, version);
  requireValid(!tag || tag === "v" + version, "latest.json is for another version");
  const name = "Tokencup_" + version + "_x64-setup.exe";
  const signature = manifest.platforms?.[platform]?.signature;
  requireValid(signature && Object.keys(manifest.platforms).length === 1, "Unexpected platforms in latest.json");
  const files = new Map([[name, await read(name)], [name + ".sig", await read(name + ".sig")], ["latest.json", manifestBytes]]);
  const sums = (await read("SHA256SUMS")).toString("utf8").trim().split(/\r?\n/).sort();
  const expected = Array.from(files, ([file, data]) => sha256(data) + "  " + file).sort();
  requireValid(sums.join("\n") === expected.join("\n"), "SHA256SUMS does not match the release files");
  requireValid(files.get(name + ".sig").toString("utf8").trim() === signature, "latest.json has another signature");
  const installer = files.get(name);
  verifyArtifact(pubkey, signature, installer, version);
  return { version, name, installer, manifest, signature };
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

- [下载最新版本 ${version}（Windows 10 / 11，x64）](https://gitee.com/${repo}/releases/tag/v${version})
- [源码、说明和问题反馈](https://github.com/${repo})

Download mirror for users who can't reach GitHub. The installer is the same file as on
[GitHub](https://github.com/${repo}), where the source code and issues are.
`;

/**
 * Copies one verified release to Gitee. Each step first looks at what is there, so an interrupted
 * run can be repeated. latest.json comes after the public download was checked: clients never see
 * a version whose installer is missing.
 */
export async function mirror({ root, tag, local = false, pubkey, token, githubToken, host = hosts, log = console.log }) {
  requireValid(token?.trim(), "Set GITEE_TOKEN in the environment");
  requireValid(pubkey, "Configure the updater public key first");
  requireValid(!tag || /^v\d+\.\d+\.\d+$/.test(tag), "Expected a tag like v1.2.3");
  const read = local ? async name => readFileSync(join(root, "target/release-assets", name)) : await published(tag, host, githubToken);
  const { version, name, installer, manifest, signature } = await verified(read, tag, pubkey);
  const release = "v" + version;
  log("Verified " + name + " (" + installer.length + " bytes)");
  requireValid(installer.length <= 100 * MB, "Gitee accepts files up to 100 MB");

  const api = client(host.gitee, token.trim());
  const offered = async () => {
    const file = await contents(api, "latest.json");
    if (!file) return;
    const current = JSON.parse(file.text);
    const order = compareVersions(current.version, version);
    requireValid(order <= 0, "Gitee already offers a newer version");
    requireValid(order < 0 || current.platforms?.[platform]?.signature === signature,
      "Gitee already offers this version with another installer");
  };
  await offered();

  const releases = await pages(api, "/releases");
  let target = releases.find(r => r.tag_name === release);
  let attached = [];
  let used = 0;
  for (const item of releases) {
    const files = await pages(api, "/releases/" + item.id + "/attach_files");
    if (item === target) attached = files;
    used += files.reduce((sum, file) => sum + (Number(file.size) || 0), 0);
  }
  if (!target) {
    const notes = manifest.notesByLanguage;
    target = await api("POST", "/releases", { tag_name: release, name: "Tokencup " + release, target_commitish: "master",
      prerelease: false, body: notes["zh-CN"] + "\n\n---\n\n" + notes.en });
    requireValid(target?.id, "Gitee did not create the release");
    log("Created Gitee release " + release);
  }

  const url = "https://gitee.com/" + repo + "/releases/download/" + release + "/" + encodeURIComponent(name);
  const wanted = sha256(installer);
  // Anonymous on purpose: this is the request an installed copy makes.
  const matches = async () => {
    const response = await fetch(url.replace(hosts.gitee, host.gitee), { signal: AbortSignal.timeout(600_000) });
    requireValid(response.ok, "The public Gitee download failed (HTTP " + response.status + "). Run this again");
    return sha256(await bytes(response)) === wanted;
  };
  const existing = attached.filter(file => file.name === name);
  // Replace a file only when it was read and is wrong, never because the network failed.
  if (existing.length !== 1 || !await matches()) {
    for (const file of existing) {
      await api("DELETE", "/releases/" + target.id + "/attach_files/" + file.id);
      used -= Number(file.size) || 0;
    }
    await api("POST", "/releases/" + target.id + "/attach_files", { file: { name, data: installer } }, { timeout: 1_200_000 });
    used += installer.length;
    log("Uploaded " + name);
    requireValid(await matches(), "The public Gitee download doesn't match the installer");
  }
  log("Checked the public Gitee download");
  if (used >= 800 * MB) log("Warning: Gitee releases use " + Math.round(used / MB) + " MB of 1024 MB. Delete old installers there.");

  // Another run may have finished during the upload.
  await offered();
  const mirrored = { ...manifest, platforms: { [platform]: { url, signature } } };
  await write(api, "latest.json", JSON.stringify(mirrored, null, 2) + "\n", "Release " + release);
  await write(api, "README.md", readme(version), "Release " + release);
  log("Gitee offers " + release);
  return version;
}
