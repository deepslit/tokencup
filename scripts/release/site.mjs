// Keeps the download site (site/) in step with a release.
//
//   node scripts/release/site.mjs v0.1.2 [--date 2026-12-16] [--installer path/to/setup.exe] [--size 9109322] [--check]
//       Rewrites site/release.json for that tag and copies changed screenshots from docs/images/ to site/img/.
//       --installer or --size records the Windows installer size; without them the size is dropped on a new version.
//       --check asks GitHub and Gitee (HEAD) whether every listed installer exists and fails if one is missing.
//   node scripts/release/site.mjs check
//       Only the HEAD check, for the version already in site/release.json.
//   node scripts/release/site.mjs serve [port]
//       Serves site/ on http://127.0.0.1:<port> (default 4173) for a local preview.
//
// A platform stays hidden ("coming soon") until its entry in release.json gets a pattern, e.g.
//   "macos": { "pattern": "Tokencup_{version}_aarch64.dmg" }

import { copyFileSync, existsSync, readFileSync, readdirSync, renameSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { extname, join, normalize, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(fileURLToPath(new URL("../../", import.meta.url)));
const site = join(root, "site");
const dataPath = join(site, "release.json");

function fail(message) {
  console.error("site: " + message);
  process.exit(1);
}

// Pure: the new release.json for a tag. Exported shape is what site/main.js reads.
export function update(data, tag, { date, sizes = {} } = {}) {
  const match = /^v?(\d+\.\d+\.\d+)$/.exec(tag ?? "");
  if (!match) throw new Error("Expected a tag like v0.1.2, got " + JSON.stringify(tag));
  const version = match[1];
  if (date !== undefined && !/^\d{4}-\d{2}-\d{2}$/.test(date)) throw new Error("Expected --date YYYY-MM-DD");
  const platforms = {};
  for (const [name, entry] of Object.entries(data.platforms ?? {})) {
    if (!entry?.pattern) { platforms[name] = null; continue; }
    const file = entry.pattern.replaceAll("{version}", version);
    const size = sizes[name] ?? (entry.file === file ? entry.size : undefined);
    platforms[name] = { pattern: entry.pattern, file, ...(size ? { size } : {}) };
  }
  return {
    ...data,
    version,
    tag: "v" + version,
    date: date ?? new Date().toISOString().slice(0, 10),
    platforms,
  };
}

export function urls(data) {
  const out = [];
  for (const [name, entry] of Object.entries(data.platforms ?? {})) {
    if (!entry?.file) continue;
    for (const [host, repo] of Object.entries(data.repo)) {
      const base = host === "gitee" ? "https://gitee.com/" : "https://github.com/";
      out.push({ name, host, url: base + repo + "/releases/download/" + data.tag + "/" + encodeURIComponent(entry.file) });
    }
  }
  return out;
}

async function check(data) {
  let missing = 0;
  for (const { name, host, url } of urls(data)) {
    let status;
    try {
      const response = await fetch(url, { method: "HEAD", redirect: "follow", signal: AbortSignal.timeout(30_000) });
      status = response.status;
    } catch (error) {
      status = error.name;
    }
    const ok = status === 200;
    if (!ok) missing++;
    console.log((ok ? "ok      " : "MISSING ") + name + " " + host + " " + status + " " + url);
  }
  if (missing) fail(missing + " installer link(s) do not work yet");
}

function syncImages() {
  const from = join(root, "docs", "images");
  const to = join(site, "img");
  let copied = 0;
  for (const name of readdirSync(from).filter(n => n.endsWith(".webp"))) {
    const src = join(from, name);
    const dest = join(to, name);
    if (existsSync(dest) && readFileSync(src).equals(readFileSync(dest))) continue;
    copyFileSync(src, dest);
    copied++;
  }
  return copied;
}

function serve(port) {
  const types = {
    ".html": "text/html; charset=utf-8", ".css": "text/css; charset=utf-8", ".js": "text/javascript; charset=utf-8",
    ".json": "application/json; charset=utf-8", ".svg": "image/svg+xml", ".webp": "image/webp", ".png": "image/png",
    ".ico": "image/x-icon", ".txt": "text/plain; charset=utf-8", ".xml": "application/xml",
  };
  createServer((req, res) => {
    const path = decodeURIComponent(new URL(req.url, "http://x").pathname);
    let file = normalize(join(site, path));
    if (!file.startsWith(site + sep) && file !== site) { res.writeHead(403).end(); return; }
    if (existsSync(file) && statSync(file).isDirectory()) file = join(file, "index.html");
    if (!existsSync(file)) { res.writeHead(404).end("not found"); return; }
    res.writeHead(200, { "Content-Type": types[extname(file)] ?? "application/octet-stream", "Cache-Control": "no-cache" });
    res.end(readFileSync(file));
  }).listen(port, "127.0.0.1", () => console.log("site: http://127.0.0.1:" + port + "/"));
}

function option(args, name) {
  const i = args.indexOf(name);
  if (i < 0) return undefined;
  const value = args[i + 1];
  if (!value || value.startsWith("--")) fail("Missing value for " + name);
  args.splice(i, 2);
  return value;
}

async function main() {
  const args = process.argv.slice(2);
  const command = args.shift();
  const read = () => JSON.parse(readFileSync(dataPath, "utf8"));
  if (!command) fail("Usage: site.mjs <tag> [--date YYYY-MM-DD] [--installer file] [--size bytes] [--check] | check | serve [port]");
  if (command === "serve") return serve(Number(args[0] ?? 4173));
  if (command === "check") return check(read());

  const date = option(args, "--date");
  const installer = option(args, "--installer");
  const sizeArg = option(args, "--size");
  const doCheck = args.includes("--check");
  const sizes = {};
  if (installer) sizes.windows = statSync(installer).size;
  if (sizeArg) {
    if (!/^\d+$/.test(sizeArg)) fail("--size takes a byte count");
    sizes.windows = Number(sizeArg);
  }
  let next;
  try {
    next = update(read(), command, { date, sizes });
  } catch (error) {
    fail(error.message);
  }
  const tmp = dataPath + ".tmp";
  writeFileSync(tmp, JSON.stringify(next, null, 2) + "\n");
  renameSync(tmp, dataPath);
  // The page's built-in fallback labels (shown before or without JavaScript) follow release.json too.
  const indexPath = join(site, "index.html");
  const html = readFileSync(indexPath, "utf8")
    .replace(/(<[^>]*\bdata-ver\b[^>]*>)v\d+\.\d+\.\d+</g, "$1" + next.tag + "<")
    .replace(/(<[^>]*\bdata-date\b[^>]*>)\d{4}-\d{2}-\d{2}</g, "$1" + next.date + "<");
  writeFileSync(indexPath + ".tmp", html);
  renameSync(indexPath + ".tmp", indexPath);
  const copied = syncImages();
  console.log("site: release.json -> " + next.tag + " (" + next.date + "), " + copied + " screenshot(s) updated");
  if (doCheck) await check(next);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main();
