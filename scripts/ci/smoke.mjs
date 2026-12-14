// node scripts/ci/smoke.mjs <label> <packaged program>   (Linux and macOS, starts the app)
// node scripts/ci/smoke.mjs --self-test                  (any system, never starts the app)
import { execFileSync } from 'node:child_process';
import { appendFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const [label, program] = process.argv.slice(2);
if (label === '--self-test') {
  execFileSync(process.execPath, ['--test', fileURLToPath(new URL('smoke.test.mjs', import.meta.url))],
    { stdio: 'inherit' });
} else if (['linux', 'darwin'].includes(process.platform) && program) {
  const [{ run }, { system }, { seed }] =
    await Promise.all(['./runner.mjs', './system.mjs', './fixtures.mjs'].map(file => import(file)));
  const { failed, report } = await run({
    label, command: [resolve(program)], out: resolve(join('diagnostics', label)), system, seed,
  });
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, report + '\n');
  else console.log(report);
  process.exitCode = failed ? 1 : 0;
} else {
  throw Error('Pass --self-test, or a label and a packaged program on Linux or macOS');
}
