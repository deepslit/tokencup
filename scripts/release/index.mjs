import { spawnSync } from "node:child_process";
import { lstatSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { buildEnvironment, scanPaths } from "./paths.mjs";
import { assets, check, checkKeyPaths, config, publicKey, requireValid, versions } from "./core.mjs";
import { mirror } from "./mirror.mjs";

const root = realpathSync(fileURLToPath(new URL("../../", import.meta.url)));
const conf = join(root, config);
const cli = join(root, "apps/desktop/src-tauri/tools/tauri.cjs");
const read = path => readFileSync(path, "utf8");
const updater = JSON.parse(read(conf)).plugins.updater;

function key(output = join(homedir(), ".tauri", "tokencup.key")) {
  requireValid(!output.startsWith("-") && !updater.pubkey, "Expected an unused output path and no configured key");
  requireValid(process.stdin.isTTY && !process.env.CI, "Run in an interactive terminal to set the password");
  requireValid(output.trim() && !/[\r\n]/.test(output), "Invalid key output path");
  const path = resolve(output);
  mkdirSync(dirname(path), { recursive: true });
  const dest = join(realpathSync(dirname(path)), basename(path));
  checkKeyPaths(root, dest,
    file => lstatSync(file, { throwIfNoEntry: false }),
    rel => spawnSync("git", ["check-ignore", "-q", "--", rel], { cwd: root, stdio: "ignore" }).status === 0);
  console.log("Set and confirm the signing password at the terminal prompts.");
  const result = spawnSync(process.execPath, [cli, "signer", "generate", "--write-keys", dest],
    { cwd: root, stdio: ["inherit", "ignore", "ignore"] });
  requireValid(result.status === 0, "Key generation failed");
  const pubkey = read(dest + ".pub").trim();
  publicKey(pubkey);
  const updated = read(conf).replace(/"updater": \{/, '"updater": {\n      "pubkey": "' + pubkey + '",');
  requireValid(JSON.parse(updated).plugins.updater.pubkey === pubkey, "Could not configure public key");
  writeFileSync(conf, updated);
}

function build(unsigned) {
  const release = check(root);
  if (!unsigned) {
    requireValid(updater.pubkey && updater.requireSignedVersion, "Configure a public key and requireSignedVersion first");
    publicKey(updater.pubkey);
    requireValid(process.env.TAURI_SIGNING_PRIVATE_KEY?.trim() && process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD,
      "Signing key and password required");
  }
  requireValid(process.platform === "win32", "Build on Windows");
  const triple = "x86_64-pc-windows-msvc";
  const target = resolve(process.env.CARGO_TARGET_DIR || join(root, "target"));
  const home = homedir();
  const paths = { home, repo: root, cargo: process.env.CARGO_HOME || join(home, ".cargo"), target };
  const env = buildEnvironment({ ...process.env, CARGO_TARGET_DIR: target }, paths);
  if (unsigned) {
    delete env.TAURI_SIGNING_PRIVATE_KEY;
    delete env.TAURI_SIGNING_PRIVATE_KEY_PATH;
    delete env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD;
  }
  const overlay = JSON.stringify({ bundle: { createUpdaterArtifacts: true } });
  const options = unsigned ? ["--no-bundle"] : ["--bundles", "nsis", "--config", overlay];
  const result = spawnSync(process.execPath, [cli, "build", "--target", triple, ...options],
    { cwd: join(root, "apps/desktop"), env, stdio: "inherit" });
  requireValid(result.status === 0, "Desktop build failed");
  const cp = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", "[Text.Encoding]::Default.CodePage"], { encoding: "utf8" });
  requireValid(cp.status === 0 && Number(cp.stdout) > 0, "Could not determine system code page");
  const exe = join(target, triple, "release/tokencup.exe");
  const hits = scanPaths(readFileSync(exe), paths, Number(cp.stdout));
  console.log("Executable local path hits: " + hits);
  requireValid(!hits, "Executable contains local build paths");
  if (unsigned) return;
  const name = "Tokencup_" + release.version + "_x64-setup.exe";
  const installer = join(target, triple, "release/bundle/nsis", name);
  const files = assets(release, name, readFileSync(installer), read(installer + ".sig"), updater.pubkey);
  const dir = join(root, "target/release-assets");
  mkdirSync(dir, { recursive: true });
  for (const [file, data] of files) writeFileSync(join(dir, file), data);
  console.log("Verified Windows x64 release in target/release-assets");
}

const [, , command, ...args] = process.argv;
try {
  if (command === "check" && (!args.length || (args.length === 2 && args[0] === "--tag"))) {
    console.log("Checked version " + check(root, args[1]).version);
  } else if (command === "version" && args.length === 1) {
    console.log("Updated version to " + versions(root, args[0]));
  } else if (command === "key" && args.length <= 1) key(args[0]);
  else if (command === "build" && (!args.length || (args.length === 1 && args[0] === "--no-bundle"))) build(args.length === 1);
  else if (command === "mirror") {
    const local = args.includes("--local");
    const tags = args.filter(arg => arg !== "--local");
    requireValid(tags.length <= 1 && args.length - tags.length <= 1, "Invalid release command or arguments");
    await mirror({ root, local, tag: tags[0], pubkey: updater.pubkey, token: process.env.GITEE_TOKEN, githubToken: process.env.GITHUB_TOKEN });
  }
  else throw new Error("Invalid release command or arguments");
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
