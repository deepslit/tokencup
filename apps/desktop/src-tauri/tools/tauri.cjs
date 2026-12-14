// Tauri renames the desktop binary to tokencup after Cargo builds it.
// Keep that step in the target-triple directory, away from the native CLI.
const { execFileSync } = require("node:child_process");
const { run } = require("@tauri-apps/cli");
const args = process.argv.slice(2);
if (["build", "bundle"].includes(args[0]) &&
    !args.some(arg => /^(-t|--target)(=|$)/.test(arg))) {
  const host = execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (\S+)/m)[1];
  args.splice(1, 0, "--target", host);
}
run(args, "pnpm tauri").catch(error => {
  console.error(error);
  process.exitCode = 1;
});
