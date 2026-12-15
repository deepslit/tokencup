// Runs one real harness CLI against the fake model server in a throwaway HOME, then
// reads what it wrote with Tokencup's collector and compares it with what the server
// served.
//
//   node tests/harness-e2e/run.mjs install <harness>
//   node tests/harness-e2e/run.mjs run <harness> --dump <path to e2e_dump> [--out DIR]
//
// Writes DIR/result.json, the CLI and collector output, and a job summary row when
// GITHUB_STEP_SUMMARY is set. Exits non-zero when a check fails.

import { spawn, execSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { start } from "./fake-server.mjs";
import { harnesses, MODEL, KEY } from "./harnesses.mjs";

const TIMEOUT_MS = 240_000;
const KINDS = ["input", "output", "cacheRead", "cacheWrite", "cacheWrite1h"];

const [cmd, id, ...rest] = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = rest.indexOf(name);
  return i >= 0 ? rest[i + 1] : fallback;
};
const h = harnesses[id];
if (!h || !["install", "run"].includes(cmd)) {
  console.error(`usage: run.mjs install|run <${Object.keys(harnesses).join("|")}> [--dump BIN] [--out DIR]`);
  process.exit(2);
}

if (cmd === "install") {
  console.log(`$ ${h.install}`);
  execSync(h.install, { stdio: "inherit", shell: "/bin/bash" });
  process.exit(0);
}

// ---------- run ----------

const dumpBin = path.resolve(opt("--dump", "e2e_dump"));
const out = path.resolve(opt("--out", path.join(process.env.RUNNER_TEMP || os.tmpdir(), `e2e-out-${id}`)));
const root = fs.mkdtempSync(path.join(process.env.RUNNER_TEMP || os.tmpdir(), `e2e-${id}-`));
const home = path.join(root, "home");
const project = path.join(root, "work", "demo-app");
fs.mkdirSync(out, { recursive: true });
fs.mkdirSync(home, { recursive: true });
fs.mkdirSync(project, { recursive: true });
const ledgerPath = path.join(out, "ledger.jsonl");
fs.writeFileSync(ledgerPath, "");

const log = [];
const note = (line) => {
  console.log(line);
  log.push(line);
};

// A clean environment: no tokens of the runner, no API keys, HOME and XDG dirs inside root.
function baseEnv() {
  const env = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (/TOKEN|SECRET|_KEY$|PASSWORD|^ACTIONS_|^GH_|^GITHUB_(TOKEN|APP)/i.test(k)) continue;
    env[k] = v;
  }
  Object.assign(env, {
    HOME: home,
    USERPROFILE: home,
    XDG_CONFIG_HOME: path.join(home, ".config"),
    XDG_DATA_HOME: path.join(home, ".local", "share"),
    XDG_STATE_HOME: path.join(home, ".local", "state"),
    XDG_CACHE_HOME: path.join(home, ".cache"),
    CI: "true",
    NO_COLOR: "1",
    TERM: "dumb",
    DO_NOT_TRACK: "1",
    GIT_AUTHOR_NAME: "E2E",
    GIT_AUTHOR_EMAIL: "e2e@example.com",
    GIT_COMMITTER_NAME: "E2E",
    GIT_COMMITTER_EMAIL: "e2e@example.com",
  });
  return env;
}

function run(file, args, env, label) {
  return new Promise((resolve) => {
    const started = Date.now();
    const child = spawn(file, args, { cwd: project, env: { ...env, PWD: project }, stdio: ["ignore", "pipe", "pipe"], detached: true });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => (stdout += d));
    child.stderr.on("data", (d) => (stderr += d));
    const timer = setTimeout(() => {
      stderr += `\n[e2e] timed out after ${TIMEOUT_MS} ms\n`;
      try {
        process.kill(-child.pid, "SIGKILL");
      } catch {}
    }, TIMEOUT_MS);
    const done = (code) => {
      clearTimeout(timer);
      const ms = Date.now() - started;
      fs.writeFileSync(path.join(out, `${label}.stdout.txt`), stdout);
      fs.writeFileSync(path.join(out, `${label}.stderr.txt`), stderr);
      note(`[${label}] ${file} ${args.map((a) => JSON.stringify(a)).join(" ")} -> exit ${code} in ${ms} ms`);
      if (code !== 0) note(`[${label}] stderr tail:\n${stderr.slice(-2000)}\n[${label}] stdout tail:\n${stdout.slice(-1000)}`);
      resolve({ code, stdout, stderr });
    };
    child.on("error", (err) => {
      stderr += String(err);
      finish(127);
    });
    // A CLI can leave a background helper holding its output open. Once the main
    // process exits, stop its process group and finish shortly after.
    let finished = false;
    const finish = (code) => {
      if (finished) return;
      finished = true;
      done(code);
    };
    child.on("exit", (code, signal) => {
      const status = code ?? (signal ? 128 : 1);
      setTimeout(() => {
        try {
          process.kill(-child.pid, "SIGTERM");
        } catch {}
      }, 500);
      setTimeout(() => finish(status), 3000);
      child.on("close", () => finish(status));
    });
  });
}

const readLedger = () =>
  fs
    .readFileSync(ledgerPath, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l))
    .filter((e) => e.kind === "response" || e.kind === "aborted");

const failures = [];
const fail = (msg) => {
  failures.push(msg);
  note(`FAIL ${msg}`);
};
const warnings = [];
const warn = (msg) => {
  warnings.push(msg);
  note(`WARN ${msg}`);
};

// Compares one collector read with the ledger at that point.
function check(stage, dump, ledger, prompts) {
  const prefix = `${stage}:`;
  for (const [mode, read] of Object.entries({ incremental: dump.incremental, fresh: dump.fresh })) {
    const errors = read.syncs.flatMap((s) => s.errors);
    if (errors.length) fail(`${prefix} ${mode} sync errors: ${errors.join("; ").slice(0, 500)}`);
    if (read.syncs[1].events_inserted !== 0) {
      fail(`${prefix} ${mode} second sync inserted ${read.syncs[1].events_inserted} events (not idempotent)`);
    }
  }
  const key = (e) => `${e.id} ${KINDS.map((k) => e.tokens[k]).join(",")} ${e.model}`;
  const inc = dump.incremental.events.map(key).sort();
  const fresh = dump.fresh.events.map(key).sort();
  if (JSON.stringify(inc) !== JSON.stringify(fresh)) {
    fail(`${prefix} incremental read (${inc.length} events) differs from a fresh full read (${fresh.length} events)`);
  }

  const events = dump.fresh.events;
  const byOutput = new Map(ledger.map((r) => [r.expect.output, r]));
  const used = new Map();
  for (const e of events) {
    const zero = KINDS.every((k) => e.tokens[k] === 0);
    if (zero && e.isError) {
      note(`${prefix} event ${e.id} is an error with no usage (an aborted request)`);
      continue;
    }
    const r = byOutput.get(e.tokens.output);
    if (!r) {
      fail(`${prefix} event ${e.id} has output=${e.tokens.output}, which the server never sent`);
      continue;
    }
    if (used.has(r.n)) {
      fail(`${prefix} response #${r.n} counted twice: ${used.get(r.n)} and ${e.id}`);
      continue;
    }
    used.set(r.n, e.id);
    for (const k of KINDS) {
      if (e.tokens[k] !== r.expect[k]) fail(`${prefix} response #${r.n} ${k}: expected ${r.expect[k]}, read ${e.tokens[k]}`);
    }
    if (e.tokens.reasoning !== r.expect.reasoning) {
      warn(`${prefix} response #${r.n} reasoning: expected ${r.expect.reasoning}, read ${e.tokens.reasoning}`);
    }
    // A billing tier marker may follow the model id (docs/API-CONTRACT.md). The server
    // only ever reports the standard tier.
    const [, base, tier] = e.model.match(/^(.*?)(?: \[([A-Za-z?]+)\])?$/);
    if (base !== r.model) fail(`${prefix} response #${r.n} model: expected ${r.model}, read ${e.model}`);
    if (tier && tier !== "Standard") fail(`${prefix} response #${r.n} tier: expected Standard or none, read ${tier}`);
    if (r.kind === "aborted") note(`${prefix} response #${r.n} was read although the client hung up`);
    if (e.cwd !== project) fail(`${prefix} event ${e.id} cwd: expected ${project}, read ${e.cwd}`);
    if (e.isError) fail(`${prefix} event ${e.id} marked as an error`);
  }
  // A harness that records a request as aborted, with no usage, may have hung up after
  // the server sent it. Pair such rows with main responses that were not read.
  const paired = new Set();
  let aborted = events.filter((e) => e.isError && KINDS.every((k) => e.tokens[k] === 0)).length;
  for (const r of ledger) {
    if (used.has(r.n)) continue;
    if (r.main && r.kind !== "aborted" && aborted > 0) {
      aborted -= 1;
      paired.add(r.n);
      note(`${prefix} response #${r.n} was recorded by the harness as an aborted request with no usage`);
      continue;
    }
    if (r.kind === "aborted") note(`${prefix} aborted response #${r.n} (${r.api}) not in the session log`);
    else if (r.main) fail(`${prefix} response #${r.n} (${r.api} ${r.path}, ${r.tools} tools) was not read`);
    else note(`${prefix} helper response #${r.n} (${r.api} ${r.path}, ${r.tools ?? 0} tools) not in the session log`);
  }
  if (events.length < prompts) fail(`${prefix} read ${events.length} requests for ${prompts} prompts`);
  const sessions = new Set(events.map((e) => e.sessionId));
  // Sessions after this many prompts: a number for all stages, or one per stage.
  const want = Array.isArray(h.sessions) ? h.sessions[prompts - 1] : (h.sessions ?? 1);
  if (sessions.size !== want) fail(`${prefix} read ${sessions.size} sessions, expected ${want}`);
  const known = new Set(dump.fresh.sessions.map((s) => s.sessionId));
  for (const s of sessions) if (!known.has(s)) fail(`${prefix} session ${s} has events but no session row`);
  for (const s of dump.fresh.sessions) {
    if (s.cwd && s.cwd !== project) fail(`${prefix} session ${s.sessionId} cwd: expected ${project}, read ${s.cwd}`);
  }
  return { events, sessions: sessions.size, paired };
}

function totals(list, pick) {
  const t = Object.fromEntries(KINDS.map((k) => [k, 0]));
  for (const x of list) for (const k of KINDS) t[k] += pick(x)[k];
  return t;
}

function listFiles(dir, base = dir, acc = []) {
  let entries = [];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return acc;
  }
  for (const d of entries) {
    const p = path.join(dir, d.name);
    if (d.isDirectory()) {
      if (["node_modules", ".cache", "cache", "bin"].includes(d.name)) continue;
      listFiles(p, base, acc);
    } else {
      acc.push(`${path.relative(base, p)} (${fs.statSync(p).size} B)`);
    }
  }
  return acc;
}

let version = "?";
let summary = { events: 0, sessions: 0, expected: null, read: null };
const server = await start({ ledger: ledgerPath, models: [MODEL], log: (l) => log.push(`[server] ${l}`) });
const url = `http://127.0.0.1:${server.address().port}`;
try {
  const env = baseEnv();
  execSync("git init -q -b main && echo '# demo' > README.md && git add . && git commit -qm init", {
    cwd: project,
    env,
    shell: "/bin/bash",
  });
  const ctx = {
    url,
    home,
    project,
    model: MODEL,
    key: KEY,
    write(rel, text) {
      const p = path.join(home, rel);
      fs.mkdirSync(path.dirname(p), { recursive: true });
      fs.writeFileSync(p, text);
    },
  };
  Object.assign(env, h.setup(ctx));

  const v = await run(h.bin, ["--version"], env, "version");
  version = (v.stdout.trim() || v.stderr.trim()).split("\n")[0].slice(0, 80) || "?";
  await run(h.bin, ["--help"], env, "help");

  for (const [i, [file, args]] of (h.probes ?? []).entries()) {
    await run(file, typeof args === "function" ? args(ctx) : args, env, `probe${i + 1}`);
  }
  for (const [i, [file, args]] of (h.before ?? []).entries()) {
    const r = await run(file, typeof args === "function" ? args(ctx) : args, env, `before${i + 1}`);
    if (r.code !== 0) fail(`setup step ${i + 1} exited ${r.code}`);
  }

  const statePath = path.join(out, "state.json");
  const dumpEnv = { ...env };
  let last = null;
  for (const [i, [file, args]] of h.prompts.entries()) {
    const stage = `prompt${i + 1}`;
    const r = await run(file, args, env, stage);
    if (r.code !== 0) fail(`${stage} exited ${r.code}`);
    // Databases are read once they have been quiet for a moment, as in the app.
    let d;
    let dump;
    for (let attempt = 1; attempt <= 8; attempt++) {
      d = await run(dumpBin, [h.harness ?? id, "--state", statePath], dumpEnv, `dump${i + 1}`);
      if (d.code !== 0) break;
      dump = JSON.parse(d.stdout);
      const errors = [dump.incremental, dump.fresh].flatMap((r) => r.syncs.flatMap((s) => s.errors));
      if (!errors.length || !errors.every((e) => /deferred/.test(e))) break;
      note(`[dump${i + 1}] read deferred, retrying (attempt ${attempt})`);
      await new Promise((r) => setTimeout(r, 3000));
    }
    if (d.code !== 0) {
      fail(`collector exited ${d.code} after ${stage}: ${d.stderr.trim().slice(0, 300)}`);
      break;
    }
    const ledger = readLedger();
    last = { ...check(stage, dump, ledger, i + 1), ledger };
  }
  if (last) {
    const read = totals(last.events, (e) => e.tokens);
    const matched = new Set(last.events.map((e) => e.tokens.output));
    const expected = totals(
      last.ledger.filter(
        (r) => matched.has(r.expect.output) || (r.main && r.kind !== "aborted" && !last.paired.has(r.n)),
      ),
      (r) => r.expect,
    );
    summary = { events: last.events.length, sessions: last.sessions, expected, read };
  }
} catch (err) {
  fail(`driver error: ${err.stack || err}`);
} finally {
  server.close();
  fs.writeFileSync(path.join(out, "files.txt"), listFiles(home).join("\n") + "\n");
  // Keep what the harness wrote (synthetic prompts and fake usage only) for inspection.
  try {
    execSync(`tar -czf ${JSON.stringify(path.join(out, "home.tgz"))} --exclude=node_modules --exclude=.cache --exclude=.bun --exclude=.npm --exclude=.grok/runtime --exclude=.builtin-skills -C ${JSON.stringify(root)} home`, {
      stdio: "ignore",
    });
  } catch {}
}

const ok = failures.length === 0;
const result = { harness: id, name: h.name, version, ok, failures, warnings, ...summary };
fs.writeFileSync(path.join(out, "result.json"), JSON.stringify(result, null, 2));
fs.writeFileSync(path.join(out, "log.txt"), log.join("\n") + "\n");

const fmt = (t) => (t ? KINDS.map((k) => t[k]).join(" / ") : "-");
if (process.env.GITHUB_STEP_SUMMARY) {
  const lines = [
    `### ${h.name}: ${ok ? "pass" : "FAIL"}`,
    "",
    "| harness | version | result | requests | sessions | expected in / out / cache read / cache write / 1h write | read |",
    "|---|---|---|---|---|---|---|",
    `| ${h.name} | ${version} | ${ok ? "pass" : "**fail**"} | ${summary.events} | ${summary.sessions} | ${fmt(summary.expected)} | ${fmt(summary.read)} |`,
    "",
    ...failures.slice(0, 30).map((f) => `- ${f.replace(/\n/g, " ").slice(0, 400)}`),
    ...warnings.slice(0, 10).map((w) => `- warning: ${w}`),
    "",
  ];
  fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, lines.join("\n") + "\n");
}
console.log(JSON.stringify(result, null, 2));
process.exit(ok ? 0 : 1);
