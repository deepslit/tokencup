import { spawnSync } from "node:child_process";
import { existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { buildEnvironment, scanPaths } from "./paths.mjs";
import { assemble, bundleSources, check, checkKeyPaths, config, platformNames, publicKey, releaseBody, requireValid,
  verifyArtifact, versions } from "./core.mjs";
import { localFiles, mirror } from "./mirror.mjs";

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

const triples = { win32: "x86_64-pc-windows-msvc", darwin: "universal-apple-darwin", linux: "x86_64-unknown-linux-gnu" };
const platformOf = { win32: "windows", darwin: "macos", linux: "linux" };
// Formats Tauri builds on each system. The updater artifacts come from createUpdaterArtifacts.
const formats = { win32: "nsis", darwin: "app,dmg", linux: "appimage,deb" };
const assetDir = join(root, "target/release-assets");

// Builds this system's release files into target/release-assets with their stable names, and checks
// every updater signature. `assemble` then adds latest.json and SHA256SUMS.
function build(unsigned) {
  const release = check(root);
  const triple = triples[process.platform];
  requireValid(triple, "Build on Windows, macOS or Linux");
  const windows = process.platform === "win32";
  // The Windows build removes local paths from the program and checks that none are left. Elsewhere the
  // only builds are those of CI, whose paths name no person.
  requireValid(windows || process.env.CI, "Build macOS and Linux releases in CI");
  requireValid(windows || !unsigned, "--no-bundle is for Windows");
  if (!unsigned) {
    requireValid(updater.pubkey && updater.requireSignedVersion, "Configure a public key and requireSignedVersion first");
    publicKey(updater.pubkey);
    requireValid(process.env.TAURI_SIGNING_PRIVATE_KEY?.trim() && process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD,
      "Signing key and password required");
  }
  const target = resolve(process.env.CARGO_TARGET_DIR || join(root, "target"));
  const home = homedir();
  const paths = { home, repo: root, cargo: process.env.CARGO_HOME || join(home, ".cargo"), target };
  const env = windows ? buildEnvironment({ ...process.env, CARGO_TARGET_DIR: target }, paths)
    : { ...process.env, CARGO_TARGET_DIR: target };
  if (unsigned) {
    delete env.TAURI_SIGNING_PRIVATE_KEY;
    delete env.TAURI_SIGNING_PRIVATE_KEY_PATH;
    delete env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD;
  }
  const overlay = JSON.stringify({ bundle: { createUpdaterArtifacts: true } });
  // --ci: no prompts, and no Finder window for the disk image layout on macOS.
  const options = unsigned ? ["--no-bundle"] : ["--bundles", formats[process.platform], "--config", overlay, ...(windows ? [] : ["--ci"])];
  const run = () => spawnSync(process.execPath, [cli, "build", "--target", triple, ...options],
    { cwd: join(root, "apps/desktop"), env, stdio: "inherit" });
  let result = run();
  // macOS runners sometimes fail to create the disk image ("hdiutil: create failed - Resource busy").
  // The second build reuses the compiled program, so only the bundling runs again.
  if (result.status !== 0 && process.platform === "darwin" && !unsigned) {
    console.log("Desktop build failed; retrying once (disk image creation can fail on a busy runner)");
    result = run();
  }
  requireValid(result.status === 0, "Desktop build failed");
  if (windows) {
    const cp = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", "[Text.Encoding]::Default.CodePage"], { encoding: "utf8" });
    requireValid(cp.status === 0 && Number(cp.stdout) > 0, "Could not determine system code page");
    const exe = join(target, triple, "release/tokencup.exe");
    const hits = scanPaths(readFileSync(exe), paths, Number(cp.stdout));
    console.log("Executable local path hits: " + hits);
    requireValid(!hits, "Executable contains local build paths");
  }
  if (unsigned) return;
  const bundle = join(target, triple, "release/bundle");
  mkdirSync(assetDir, { recursive: true });
  for (const { dir, pick, to, signed } of bundleSources(platformOf[process.platform], release.version)) {
    const found = (existsSync(join(bundle, dir)) ? readdirSync(join(bundle, dir)) : []).filter(name => pick.test(name));
    requireValid(found.length === 1, "Expected one " + pick + " in bundle/" + dir + ", found " + found.length);
    const bytes = readFileSync(join(bundle, dir, found[0]));
    writeFileSync(join(assetDir, to), bytes);
    if (signed) {
      const signature = read(join(bundle, dir, found[0]) + ".sig");
      verifyArtifact(updater.pubkey, signature, bytes, release.version);
      writeFileSync(join(assetDir, to + ".sig"), signature);
    }
    console.log("Release file " + to + " (" + bytes.length + " bytes)");
  }
  console.log("Verified the " + platformOf[process.platform] + " release files in target/release-assets");
}

// Adds latest.json and SHA256SUMS to a folder of release files. Without --partial every platform must be there.
function assembleDir(dir, partial) {
  const release = check(root);
  const files = assemble(release, name => existsSync(join(dir, name)) ? readFileSync(join(dir, name)) : undefined,
    updater.pubkey, { require: partial ? [] : platformNames });
  for (const name of ["latest.json", "SHA256SUMS"]) writeFileSync(join(dir, name), files.get(name));
  const manifest = JSON.parse(files.get("latest.json"));
  console.log("Assembled " + (files.size - 2) + " files for " + Object.keys(manifest.platforms).join(", "));
  return files;
}

const [, , command, ...args] = process.argv;
try {
  if (command === "check" && (!args.length || (args.length === 2 && args[0] === "--tag"))) {
    console.log("Checked version " + check(root, args[1]).version);
  } else if (command === "version" && args.length === 1) {
    console.log("Updated version to " + versions(root, args[0]));
  } else if (command === "key" && args.length <= 1) key(args[0]);
  else if (command === "build" && (!args.length || (args.length === 1 && args[0] === "--no-bundle"))) build(args.length === 1);
  else if (command === "assemble") {
    const partial = args.includes("--partial");
    const dirs = args.filter(arg => arg !== "--partial");
    requireValid(dirs.length <= 1 && args.length - dirs.length <= 1, "Invalid release command or arguments");
    assembleDir(resolve(dirs[0] ?? assetDir), partial);
  } else if (command === "verify" && args.length <= 1) {
    // The checks the mirror makes before it copies anything, on local files.
    const { version, files } = await localFiles(resolve(args[0] ?? assetDir), updater.pubkey);
    console.log("Verified " + files.size + " files of " + version);
  } else if (command === "notes" && args.length <= 1) {
    process.stdout.write(releaseBody(JSON.parse(read(join(resolve(args[0] ?? assetDir), "latest.json")))));
  }
  else if (command === "mirror") {
    const local = args.includes("--local");
    const tags = args.filter(arg => arg !== "--local");
    requireValid(tags.length <= 1 && args.length - tags.length <= 1, "Invalid release command or arguments");
    // In Actions, warnings become annotations on the run.
    const log = line => console.log((process.env.GITHUB_ACTIONS && line.startsWith("Warning: ") ? "::warning::" : "") + line);
    await mirror({ root, local, tag: tags[0], pubkey: updater.pubkey, token: process.env.GITEE_TOKEN, githubToken: process.env.GITHUB_TOKEN, log });
  }
  else throw new Error("Invalid release command or arguments");
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
