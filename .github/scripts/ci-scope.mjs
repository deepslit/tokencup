import { execFileSync } from "node:child_process";
import { appendFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const documents = new Set([
  "README.md", "README.zh-CN.md", "CHANGELOG.md", "CHANGELOG.zh-CN.md", "CONTRIBUTING.md",
]);

export function isLight(paths) {
  return paths.length > 0 && paths.every(path =>
    documents.has(path) || path.startsWith("docs/") || path.startsWith("site/") ||
    /^scripts\/release\/[^/]+\.mjs$/.test(path));
}

export function classify(event, base, cwd = process.cwd()) {
  if (!["pull_request", "push"].includes(event) || !/^[0-9a-f]{40}$/.test(base)) return false;
  const git = (...args) => execFileSync("git", args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
  try {
    // Checkout tests the PR merge tree. Never compare a push to just its last
    // commit when the event's actual before SHA is outside our shallow fetch.
    if (event === "pull_request" && git("rev-parse", "HEAD^1").trim() !== base) return false;
    // See both sides of renames, including moves out of the application.
    const diff = git("diff", "--name-only", "--no-renames", "-z", base, "HEAD", "--");
    return isLight(diff.split("\0").filter(Boolean));
  } catch {
    console.log("Could not determine the complete diff. Running full CI.");
    return false;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const light = classify(process.env.GITHUB_EVENT_NAME, process.env.CI_BASE);
  console.log(light ? "Site, docs or release tooling only" : "Full application checks");
  appendFileSync(process.env.GITHUB_OUTPUT, `light=${light}\n`);
}
