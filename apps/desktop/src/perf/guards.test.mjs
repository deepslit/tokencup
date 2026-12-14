import assert from "node:assert/strict";
import path from "node:path";
import { Writable } from "node:stream";
import { finished } from "node:stream/promises";
import test from "node:test";
import config from "../../vite.config.ts";

const root = path.resolve(import.meta.dirname, "../..");
const sample = path.join(root, "tsconfig.node.json");

function plugin(name, file = "") {
  const { CCP_REPLAY_FILE, CCP_PERF_REPLAY } = process.env;
  try {
    process.env.CCP_PERF_REPLAY = "";
    process.env.CCP_REPLAY_FILE = file;
    return config().plugins.find((item) => item.name === "tokencup-" + name);
  } finally {
    for (const [key, value] of Object.entries({ CCP_REPLAY_FILE, CCP_PERF_REPLAY })) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
}

async function request(file, { method = "GET", address = "127.0.0.1", headers = {}, preview = false } = {}) {
  const handlers = [];
  const middlewares = { use(fn) { handlers.push(fn); return this; } };
  plugin("perf-replay", file)[preview ? "configurePreviewServer" : "configureServer"]({ middlewares });
  const request = {
    url: "/__perf/replay.json?v=1", method, socket: { remoteAddress: address },
    headers: { host: "localhost:1420", "x-tokencup-perf": "replay", ...headers },
  };
  const response = { status: 200, body: "", headers: {} };
  const out = new Writable({ write(chunk, _, callback) { response.body += chunk; callback(); } });
  out.setHeader = (name, value) => { response.headers[name] = value; };
  handlers.at(-1)(request, out, () => assert.fail("unexpected middleware fallback"));
  await finished(out);
  response.status = out.statusCode ?? 200;
  assert.equal(response.headers["cache-control"], "no-store");
  return response;
}

test("usage replay requires an opt-in, loopback, and the local perf client", async () => {
  assert.equal((await request("")).status, 404);
  assert.equal((await request(sample + ".missing")).status, 404);
  for (const options of [
    { method: "POST" },
    { address: "192.0.2.10" },
    { headers: { host: "localhost.example" } },
    { headers: { origin: "http://localhost:9876" } },
    { headers: { "sec-fetch-site": "cross-site" } },
    { headers: { "x-tokencup-perf": undefined } },
  ]) assert.equal((await request(sample, options)).status, 404);
  for (const preview of [true, false]) {
    const res = await request(sample, { preview, address: "::1", headers: { origin: "http://localhost:1420" } });
    assert.equal(res.status, 200);
    assert.ok(JSON.parse(res.body).compilerOptions);
  }
});

test("build rejects source trees and parents before any clean operation", () => {
  // Only exercise configuration. Never invoke the cleaning hook on source paths.
  const check = (outDir, emptyOutDir) => plugin("empty-out-dir").configResolved({
    root, build: { outDir, emptyOutDir, write: true },
  });
  for (const dir of [".", "..", "../..", "src", "src/pages", "public", "src-tauri", "node_modules"]) {
    assert.throws(() => check(dir, true), /Refusing to empty/);
  }
  assert.doesNotThrow(() => check("..", undefined));
  assert.doesNotThrow(() => check("src", false));
  assert.doesNotThrow(() => check("dist", undefined));
});
