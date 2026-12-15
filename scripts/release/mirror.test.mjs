import assert from "node:assert/strict";
import { test } from "node:test";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { assemble, layout, platformNames } from "./core.mjs";
import { localFiles, mirror } from "./mirror.mjs";

const token = "test-token-not-real";
const { publicKey, privateKey } = generateKeyPairSync("ed25519");
const encode = data => Buffer.from(data).toString("base64");
const packet = (mode, data) => encode(Buffer.concat([Buffer.from(mode + "12345678"), data]));
const pubkey = encode("untrusted comment: test\n" + packet("Ed", publicKey.export({ format: "der", type: "spki" }).subarray(-32)));
const setup = version => "Tokencup_" + version + "_x64-setup.exe";
const signature = (bytes, version) => {
  const comment = "timestamp:1\tfile:test\tversion:" + version;
  const sig = sign(null, createHash("blake2b512").update(bytes).digest(), privateKey);
  const global = sign(null, Buffer.concat([sig, Buffer.from(comment)]), privateKey);
  return encode("untrusted comment: test\n" + packet("ED", sig) + "\ntrusted comment: " + comment + "\n" + encode(global));
};

// A release as the workflow publishes it. `only` leaves out platforms, like the Windows-only 0.1.x releases.
function release(version, content = "installer " + version, { only = platformNames, sizes = {} } = {}) {
  const files = new Map();
  for (const [platform, entry] of Object.entries(layout(version))) {
    if (!only.includes(platform)) continue;
    const bytes = Buffer.from(platform === "windows" ? content : (content + " " + platform).padEnd(sizes[platform] ?? 0, "."));
    files.set(entry.updater, bytes);
    files.set(entry.updater + ".sig", Buffer.from(signature(bytes, version)));
    for (const name of entry.extra) files.set(name, Buffer.from(name).toString().padEnd(sizes[name] ?? 0, "."));
  }
  return assemble({ version, notesByLanguage: { en: "First", "zh-CN": "第一版" } }, name => files.get(name), pubkey,
    { require: only });
}
const mirroredNames = version => Object.values(layout(version)).flatMap(entry => [entry.updater, ...entry.extra]);

// One local server plays GitHub, its API and Gitee.
async function fake(t) {
  const state = { github: new Map(), flags: {}, releases: [], files: new Map(), log: [], breakOn: undefined, corrupt: false, size: 0 };
  let id = 0;
  const server = createServer(async (request, response) => {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    const body = Buffer.concat(chunks);
    const url = new URL(request.url, "http://local");
    const path = decodeURIComponent(url.pathname);
    const call = request.method + " " + path;
    state.log.push(call);
    assert.ok(!request.url.includes(token));
    const send = (status, data) => {
      response.writeHead(status, { "Content-Type": "application/json" });
      response.end(Buffer.isBuffer(data) ? data : JSON.stringify(data));
    };
    const api = path.match(/^\/gitee\/api\/v5\/repos\/deepslit\/tokencup(\/.*)$/)?.[1];
    if (!api) {
      // Everything outside the Gitee API is public, so it must not see the token.
      assert.ok(!request.headers.authorization && !body.includes(token));
      const info = path.match(/^\/repos\/deepslit\/tokencup\/releases\/(?:latest|tags\/(.+))$/);
      if (info) {
        const tag = info[1] ?? [...state.github.keys()].at(-1);
        return state.github.has(tag) ? send(200, { tag_name: tag, draft: false, prerelease: false, ...state.flags }) : send(404, {});
      }
      const [, site, tag, name] = path.match(/^(\/gitee)?\/deepslit\/tokencup\/releases\/download\/([^/]+)\/(.+)$/) ?? [];
      const file = site ? state.releases.find(r => r.tag_name === tag)?.attached.find(f => f.name === name)?.data
        : state.github.get(tag)?.get(name);
      return file === undefined ? send(404, {}) : send(200, Buffer.from(file));
    }
    if (request.headers.authorization !== "Bearer " + token) return send(401, { message: "bad token " + token });
    if (state.breakOn && call.includes(state.breakOn)) return send(500, { message: "broken " + token });
    const form = request.method === "GET" || request.method === "DELETE" ? null
      : await new Response(body, { headers: { "Content-Type": request.headers["content-type"] } }).formData();
    if (form) assert.equal(form.get("access_token"), token);
    const attach = api.match(/^\/releases\/(\d+)\/attach_files(?:\/(\d+))?$/);
    const target = attach && state.releases.find(r => r.id === Number(attach[1]));
    if (attach && request.method === "GET") return send(200, target.attached.map(({ id, name, size }) => ({ id, name, size })));
    if (attach && request.method === "DELETE") {
      target.attached = target.attached.filter(f => f.id !== Number(attach[2]));
      response.writeHead(204);
      return response.end();
    }
    if (attach) {
      const file = form.get("file");
      const data = state.corrupt ? Buffer.from("wrong") : Buffer.from(await file.arrayBuffer());
      target.attached.push({ id: ++id, name: file.name, size: state.size || data.length, data });
      return send(201, {});
    }
    if (api === "/releases") {
      if (!form) return send(200, state.releases.map(({ id, tag_name }) => ({ id, tag_name })));
      assert.equal(form.get("target_commitish"), "master");
      state.releases.push({ id: ++id, tag_name: form.get("tag_name"), attached: [] });
      return send(201, state.releases.at(-1));
    }
    const name = api.replace("/contents/", "");
    const current = state.files.get(name);
    if (!form) return send(200, current === undefined ? [] : { sha: createHash("sha1").update(current).digest("hex"), encoding: "base64", content: encode(current) });
    assert.equal(request.method, current === undefined ? "POST" : "PUT");
    assert.equal(form.get("branch"), "master");
    if (current !== undefined) assert.equal(form.get("sha"), createHash("sha1").update(current).digest("hex"));
    state.files.set(name, Buffer.from(form.get("content"), "base64").toString());
    send(200, {});
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  t.after(() => { server.closeAllConnections(); server.close(); });
  const base = "http://127.0.0.1:" + server.address().port;
  const lines = [];
  const run = options => mirror({ pubkey, token, log: line => lines.push(line), limit: { file: 1e9, total: 1e9, warn: 1e9 },
    host: { github: base, githubApi: base, gitee: base + "/gitee" }, ...options });
  return { state, run, lines, writes: () => state.log.filter(call => /^(POST|PUT|DELETE)/.test(call)) };
}

test("mirror a published release, then do nothing when it runs again", async t => {
  const { state, run, lines, writes } = await fake(t);
  state.github.set("v1.2.0", release("1.2.0"));
  assert.equal(await run({ tag: "v1.2.0" }), "1.2.0");
  const manifest = JSON.parse(state.files.get("latest.json"));
  const original = JSON.parse(release("1.2.0").get("latest.json"));
  const gitee = name => "https://gitee.com/deepslit/tokencup/releases/download/v1.2.0/" + name;
  for (const entry of Object.values(layout("1.2.0"))) {
    for (const key of entry.keys) assert.deepEqual(manifest.platforms[key], { url: gitee(entry.updater), signature: original.platforms[key].signature });
  }
  assert.deepEqual(Object.keys(manifest.platforms), Object.keys(original.platforms));
  assert.deepEqual(manifest.notesByLanguage, original.notesByLanguage);
  assert.match(state.files.get("README.md"), /v1\.2\.0/);
  // Every installer and update is attached, updates first; signatures stay on GitHub.
  assert.deepEqual(state.releases[0].attached.map(f => f.name), ["Tokencup_1.2.0_x64-setup.exe", "Tokencup_1.2.0_universal.app.tar.gz",
    "Tokencup_1.2.0_amd64.AppImage", "Tokencup_1.2.0_universal.dmg", "Tokencup_1.2.0_amd64.deb"]);
  const calls = state.log;
  const offered = calls.findIndex(c => c.startsWith("POST") && c.endsWith("/latest.json"));
  for (const name of mirroredNames("1.2.0")) {
    assert.ok(calls.indexOf("GET /gitee/deepslit/tokencup/releases/download/v1.2.0/" + name) < offered, name);
  }
  assert.equal(writes().length, 8);
  await run({});
  assert.equal(writes().length, 8);
  assert.ok(!lines.join("\n").includes(token));
  assert.ok(!lines.some(line => line.startsWith("Warning")));
});

test("old Windows clients get the same Gitee entry as before, and Windows-only releases still mirror", async t => {
  const { state, run } = await fake(t);
  state.github.set("v1.1.0", release("1.1.0", undefined, { only: ["windows"] }));
  await run({ tag: "v1.1.0" });
  const before = JSON.parse(state.files.get("latest.json"));
  assert.deepEqual(Object.keys(before.platforms), ["windows-x86_64"]);
  assert.deepEqual(state.releases[0].attached.map(f => f.name), [setup("1.1.0")]);
  state.github.set("v1.2.0", release("1.2.0"));
  await run({});
  const after = JSON.parse(state.files.get("latest.json"));
  const windows = { url: "https://gitee.com/deepslit/tokencup/releases/download/v1.2.0/" + setup("1.2.0"),
    signature: JSON.parse(release("1.2.0").get("latest.json")).platforms["windows-x86_64"].signature };
  assert.deepEqual(after.platforms["windows-x86_64"], windows);
  assert.ok(Object.keys(after.platforms).every(key => key === "windows-x86_64" || !key.startsWith("windows-")));
  const { platforms: _a, pub_date: _b, ...top } = after;
  const { platforms: _c, pub_date: _d, ...old } = before;
  assert.deepEqual(Object.keys(top), Object.keys(old));
});

test("a file Gitee can't hold stays on GitHub, and a later run copies it once there is room", async t => {
  const { state, run, lines } = await fake(t);
  const sizes = { linux: 400, "Tokencup_1.2.0_universal.dmg": 300 };
  state.github.set("v1.2.0", release("1.2.0", undefined, { sizes }));
  state.releases.push({ id: 99, tag_name: "v1.1.0", attached: [{ id: 98, name: setup("1.1.0"), size: 700, data: "old" }] });
  const limit = { file: 350, total: 1000, warn: 900 };
  await run({ limit });
  const github = name => "https://github.com/deepslit/tokencup/releases/download/v1.2.0/" + name;
  const gitee = name => "https://gitee.com/deepslit/tokencup/releases/download/v1.2.0/" + name;
  let manifest = JSON.parse(state.files.get("latest.json"));
  // The AppImage is over the file limit; then the dmg no longer fits next to the old release.
  assert.equal(manifest.platforms["linux-x86_64"].url, github("Tokencup_1.2.0_amd64.AppImage"));
  assert.equal(manifest.platforms["darwin-aarch64"].url, gitee("Tokencup_1.2.0_universal.app.tar.gz"));
  assert.equal(manifest.platforms["windows-x86_64"].url, gitee(setup("1.2.0")));
  const attached = () => state.releases.find(r => r.tag_name === "v1.2.0").attached.map(f => f.name);
  assert.deepEqual(attached(), [setup("1.2.0"), "Tokencup_1.2.0_universal.app.tar.gz", "Tokencup_1.2.0_amd64.deb"]);
  assert.equal(lines.filter(line => line.startsWith("Warning: ")).length, 2);
  assert.ok(lines.some(line => /AppImage .*larger than/.test(line)));
  assert.ok(lines.some(line => /dmg .*does not fit/.test(line)));
  // Old installers deleted on Gitee, more room: the next run copies the rest and switches the addresses.
  state.releases.find(r => r.tag_name === "v1.1.0").attached = [];
  await run({ limit: { ...limit, file: 1000 } });
  manifest = JSON.parse(state.files.get("latest.json"));
  for (const entry of Object.values(layout("1.2.0"))) {
    for (const key of entry.keys) assert.equal(manifest.platforms[key].url, gitee(entry.updater));
  }
  assert.equal(attached().length, 5);
});

test("a run that breaks at any step can be repeated", async t => {
  for (const step of ["POST /gitee/api/v5/repos/deepslit/tokencup/releases", "attach_files", "POST /gitee/api/v5/repos/deepslit/tokencup/contents/latest.json",
    "POST /gitee/api/v5/repos/deepslit/tokencup/contents/README.md"]) {
    const { state, run } = await fake(t);
    state.github.set("v1.2.0", release("1.2.0"));
    state.breakOn = step;
    await assert.rejects(run({}), error => error.message.includes("HTTP 500") && !error.message.includes(token));
    assert.equal(state.files.has("latest.json"), step.endsWith("README.md"));
    state.breakOn = undefined;
    await run({});
    assert.deepEqual(state.releases.map(r => r.attached.map(f => f.name).sort()), [mirroredNames("1.2.0").sort()]);
    assert.ok(state.files.has("latest.json") && state.files.has("README.md"));
  }
});

test("a damaged upload is never offered and is replaced by the next run", async t => {
  const { state, run } = await fake(t);
  state.github.set("v1.2.0", release("1.2.0"));
  state.corrupt = true;
  await assert.rejects(run({}), /doesn't match/);
  assert.equal(state.files.size, 0);
  state.corrupt = false;
  await run({});
  assert.equal(state.releases[0].attached.length, 5);
  assert.equal(state.releases[0].attached.find(f => f.name === setup("1.2.0")).data.toString(), "installer 1.2.0");
});

test("the version never goes down and a published installer never changes", async t => {
  const { state, run, writes } = await fake(t);
  state.github.set("v1.10.0", release("1.10.0"));
  await run({});
  const done = writes().length;
  state.github.set("v1.9.0", release("1.9.0"));
  await assert.rejects(run({ tag: "v1.9.0" }), /newer version/);
  state.github.set("v1.10.0", release("1.10.0", "rebuilt"));
  await assert.rejects(run({ tag: "v1.10.0" }), /another installer/);
  assert.equal(writes().length, done);
});

test("nothing is written for drafts, prereleases and files that fail the checks", async t => {
  const { state, run, writes } = await fake(t);
  const good = () => release("1.2.0");
  const resum = files => files.set("SHA256SUMS", Array.from(files, ([name, data]) => name === "SHA256SUMS" ? ""
    : createHash("sha256").update(data).digest("hex") + "  " + name).filter(Boolean).join("\n"));
  const edit = (files, change) => {
    const manifest = JSON.parse(files.get("latest.json"));
    change(manifest);
    files.set("latest.json", JSON.stringify(manifest));
    return resum(files);
  };
  const cases = [
    [good(), { draft: true }, /published stable/],
    [good(), { prerelease: true }, /published stable/],
    [good().set(setup("1.2.0"), "tampered"), {}, /SHA256SUMS/],
    [good().set("Tokencup_1.2.0_amd64.deb", "tampered"), {}, /SHA256SUMS/],
    [good().set("SHA256SUMS", ""), {}, /SHA256SUMS/],
    // Correct hashes, but a broken update for one platform.
    [resum(good().set("Tokencup_1.2.0_universal.app.tar.gz", "tampered")), {}, /verification failed/],
    [edit(good(), m => { m.platforms["linux-x86_64"].url = m.platforms["windows-x86_64"].url; }), {}, /names another file/],
    [edit(good(), m => { delete m.platforms["darwin-x86_64"]; }), {}, /Unexpected platforms/],
    [edit(good(), m => { m.platforms["windows-x86_64-nsis"] = m.platforms["windows-x86_64"]; }), {}, /Unexpected platforms/],
    [edit(good(), m => { delete m.platforms["windows-x86_64"]; }), {}, /Unexpected platforms/],
  ];
  // Correct hashes and addresses, but every update signed for another version.
  const other = good();
  const newer = release("1.3.0");
  const manifest = JSON.parse(other.get("latest.json"));
  const plan = Object.values(layout("1.2.0"));
  Object.values(layout("1.3.0")).forEach((entry, i) => {
    other.set(plan[i].updater, newer.get(entry.updater));
    other.set(plan[i].updater + ".sig", newer.get(entry.updater + ".sig"));
    for (const key of entry.keys) manifest.platforms[key].signature = newer.get(entry.updater + ".sig").toString();
  });
  other.set("latest.json", JSON.stringify(manifest));
  cases.push([resum(other), {}, /another version/]);
  for (const [files, flags, message] of cases) {
    state.github.set("v1.2.0", files);
    state.flags = flags;
    await assert.rejects(run({ tag: "v1.2.0" }), message);
  }
  state.flags = {};
  await assert.rejects(run({ tag: "v9.9.9" }), /No published/);
  await assert.rejects(run({ tag: "v1.2.0", token: "" }), /GITEE_TOKEN/);
  assert.equal(writes().length, 0);
});

test("local files are checked the same way, and a filling repository is reported", async t => {
  const { state, run, lines } = await fake(t);
  const root = mkdtempSync(join(tmpdir(), "tokencup-mirror-test-"));
  t.after(() => rmSync(root, { recursive: true }));
  const dir = join(root, "target/release-assets");
  mkdirSync(dir, { recursive: true });
  for (const [name, data] of release("1.2.0")) writeFileSync(join(dir, name), data);
  assert.equal((await localFiles(dir, pubkey)).version, "1.2.0");
  state.size = 0;
  state.releases.push({ id: 99, tag_name: "v1.1.0", attached: [{ id: 98, name: setup("1.1.0"), size: 800 * 1024 * 1024, data: "old" }] });
  await assert.rejects(run({ root, local: true, tag: "v1.3.0" }), /another version/);
  await run({ root, local: true, limit: undefined });
  assert.ok(state.log.every(call => !call.startsWith("GET /repos")));
  assert.ok(lines.some(line => line.startsWith("Warning: Gitee releases use")));
  writeFileSync(join(dir, "Tokencup_1.2.0_amd64.AppImage"), "changed");
  await assert.rejects(run({ root, local: true }), /SHA256SUMS/);
  await assert.rejects(localFiles(dir, pubkey), /SHA256SUMS/);
});
