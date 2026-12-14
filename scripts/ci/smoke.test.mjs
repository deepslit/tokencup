import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  differences, expected, family, linuxSeconds, macSeconds, processes, readLog, smokeReport, stepReport, tail, usage,
  windows,
} from './checks.mjs';
import { layout, seed } from './fixtures.mjs';
import { run } from './runner.mjs';

test('all collectors have distinct relative inputs and native IDE roots', () => {
  for (const [platform, root] of [
    ['darwin', 'Library/Application Support'], ['linux', '.local/share'], ['win32', 'AppData/Local'],
  ]) {
    const files = layout(platform);
    const paths = Object.values(files);
    assert.equal(new Set(paths).size, paths.length);
    assert.deepEqual([...new Set(Object.keys(files).map(key => key.split('/')[0]))].sort(),
      Object.keys(expected).sort());
    for (const path of paths) assert.doesNotMatch(path, /^\/|:|\\|\.\./);
    assert.ok(files['codebuddy_ide/conversation.json'].startsWith(root + '/CodeBuddyExtension/Data/'));
  }
});

test('every fixture can be written to a home folder', async t => {
  const home = mkdtempSync(join(tmpdir(), 'tokencup-seed-'));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  await seed(home);
  for (const path of Object.values(layout(process.platform))) assert.ok(readFileSync(join(home, path)).length, path);
});

test('partial import, changed token counts and unexpected sources are named', () => {
  assert.deepEqual(differences(expected), []);
  const { kimi, ...rest } = expected;
  assert.deepEqual(differences(rest), [`kimi expected [${kimi}], got nothing`]);
  assert.equal(differences({ ...rest, kimi: [kimi[0], kimi[1], 0], extra: [1, 1, 1] }).length, 2);
});

test('Linux uses only utime and stime even with parentheses in comm', () => {
  assert.equal(linuxSeconds('9 (some ) app) S 1 2 3 4 5 6 7 8 9 10 125 25 999 999', 100), 1.5);
  assert.throws(() => linuxSeconds('9 (short) S', 100));
});

test('macOS ps CPU time includes hundredths and optional hours or days', () => {
  assert.equal(macSeconds('  0:01.05'), 1.05);
  assert.equal(macSeconds('02:03:04'), 7384);
  assert.equal(macSeconds('1-00:00:00'), 86400);
  assert.throws(() => macSeconds(''));
});

test('the app family has descendants and only new WebKit helpers', () => {
  const rows = processes([
    '  10     1  2048   0:01.00 /Apps/Tokencup.app/Contents/MacOS/tokencup',
    '  11    10  1024   0:00.50 WebKitWebProcess',
    '  12    11  1024   0:00.50 bwrap',
    '  20     1  1024   0:00.10 /System/Web Kit/com.apple.WebKit.GPU',
    '  21     1  1024   0:00.10 /System/Web Kit/com.apple.WebKit.WebContent',
    '  30     1  1024   0:00.10 other',
    '',
  ].join('\n'));
  assert.equal(rows.length, 6);
  assert.deepEqual(family(rows, 10, new Set([20])).map(row => row.pid), [10, 11, 12, 21]);
});

test('CPU is a delta over elapsed wall time, with no pass threshold', () => {
  const row = (pid, name, seconds) => ({ pid, name, seconds, rssKiB: 1024 });
  const lines = usage([row(1, 'app', 1), row(2, 'web', 2)], [row(1, 'app', 1.1), row(2, 'web', 32), row(3, 'new', 9)], 20000);
  assert.deepEqual(lines, ['app 0.50% CPU, 1 MiB', 'web 150.00% CPU, 1 MiB', 'together 150.50% CPU, 2 MiB']);
  assert.throws(() => usage([row(1, 'app', 2)], [row(1, 'app', 1)], 20000));
  assert.throws(() => usage([], [row(1, 'app', 1)], 20000));
});

test('app errors and crashes count, toolkit messages and warnings are only shown', () => {
  const log = readLog([
    '[2026-12-14][08:00:00][tokencup][INFO] 0 traversal [ERROR] lines',
    '[2026-12-14][08:00:00][tokencup][\x1b[33mWARN\x1b[0m] no tray',
    '[2026-12-14][08:00:00][tokencup][\x1b[31mERROR\x1b[0m] db',
    '(tokencup:1): Gtk-CRITICAL **: assertion failed', '',
    "thread 'main' panicked at src/x.rs:1:1", 'dyld[1]: Library not loaded: x',
  ].join('\n'));
  assert.equal(log.errors.length, 3);
  assert.equal(log.warnings.length, 1);
  assert.equal(log.system.length, 1);
});

test('only our own titled windows are listed', () => {
  assert.deepEqual(windows([
    '     0x1800007 "Tokencup": ("tokencup" "Tokencup")  1280x820+0+0  +160+90',
    '        0x1800008 (has no name): ()  1x1+-1+-1  +159+89',
    '     0x1800020 "Tokencup widget": ("tokencup" "Tokencup")  320x168+0+0  +-4+10',
    '     0x1800001 "tokencup": ("tokencup" "Tokencup")  10x10+10+10  +10+10',
  ].join('\n')), ['"Tokencup" 1280x820 at 160,90', '"Tokencup widget" 320x168 at -4,10']);
});

test('the summary names failures and keeps logs inside their block', () => {
  const report = smokeReport('deb', [
    { name: 'Starts', status: 'FAIL', detail: 'a|b\nc' }, { name: 'Windows', status: 'info' },
  ], [{ title: 'Log', text: 'x\n```\ny' }, { title: 'Empty', text: '\n' }]);
  assert.match(report, /^### deb failed: Starts\n/);
  assert.match(report, /\| Starts \| FAIL \| a\\\|b<br>c \|/);
  assert.equal(report.match(/```/g).length, 2);
  assert.doesNotMatch(report, /Empty/);
  assert.match(smokeReport('deb', [{ name: 'Starts', status: 'pass' }]), /^### deb passed\n/);
});

test('failed workflow steps are named with the end of their log', () => {
  const steps = { build: { outcome: 'failure' }, deb: { outcome: 'skipped' }, tools: { outcome: 'success' }, setup: { outcome: 'failure' } };
  const report = stepReport(steps, id => id === 'build' ? `${'x\n'.repeat(60)}last line\n` : '');
  assert.match(report, /^### Failed steps: build, setup\n/);
  assert.match(report, /last line\n```/);
  assert.match(report, /`setup` left no log file/);
  assert.ok(report.split('\n').length < 55);
  assert.match(stepReport({ build: { outcome: 'success' } }), /No step failed/);
  assert.equal(tail('a\nb\nc\n', 2), 'b\nc');
});

// The whole sequence against fake-app.mjs, with short waits.
async function smoke(t, fault, system = {}) {
  const out = mkdtempSync(join(tmpdir(), 'tokencup-out-'));
  t.after(() => rmSync(out, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }));
  const outcome = await run({
    label: fault ?? 'good', out,
    command: [process.execPath, '--no-warnings', fileURLToPath(new URL('fake-app.mjs', import.meta.url))],
    seed: home => {
      mkdirSync(home, { recursive: true });
      writeFileSync(join(home, 'rows.json'), JSON.stringify(expected));
    },
    times: { start: 3000, import: 3000, quiet: 100, sample: 100, exit: 3000, retry: 3000 },
    system: {
      environment: (home, data) => ({ ...process.env, HOME: home, TOKENCUP_DATA_DIR: data, FAKE: fault ?? '' }),
      webkitHelpers: () => new Set(),
      sample: pid => [{ pid, name: 'fake', seconds: 1, rssKiB: 1024 }],
      screenshot: () => { throw Error('no screen'); },
      windows: () => undefined,
      crashReports: () => [],
      ...system,
    },
  });
  const status = Object.fromEntries(outcome.results.map(result => [result.name, result.status]));
  const failures = outcome.results.filter(result => result.status === 'FAIL').map(result => result.name);
  assert.equal(outcome.failed, failures.length > 0);
  return { ...outcome, status, failures, out };
}

test('smoke: a good app passes, and a missing screen is only a warning', async t => {
  const { results, failures, status, out } = await smoke(t);
  assert.deepEqual(failures, [], JSON.stringify(results));
  assert.equal(status['Screen at the end'], 'warning');
  assert.equal(status['Starts again with the data still there'], 'pass');
  assert.match(readFileSync(join(out, 'logs', 'tokencup.log'), 'utf8'), /started/);
});

test('smoke: a crash at start is one clear failure, and the rest says it did not run', async t => {
  const { failures, status, report } = await smoke(t, 'crash');
  assert.deepEqual(failures, ['Starts', 'Logs no errors']);
  assert.equal(status['Ends on SIGTERM'], 'not run');
  assert.match(report, /exited by itself \(code 101\)/);
  assert.match(report, /End of the app output[\s\S]*panicked/);
});

test('smoke: a start that needs the workaround still fails but runs the other checks', async t => {
  const { failures, status } = await smoke(t, 'gpu', { retryEnv: { WORKAROUND: '1' } });
  assert.deepEqual(failures, ['Starts', 'Logs no errors']);
  assert.equal(status['Starts again with the data still there'], 'pass');
});

for (const [fault, name] of [
  ['partial', 'Imports all synthetic events'],
  ['twice', 'A second start uses the running app'],
  ['error', 'Logs no errors'],
  ['lost', 'Starts again with the data still there'],
]) {
  test(`smoke: ${fault} fails only "${name}"`, async t => {
    const { failures, results } = await smoke(t, fault);
    assert.deepEqual(failures, [name], JSON.stringify(results));
  });
}
