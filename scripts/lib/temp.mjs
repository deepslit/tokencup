import { mkdirSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const repo = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

/**
 * Where scripts and their tests put temporary folders. Local runs use the repository's
 * ignored `.dev/tmp`, found from this file's own path: a TEMP variable passed through
 * the wrong code page once pointed at a garbled folder outside the repository. CI uses
 * the runner's temp folder.
 */
export function tempRoot() {
  if (process.env.CI) return tmpdir();
  const dir = join(repo, ".dev", "tmp");
  mkdirSync(dir, { recursive: true });
  return dir;
}

/** A new empty folder under {@link tempRoot}; the caller removes it. */
export const makeTemp = prefix => mkdtempSync(join(tempRoot(), prefix));
