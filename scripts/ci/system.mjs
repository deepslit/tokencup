// What the smoke test needs from Linux and macOS: environment, processes, screen, crash reports.
import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { family, linuxSeconds, macSeconds, processes, windows } from './checks.mjs';

const linux = process.platform === 'linux';
const command = (file, args) => execFileSync(file, args, {
  encoding: 'utf8', timeout: 15000, maxBuffer: 16 << 20, env: { ...process.env, LC_ALL: 'C' },
}).trim();

// One -o per column: macOS reads everything after the first `=` of a list as a heading.
const list = () => processes(command('ps',
  [linux ? '-e' : '-ax', ...['pid', 'ppid', 'rss', 'time', 'comm'].flatMap(column => ['-o', column + '='])]));

function seconds(row, hz) {
  // `ps` on Linux rounds CPU time to whole seconds.
  return linux ? linuxSeconds(readFileSync(`/proc/${row.pid}/stat`, 'utf8'), hz) : macSeconds(row.time);
}

export const system = {
  // A wrong GPU path in WebKitGTK is the usual reason for an exit at start.
  retryEnv: linux ? { WEBKIT_DISABLE_DMABUF_RENDERER: '1' } : undefined,

  environment(home, data) {
    // The PATH of an app opened from a desktop menu. No runner credentials or harness overrides.
    const env = {
      HOME: home, TOKENCUP_DATA_DIR: data, PATH: '/usr/bin:/bin:/usr/sbin:/sbin',
      LC_ALL: linux ? 'C.UTF-8' : 'en_US.UTF-8', RUST_BACKTRACE: '1',
    };
    const keep = linux ? ['DISPLAY', 'XAUTHORITY', 'DBUS_SESSION_BUS_ADDRESS', 'USER'] : ['USER', 'LOGNAME', 'TMPDIR'];
    for (const key of keep) if (process.env[key]) env[key] = process.env[key];
    if (linux) {
      env.GDK_BACKEND = 'x11';
      env.XDG_RUNTIME_DIR = join(home, 'runtime');
      mkdirSync(env.XDG_RUNTIME_DIR, { recursive: true, mode: 0o700 });
    }
    return env;
  },

  webkitHelpers: () => new Set(list().filter(row => row.name.startsWith('com.apple.WebKit')).map(row => row.pid)),

  sample(pid, before) {
    const hz = linux && Number(command('getconf', ['CLK_TCK']));
    return family(list(), pid, before).flatMap(row => {
      try {
        return [{ ...row, seconds: seconds(row, hz) }];
      } catch (error) {
        // A helper may exit between the two reads. The app itself must not.
        if (row.pid === pid) throw error;
        return [];
      }
    });
  },

  screenshot(file) {
    if (!linux) {
      command('screencapture', ['-x', file]);
      if (!existsSync(file)) throw Error('screencapture wrote no file');
      return 'saved';
    }
    command('import', ['-window', 'root', file]);
    return `saved, ${command('identify', ['-format', '%k', file])} colours (a blank window leaves only a few)`;
  },

  windows(file) {
    if (!linux) return undefined;
    const tree = command('xwininfo', ['-root', '-tree']);
    writeFileSync(file, tree);
    const found = windows(tree);
    return `${found.length ? found.join('\n') : 'none'}\nexpected "Tokencup" 1280x820 and "Tokencup widget" 320 wide, 56 to 168 high`;
  },

  crashReports(since, dir) {
    const reports = join(homedir(), 'Library/Logs/DiagnosticReports');
    if (linux || !existsSync(reports)) return [];
    const names = readdirSync(reports).filter(name => /tokencup/i.test(name) && statSync(join(reports, name)).mtimeMs >= since);
    for (const name of names) copyFileSync(join(reports, name), join(dir, name));
    return names;
  },
};
