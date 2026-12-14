import assert from "node:assert/strict";
import { test } from "node:test";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { assets } from "./core.mjs";
import { mirror } from "./mirror.mjs";

const token = "test-token-not-real";
const { publicKey, privateKey } = generateKeyPairSync("ed25519");
const encode = data => Buffer.from(data).toString("base64");
const packet = (mode, data) => encode(Buffer.concat([Buffer.from(mode + "12345678"), data]));
const pubkey = encode("untrusted comment: test\n" + packet("Ed", publicKey.export({ format: "der", type: "spki" }).subarray(-32)));
const setup = version => "Tokencup_" + version + "_x64-setup.exe";

function release(version, content = "installer " + version) {
  const bytes = Buffer.from(content);
  const comment = "timestamp:1\tfile:test\tversion:" + version;
  const sig = sign(null, createHash("blake2b512").update(bytes).digest(), privateKey);
  const global = sign(null, Buffer.concat([sig, Buffer.from(comment)]), privateKey);
  const signature = encode("untrusted comment: test\n" + packet("ED", sig) + "\ntrusted comment: " + comment + "\n" + encode(global));
  return assets({ version, notesByLanguage: { en: "First", "zh-CN": "第一版" } }, setup(version), bytes, signature, pubkey);
}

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
  const run = options => mirror({ pubkey, token, log: line => lines.push(line),
    host: { github: base, githubApi: base, gitee: base + "/gitee" }, ...options });
  return { state, run, lines, writes: () => state.log.filter(call => /^(POST|PUT|DELETE)/.test(call)) };
}

test("mirror a published release, then do nothing when it runs again", async t => {
  const { state, run, lines, writes } = await fake(t);
  state.github.set("v1.2.0", release("1.2.0"));
  assert.equal(await run({ tag: "v1.2.0" }), "1.2.0");
  const manifest = JSON.parse(state.files.get("latest.json"));
  const original = JSON.parse(release("1.2.0").get("latest.json"));
  assert.equal(manifest.platforms["windows-x86_64"].url,
    "https://gitee.com/deepslit/tokencup/releases/download/v1.2.0/" + setup("1.2.0"));
  assert.deepEqual(manifest.notesByLanguage, original.notesByLanguage);
  assert.match(state.files.get("README.md"), /v1\.2\.0/);
  const calls = state.log;
  const download = calls.indexOf("GET /gitee/deepslit/tokencup/releases/download/v1.2.0/" + setup("1.2.0"));
  assert.ok(calls.findIndex(c => c.startsWith("POST") && c.endsWith("/attach_files")) < download);
  assert.ok(download < calls.findIndex(c => c.startsWith("POST") && c.endsWith("/latest.json")));
  assert.equal(writes().length, 4);
  await run({});
  assert.equal(writes().length, 4);
  assert.ok(!lines.join("\n").includes(token));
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
    assert.deepEqual(state.releases.map(r => r.attached.map(f => f.name)), [[setup("1.2.0")]]);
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
  assert.equal(state.releases[0].attached.length, 1);
  assert.equal(state.releases[0].attached[0].data.toString(), "installer 1.2.0");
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
  const cases = [
    [good(), { draft: true }, /published stable/],
    [good(), { prerelease: true }, /published stable/],
    [good().set(setup("1.2.0"), "tampered"), {}, /SHA256SUMS/],
    [good().set("SHA256SUMS", ""), {}, /SHA256SUMS/],
  ];
  // Correct hashes, but signed for another version.
  const other = good();
  const manifest = JSON.parse(release("1.3.0").get("latest.json"));
  other.set("latest.json", JSON.stringify({ ...manifest, version: "1.2.0" }));
  other.set(setup("1.2.0") + ".sig", manifest.platforms["windows-x86_64"].signature);
  other.set(setup("1.2.0"), "installer 1.3.0");
  other.delete("SHA256SUMS");
  other.set("SHA256SUMS", Array.from(other, ([name, data]) => createHash("sha256").update(data).digest("hex") + "  " + name).join("\n"));
  cases.push([other, {}, /another version/]);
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
  state.size = 0;
  state.releases.push({ id: 99, tag_name: "v1.1.0", attached: [{ id: 98, name: setup("1.1.0"), size: 800 * 1024 * 1024, data: "old" }] });
  await assert.rejects(run({ root, local: true, tag: "v1.3.0" }), /another version/);
  await run({ root, local: true });
  assert.ok(state.log.every(call => !call.startsWith("GET /repos")));
  assert.ok(lines.some(line => line.startsWith("Warning: ")));
  writeFileSync(join(dir, setup("1.2.0")), "changed");
  await assert.rejects(run({ root, local: true }), /SHA256SUMS/);
});
