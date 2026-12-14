// Stands in for the packaged app in smoke.test.mjs. FAKE selects what goes wrong.
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';

const data = process.env.TOKENCUP_DATA_DIR;
const fault = process.env.FAKE;
const lock = join(data, 'pid');
const log = line => {
  mkdirSync(join(data, 'logs'), { recursive: true });
  appendFileSync(join(data, 'logs', 'tokencup.log'), `[2026-12-14][08:00:00][tokencup_desktop_lib]${line}\n`);
};
const running = () => {
  try { return existsSync(lock) && process.kill(Number(readFileSync(lock, 'utf8')), 0); } catch { return false; }
};

if (fault === 'crash' || fault === 'gpu' && !process.env.WORKAROUND) {
  console.error("thread 'main' panicked at src/main.rs:1:1");
  process.exit(101);
}
if (running() && fault !== 'twice') process.exit(0);
mkdirSync(data, { recursive: true });
writeFileSync(lock, String(process.pid));
log('[INFO] started');
if (fault === 'error') log('[ERROR] disk is full');
if (fault === 'lost') writeFileSync(join(data, 'starts'), existsSync(join(data, 'starts')) ? '2' : '1');

const db = new DatabaseSync(join(data, 'tokencup.db'));
db.exec(`CREATE TABLE IF NOT EXISTS daily_rollups(harness TEXT, requests INT, input INT, output INT)`);
if (fault === 'lost' && readFileSync(join(data, 'starts'), 'utf8') === '2') db.exec('DELETE FROM daily_rollups');
const rows = join(process.env.HOME, 'rows.json');
if (existsSync(rows)) {
  const insert = db.prepare('INSERT INTO daily_rollups VALUES (?, ?, ?, ?)');
  for (const [harness, totals] of Object.entries(JSON.parse(readFileSync(rows, 'utf8')))) {
    if (fault !== 'partial' || harness !== 'kimi') insert.run(harness, ...totals);
  }
}
db.close();
setInterval(() => {}, 1000);
