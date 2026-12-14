import { defineConfig, type Connect, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { fileURLToPath } from "node:url";
import { createReadStream, existsSync, lstatSync, readdirSync, realpathSync, rmdirSync, unlinkSync } from "node:fs";
import path from "node:path";
import process from "node:process";

const host = process.env.TAURI_DEV_HOST;

/**
 * Real usage replays are opt-in. Only the local perf client should be able to
 * fetch this file, including when Vite binds to a network interface for Tauri.
 */
function perfReplay(): Plugin {
  const file = process.env.CCP_REPLAY_FILE || (process.env.CCP_PERF_REPLAY === "1"
    ? fileURLToPath(new URL("../../.dev/perf/replay.json", import.meta.url))
    : null);
  const serve: Connect.NextHandleFunction = (req, res, next) => {
    if (req.url?.split("?")[0] !== "/__perf/replay.json") return next();
    const ip = req.socket.remoteAddress;
    const local = ip === "127.0.0.1" || ip === "::1" || ip === "::ffff:127.0.0.1";
    const host = req.headers.host ?? "";
    const site = req.headers["sec-fetch-site"];
    const origin = req.headers.origin;
    res.setHeader("cache-control", "no-store");
    res.setHeader("cross-origin-resource-policy", "same-origin");
    if (!file || !local || !/^(?:localhost|127\.0\.0\.1|\[::1\])(?::\d+)?$/i.test(host)
        || req.method !== "GET" || req.headers["x-tokencup-perf"] !== "replay"
        || (site && site !== "same-origin")
        || (origin && origin !== `http://${host}` && origin !== `https://${host}`)) {
      res.statusCode = 404;
      res.end("replay unavailable");
      return;
    }
    const stream = createReadStream(file);
    res.on("close", () => stream.destroy());
    stream.on("error", () => {
      if (res.headersSent) return res.destroy();
      res.statusCode = 404;
      res.end("replay unavailable");
    });
    res.setHeader("content-type", "application/json");
    stream.pipe(res);
  };
  // CCP_PROFILE=1: allow the JS Self-Profiling API (`new Profiler()`) for perf investigations
  const profile: Connect.NextHandleFunction = (_req, res, next) => {
    if (process.env.CCP_PROFILE) res.setHeader("Document-Policy", "js-profiling");
    next();
  };
  return {
    name: "tokencup-perf-replay",
    configureServer: (s) => void s.middlewares.use(profile).use(serve),
    configurePreviewServer: (s) => void s.middlewares.use(profile).use(serve),
  };
}

/** unlink / rmdir: `fs.rmSync` is the call that silently does nothing here (see emptyOutDir). */
function removeTree(p: string) {
  if (lstatSync(p).isDirectory()) {
    for (const f of readdirSync(p)) removeTree(path.join(p, f));
    rmdirSync(p);
  } else unlinkSync(p);
}

/**
 * Empties the output directory before a build. Vite's own `emptyOutDir` removes files with `fs.rmSync`, which on
 * Windows with Node 24.2.0 returns without error but deletes nothing when the path has non-ASCII characters (this
 * repo may live under a non-ASCII folder name); `unlinkSync` / `rmdirSync` work. So stale chunks piled up in `dist/` and were
 * all embedded in the exe. Same conditions as Vite: only when writing, and per `emptyOutDir` (unset: inside the root).
 */
function emptyOutDir(): Plugin {
  let dir: string | null = null;
  return {
    name: "tokencup-empty-out-dir",
    apply: "build",
    configResolved(c) {
      const out = path.resolve(c.root, c.build.outDir);
      const inside = (base: string, candidate: string) => {
        const rel = path.relative(base, candidate);
        return rel !== ".." && !rel.startsWith(".." + path.sep) && !path.isAbsolute(rel);
      };
      dir = c.build.write && (c.build.emptyOutDir ?? inside(c.root, out)) ? out : null;
      if (!dir || !existsSync(out)) return;
      // Resolve before cleaning. Never walk a junction to another tree, the
      // checkout, its parents, or one of the desktop source directories.
      // The native Windows call resolves junctions without requiring list
      // access to every ancestor of a permitted output directory.
      const canonical = process.platform === "win32" ? realpathSync.native : realpathSync;
      const root = canonical(c.root);
      const target = canonical(out);
      const redirected = inside(c.root, out) && path.relative(path.resolve(root, path.relative(c.root, out)), target) !== "";
      if (redirected || lstatSync(out).isSymbolicLink() || inside(target, root)
        || ["src", "src-tauri", "public", "node_modules", ".git"].some((part) => inside(path.join(root, part), target))
        || [".git", "package.json", "Cargo.toml"].some((file) => existsSync(path.join(target, file)))) {
        throw new Error("Refusing to empty a source directory or linked output. Choose a dedicated build directory.");
      }
    },
    buildStart() {
      if (!dir || !existsSync(dir)) return;
      for (const f of readdirSync(dir)) if (f !== ".git") removeTree(path.join(dir, f));
    },
  };
}

// https://vite.dev/config/
export default defineConfig(() => ({
  plugins: [react(), tailwindcss(), perfReplay(), emptyOutDir()],
  resolve: {
    alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
  },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    // This workspace also holds private, gitignored .dev files. Only the
    // frontend and its dependencies need to be served by Vite.
    fs: {
      allow: ["./", "../../packages/contract/", "../../node_modules/"].map((rel) => fileURLToPath(new URL(rel, import.meta.url))),
    },
    hmr: host ? { protocol: "ws", host, port: 1421 } : undefined,
    // 3. tell Vite to ignore watching `src-tauri`
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    target: "es2022",
    // Default to emptying only a build directory inside the app root.
    chunkSizeWarningLimit: 900,
  },
}));
