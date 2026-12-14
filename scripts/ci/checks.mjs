// Pure parts of the packaged-app smoke test. They run on every system, see smoke.test.mjs.

// requests, uncached input and output after the collectors merge duplicate records.
// Daily rollups survive detail retention, including the older SQLite fixtures.
export const expected = {
  antigravity: [1, 9, 21],
  claude: [1, 0, 8],
  codebuddy: [2, 300, 47],
  codebuddy_ide: [2, 400, 57],
  codex: [1, 2, 5],
  copilot: [2, 35242, 170],
  dsh: [1, 100, 50],
  gemini: [1, 100, 50],
  grokbuild: [5, 520, 65],
  kimi: [2, 21, 49],
  mcode: [3, 12, 27],
  omp: [2, 7, 3],
  opencode: [4, 3593, 803],
  pi: [5, 37, 37],
  qoder: [4, 140, 20],
  workbuddy: [2, 600, 44],
  zcode: [4, 700, 101],
};

export function differences(actual, wanted = expected) {
  const show = value => value ? `[${value}]` : 'nothing';
  return [...new Set([...Object.keys(wanted), ...Object.keys(actual)])]
    .filter(key => JSON.stringify(actual[key]) !== JSON.stringify(wanted[key]))
    .map(key => `${key} expected ${show(wanted[key])}, got ${show(actual[key])}`);
}

// `[date][time][target][LEVEL] message`, written by tauri-plugin-log.
const APP_LINE = /^\[[^\]]+\]\[[^\]]+\]\[[^\]]+\]\[(\w+)\] /;
const CRASH = /panicked at|error while loading shared libraries|symbol lookup error|dyld\[|Segmentation fault/;

/** Sort log lines into app errors, app warnings and messages from GTK, WebKit or the loader. */
export function readLog(text) {
  const found = { errors: [], warnings: [], system: [] };
  for (const line of text.replace(/\x1b\[[0-9;]*m/g, '').split(/\r?\n/)) {
    const level = APP_LINE.exec(line)?.[1];
    if (level === 'ERROR' || CRASH.test(line)) found.errors.push(line);
    else if (level === 'WARN') found.warnings.push(line);
    else if (!level && line.trim()) found.system.push(line);
  }
  return found;
}

export function tail(text, lines) {
  return text.trimEnd().split(/\r?\n/).slice(-lines).join('\n');
}

export function linuxSeconds(stat, hz) {
  // Field 2 (comm) may contain spaces and closing parentheses.
  const fields = stat.slice(stat.lastIndexOf(')') + 1).trim().split(/\s+/);
  const seconds = (Number(fields[11]) + Number(fields[12])) / hz;
  if (!stat.includes(')') || !Number.isFinite(seconds) || !(hz > 0)) throw Error('Invalid proc stat');
  return seconds;
}

export function macSeconds(time) {
  const parts = /^(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)$/.exec(time.trim());
  if (!parts) throw Error('Invalid ps time');
  const [, days = 0, hours = 0, minutes, seconds] = parts;
  return days * 86400 + hours * 3600 + minutes * 60 + Number(seconds);
}

/** Rows of `ps` with pid, ppid, rss, time and comm, without a heading. The command may contain spaces. */
export function processes(ps) {
  return ps.split('\n').flatMap(line => {
    const row = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(.+?)\s*$/.exec(line);
    return row ? [{ pid: +row[1], ppid: +row[2], rssKiB: +row[3], time: row[4], name: row[5].split('/').pop() }] : [];
  });
}

/**
 * The app, its descendants, and WebKit helpers that were not there before it started.
 * macOS starts those through launchd, so they are not children of the app.
 */
export function family(rows, pid, before = new Set()) {
  const ids = new Set([pid]);
  for (let size = 0; size !== ids.size;) {
    size = ids.size;
    for (const row of rows) if (ids.has(row.ppid)) ids.add(row.pid);
  }
  return rows.filter(row => ids.has(row.pid) ||
    row.name.startsWith('com.apple.WebKit') && !before.has(row.pid));
}

/** One line per process that was there for the whole sample, then the totals. */
export function usage(start, end, elapsedMs) {
  if (!(elapsedMs > 0)) throw Error('Invalid process sample');
  const rows = end.flatMap(now => {
    const old = start.find(row => row.pid === now.pid);
    return old ? [{ name: now.name, cpu: (now.seconds - old.seconds) * 100000 / elapsedMs, mib: now.rssKiB / 1024 }] : [];
  });
  if (!rows.length || rows.some(row => !(row.cpu >= 0) || !(row.mib > 0))) throw Error('Invalid process sample');
  const show = ({ name, cpu, mib }) => `${name} ${cpu.toFixed(2)}% CPU, ${mib.toFixed(0)} MiB`;
  const sum = key => rows.reduce((total, row) => total + row[key], 0);
  const lines = rows.map(show);
  if (rows.length > 1) lines.push(show({ name: 'together', cpu: sum('cpu'), mib: sum('mib') }));
  return lines;
}

/** Our windows in `xwininfo -root -tree` output: title, size and position on the screen. */
export function windows(tree) {
  return [...tree.matchAll(/^\s*0x[\da-f]+ "(Tokencup[^"]*)".*?(\d+)x(\d+)\+\S*\s+\+(-?\d+)\+(-?\d+)/gm)]
    .map(([, title, width, height, x, y]) => `"${title}" ${width}x${height} at ${x},${y}`);
}

const cell = text => String(text).replaceAll('|', '\\|').replace(/\r?\n/g, '<br>');
const fence = text => '```\n' + text.replaceAll('```', "'''") + '\n```';

/** The smoke test's part of the job summary. */
export function smokeReport(label, results, logs = []) {
  const failed = results.filter(result => result.status === 'FAIL');
  const title = failed.length ? `failed: ${failed.map(result => result.name).join(', ')}` : 'passed';
  return [
    `### ${label} ${title}`, '',
    '| Check | Result | Detail |', '|---|---|---|',
    ...results.map(({ name, status, detail }) => `| ${cell(name)} | ${status} | ${cell(detail ?? '')} |`), '',
    ...logs.filter(log => log.text.trim()).flatMap(log => [
      `<details><summary>${log.title}</summary>`, '', fence(log.text), '', '</details>', '']),
  ].join('\n');
}

/** Names the failed workflow steps (the `steps` context as JSON) with the end of their logs. */
export function stepReport(steps, readStepLog) {
  const failed = Object.entries(steps).filter(([, step]) => step.outcome === 'failure').map(([id]) => id);
  if (!failed.length) return '### No step failed\n';
  return [`### Failed steps: ${failed.join(', ')}`, '', ...failed.flatMap(id => {
    const log = readStepLog(id);
    return log ? [`End of \`${id}.log\`:`, '', fence(tail(log, 40)), ''] : [`\`${id}\` left no log file.`, ''];
  })].join('\n');
}
