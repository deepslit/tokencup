// Runs the packaged app through the smoke checks. A failed check never stops the next ones,
// because one CI run should tell as much as possible.
import { spawn } from 'node:child_process';
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, statSync } from 'node:fs';
import { cp } from 'node:fs/promises';
import { DatabaseSync } from 'node:sqlite';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { differences, readLog, smokeReport, tail, usage } from './checks.mjs';

const TIMES = { start: 5000, import: 90000, quiet: 40000, sample: 20000, exit: 30000, retry: 10000 };
const read = file => existsSync(file) ? readFileSync(file, 'utf8') : '';
const size = file => existsSync(file) ? statSync(file).size : 0;

class Skip extends Error {}

function withDatabase(file, query) {
  const db = new DatabaseSync(file, { readOnly: true });
  try { return query(db); } finally { db.close(); }
}

const totals = file => withDatabase(file, db => Object.fromEntries(db.prepare(
  `SELECT harness, SUM(requests) AS n, SUM(input) AS i, SUM(output) AS o FROM daily_rollups GROUP BY harness`,
).all().map(row => [row.harness, [row.n, row.i, row.o]])));

/**
 * `command` is the program and its arguments, `system` what system.mjs provides, `out` the
 * folder for logs and screenshots. Returns the results and the text for the job summary.
 */
export async function run({ label, command: [program, ...args], out, system, seed, times = {} }) {
  const limit = { ...TIMES, ...times };
  const began = Date.now();
  mkdirSync(out, { recursive: true });
  const root = mkdtempSync(join(tmpdir(), 'tokencup-'));
  const data = join(root, 'data');
  const db = join(data, 'tokencup.db');
  const appLog = join(data, 'logs', 'tokencup.log');
  const output = join(out, 'process.log');
  const results = [];
  const running = new Set();
  let app;
  let workaround = {};

  const record = (name, status, detail) => {
    results.push({ name, status, detail });
    console.log(`${label}: ${status} ${name}${detail ? ': ' + detail : ''}`);
  };
  const check = async (name, work) => {
    try {
      record(name, 'pass', await work());
      return true;
    } catch (error) {
      record(name, error instanceof Skip ? 'not run' : 'FAIL', error.message);
      return false;
    }
  };
  // Facts and pictures help a person. Missing ones do not fail the run.
  const note = async (name, work) => {
    try {
      const detail = await work();
      if (detail !== undefined) record(name, 'info', detail);
    } catch (error) {
      record(name, 'warning', error.message);
    }
  };

  const launch = (home, log) => {
    mkdirSync(home, { recursive: true });
    const fd = openSync(log, 'a');
    const child = spawn(program, args, {
      cwd: home, env: { ...system.environment(home, data), ...workaround }, stdio: ['ignore', fd, fd],
    });
    closeSync(fd);
    const it = { child, ended: undefined };
    running.add(it);
    it.done = new Promise(resolve => {
      const end = result => {
        it.ended = result;
        running.delete(it);
        resolve();
      };
      child.once('error', error => end(error.message));
      child.once('exit', (code, signal) => end(signal ?? `code ${code}`));
    });
    return it;
  };
  const wait = async (it, ms) => {
    const timer = new AbortController();
    await Promise.race([it.done, sleep(ms, undefined, { signal: timer.signal }).catch(() => {})]);
    timer.abort();
  };
  const alive = async (ms = 0) => {
    if (!app || app.gone) throw new Skip('the app was not running');
    await wait(app, ms);
    if (app.ended !== undefined) {
      app.gone = true;
      throw Error(`the app exited by itself (${app.ended})`);
    }
  };
  const kill = async it => {
    it.child.kill('SIGKILL');
    await it.done;
  };
  const stop = async () => {
    await alive();
    app.child.kill('SIGTERM');
    await wait(app, limit.exit);
    app.gone = true;
    if (app.ended === undefined) {
      await kill(app);
      throw Error(`still running ${limit.exit / 1000} s after SIGTERM`);
    }
    // Without a handler the signal ends the process. SQLite has to survive that too.
    if (!['SIGTERM', 'code 0'].includes(app.ended)) throw Error(`ended with ${app.ended}`);
    return `ended with ${app.ended}`;
  };
  const poll = async (problem, ms) => {
    const until = performance.now() + ms;
    for (let last; ;) {
      try { last = problem(); } catch (error) { last = error.message; }
      if (!last) return;
      if (performance.now() >= until) throw Error(last);
      await alive(Math.min(1000, ms));
    }
  };

  try {
    const home = join(root, 'home');
    const before = system.webkitHelpers();
    await check('Synthetic harness logs written', () => seed(home));

    const started = await check('Starts', async () => {
      app = launch(home, output);
      await alive(limit.start);
    });
    if (!started && system.retryEnv) {
      await note('Second try with ' + Object.keys(system.retryEnv), async () => {
        workaround = system.retryEnv;
        app = launch(home, join(out, 'retry.log'));
        await alive(limit.retry);
        return 'stays up, so the rest of this table used it';
      });
    }
    await check('Imports all synthetic events', async () => {
      await poll(() => existsSync(db) ? differences(totals(db)).join('\n') : 'no database', limit.import);
      return `${Object.keys(totals(db)).length} harnesses`;
    });
    await note('Screen after the import', () => system.screenshot(join(out, 'started.png')));
    await check('A second start uses the running app', async () => {
      await alive();
      const second = launch(home, join(out, 'second.log'));
      await wait(second, limit.exit);
      if (second.ended === undefined) {
        await kill(second);
        throw Error(`the second process was still running after ${limit.exit / 1000} s`);
      }
      await alive(500);
      if (second.ended !== 'code 0') throw Error(`the second process ended with ${second.ended}`);
    });
    await check(`Stays up ${(limit.quiet + limit.sample) / 1000} quiet seconds`, async () => {
      await alive(limit.quiet);
      let start;
      let at;
      await note('Process list', () => {
        start = system.sample(app.child.pid, before);
        at = performance.now();
      });
      await alive(limit.sample);
      if (start) {
        await note(`Idle use over the last ${limit.sample / 1000} s, CPU as a share of one core`, () =>
          usage(start, system.sample(app.child.pid, before), performance.now() - at).join('\n'));
      }
    });
    await note('Windows', () => system.windows(join(out, 'windows.txt')));
    await note('Screen at the end', () => system.screenshot(join(out, 'quiet.png')));
    await check('Ends on SIGTERM', stop);

    let saved;
    await check('Database is intact', () => {
      if (!existsSync(db)) throw new Skip('there was no database');
      const result = withDatabase(db, it => it.prepare('PRAGMA quick_check').get().quick_check);
      if (result !== 'ok') throw Error(String(result));
      saved = totals(db);
    });
    await check('Starts again with the data still there', async () => {
      if (!saved || !Object.keys(saved).length) throw new Skip('there was nothing to keep');
      const logged = size(appLog);
      // A home without harness logs, so that a new import can't hide lost data.
      app = launch(join(root, 'empty'), output);
      await alive(limit.start);
      // The log grows when the app opened the same data folder.
      await poll(() => size(appLog) > logged ? '' : 'the app wrote nothing to its log', limit.exit);
      await poll(() => differences(totals(db), saved).join('\n'), limit.exit);
      await stop();
    });
  } catch (error) {
    record('Smoke test script', 'FAIL', error.stack);
  } finally {
    for (const it of [...running]) await kill(it);
    if (existsSync(join(data, 'logs'))) await cp(join(data, 'logs'), join(out, 'logs'), { recursive: true });
  }

  const printed = readLog(read(output) + '\n' + read(join(out, 'second.log')) + '\n' + read(join(out, 'retry.log')));
  const logged = readLog(read(appLog));
  await check('Logs no errors', () => {
    const errors = [...new Set([...logged.errors, ...printed.errors])];
    if (errors.length) throw Error(errors.slice(0, 10).join('\n'));
    if (!size(appLog)) throw Error('the app wrote no log file');
  });
  await note('Crash reports', () => system.crashReports(began, out).join('\n') || undefined);
  // Desktop helpers started by the web view can still write here for a moment.
  try {
    rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  } catch (error) {
    console.log(`${label}: the temporary folder was left behind (${error.code})`);
  }

  const failed = results.some(result => result.status === 'FAIL');
  const report = smokeReport(label, results, [
    { title: 'Warnings in the app log', text: logged.warnings.slice(0, 30).join('\n') },
    { title: 'Messages from GTK, WebKit or the system', text: tail([...new Set(printed.system)].join('\n'), 30) },
    ...failed ? [{ title: 'End of the app output', text: tail(read(output), 40) }] : [],
  ]);
  return { results, failed, report };
}
