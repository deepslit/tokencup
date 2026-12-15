// Keeps the download site (site/) in step with a release.
//
//   node scripts/release/site.mjs v0.1.3 [--date 2026-12-16] [--assets dir] [--installer setup.exe] [--size [name=]bytes]... [--check]
//       Rewrites site/release.json for that tag and copies changed screenshots from docs/images/ to site/img/.
//       --assets takes the size of every listed file from a folder holding the release files
//       (e.g. `gh release download v0.1.3 -D dir`). --installer or --size 9109322 records the Windows installer
//       size, --size macos=24000000 another platform's. A size that isn't given is dropped on a new version.
//       --check asks GitHub and Gitee (HEAD) whether every listed file exists and fails if one is missing.
//   node scripts/release/site.mjs check
//       Only the HEAD check, for the version already in site/release.json.
//   node scripts/release/site.mjs serve [port]
//       Serves site/ on http://127.0.0.1:<port> (default 4173) for a local preview.
//
// A platform stays hidden ("coming soon") until its entry in release.json has a pattern and this script has
// filled in its file. Entry fields, all kept across versions:
//   "pattern": "Tokencup_{version}_universal.dmg"   the download, named like the release files
//   "preview": true                                   shows the card as a preview
//   "more": [{ "id": "deb", "pattern": "..." }]       other files, linked with data-more="<id>" in index.html
//   "gitee": false                                    the file is on GitHub only (the mirror said it couldn't
//                                                     take it); both links and the check use GitHub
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
// `sizes` maps a platform name, or a file name, to its size in bytes.
export function update(data, tag, { date, sizes = {} } = {}) {
  const match = /^v?(\d+\.\d+\.\d+)$/.exec(tag ?? "");
  if (!match) throw new Error("Expected a tag like v0.1.2, got " + JSON.stringify(tag));
  const version = match[1];
  if (date !== undefined && !/^\d{4}-\d{2}-\d{2}$/.test(date)) throw new Error("Expected --date YYYY-MM-DD");
  const fill = (entry, ...keys) => {
    const { pattern, file: oldFile, size: oldSize, ...rest } = entry;
    const file = pattern.replaceAll("{version}", version);
    const size = keys.map(key => sizes[key]).find(Boolean) ?? sizes[file] ?? (oldFile === file ? oldSize : undefined);
    return { pattern, ...rest, file, ...(size ? { size } : {}) };
  };
  const platforms = {};
  for (const [name, entry] of Object.entries(data.platforms ?? {})) {
    if (!entry?.pattern) { platforms[name] = null; continue; }
    platforms[name] = fill(entry, name);
    if (entry.more) platforms[name].more = entry.more.map(item => fill(item));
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
    for (const item of entry?.file ? [entry, ...(entry.more ?? [])] : []) {
      for (const [host, repo] of Object.entries(data.repo)) {
        if (host === "gitee" && item.gitee === false) continue;
        const base = host === "gitee" ? "https://gitee.com/" : "https://github.com/";
        out.push({ name: item === entry ? name : name + " " + item.id, host,
          url: base + repo + "/releases/download/" + data.tag + "/" + encodeURIComponent(item.file) });
      }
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
  if (missing) fail(missing + " download link(s) do not work yet");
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

function options(args, name) {
  const values = [];
  for (let value; (value = option(args, name)) !== undefined;) values.push(value);
  return values;
}

// The sizes of every file release.json lists, from a folder of release files.
export function folderSizes(data, version, dir) {
  const sizes = {};
  for (const entry of Object.values(data.platforms ?? {})) {
    for (const item of entry?.pattern ? [entry, ...(entry.more ?? [])] : []) {
      const file = item.pattern.replaceAll("{version}", version);
      if (!existsSync(join(dir, file))) throw new Error("No " + file + " in " + dir);
      sizes[file] = statSync(join(dir, file)).size;
    }
  }
  return sizes;
}

async function main() {
  const args = process.argv.slice(2);
  const command = args.shift();
  const read = () => JSON.parse(readFileSync(dataPath, "utf8"));
  if (!command) fail("Usage: site.mjs <tag> [--date YYYY-MM-DD] [--assets dir] [--installer file] [--size [name=]bytes] [--check] | check | serve [port]");
  if (command === "serve") return serve(Number(args[0] ?? 4173));
  if (command === "check") return check(read());

  const date = option(args, "--date");
  const installer = option(args, "--installer");
  const assets = option(args, "--assets");
  const sizeArgs = options(args, "--size");
  const doCheck = args.includes("--check");
  const sizes = {};
  let next;
  try {
    const version = update(read(), command).version;
    if (assets) Object.assign(sizes, folderSizes(read(), version, assets));
    if (installer) sizes.windows = statSync(installer).size;
    for (const arg of sizeArgs) {
      const [, name = "windows", bytes] = /^(?:([a-z]+)=)?(\d+)$/.exec(arg) ?? [];
      if (!bytes) throw new Error("--size takes a byte count, or platform=bytes");
      sizes[name] = Number(bytes);
    }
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
