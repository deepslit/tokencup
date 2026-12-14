// Sample logs for comparing trackers. Every app reads the same text.
// node logs.mjs seed <home>            about a month of Claude Code and Codex use
// node logs.mjs live <home> <seconds>  12 sessions add one request every 5 seconds
import { appendFileSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

const DAY = 86_400_000;
const CLAUDE = 150, CODEX = 80, REQUESTS = 100;
const words = 'read the parser again and keep every request in one place so the totals match what was sent before '.repeat(24);
const id = (kind, n) => `${kind}0000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const iso = ms => new Date(ms).toISOString();
const lines = rows => rows.map(row => JSON.stringify(row) + '\n').join('');
const project = n => `C:\\work\\project-${n % 12}`;

function claude(session, seq, at) {
  const key = `${session}_${seq}`;
  const base = {
    isSidechain: false, userType: 'external', cwd: project(session), sessionId: id(1, session),
    version: '2.1.300', gitBranch: 'main',
  };
  return [
    { ...base, type: 'user', uuid: `u-${key}`, parentUuid: seq ? `a-${session}_${seq - 1}` : null, timestamp: iso(at),
      message: { role: 'user', content: `Request ${key}: ${words.slice(0, 1200)}` } },
    { ...base, type: 'assistant', uuid: `a-${key}`, parentUuid: `u-${key}`, timestamp: iso(at + 8000), requestId: `req_${key}`,
      message: { id: `msg_${key}`, type: 'message', role: 'assistant', model: 'claude-sonnet-4-5-20250929',
        content: [{ type: 'text', text: words.slice(0, 2000) }], stop_reason: 'end_turn', stop_sequence: null,
        usage: { input_tokens: 12 + seq, cache_creation_input_tokens: 900, cache_read_input_tokens: 30000 + seq * 200,
          output_tokens: 400 + seq, service_tier: 'standard' } } },
  ];
}

function codexHead(session, at) {
  return [{ timestamp: iso(at), type: 'session_meta', payload: { id: id(2, session), timestamp: iso(at),
    cwd: project(session), originator: 'codex_cli_rs', cli_version: '0.150.0', source: 'cli', model_provider: 'openai' } }];
}

function codex(session, seq, at) {
  const last = { input_tokens: 30000, cached_input_tokens: 28000, output_tokens: 500, reasoning_output_tokens: 100, total_tokens: 30500 };
  const total = Object.fromEntries(Object.entries(last).map(([name, n]) => [name, n * (seq + 1)]));
  return [
    { timestamp: iso(at), type: 'turn_context', payload: { turn_id: `t-${session}-${seq}`, cwd: project(session),
      approval_policy: 'on-request', model: 'gpt-5.1-codex', effort: 'medium', summary: 'auto' } },
    { timestamp: iso(at + 1000), type: 'response_item', payload: { type: 'message', role: 'user',
      content: [{ type: 'input_text', text: `Request ${session}-${seq}: ${words.slice(0, 1200)}` }] } },
    { timestamp: iso(at + 8000), type: 'response_item', payload: { type: 'message', role: 'assistant',
      content: [{ type: 'output_text', text: words.slice(0, 2000) }] } },
    { timestamp: iso(at + 8100), type: 'event_msg', payload: { type: 'token_count', info: {
      total_token_usage: total, last_token_usage: last, model_context_window: 272000 }, rate_limits: null } },
  ];
}

const claudeFile = (home, n) => join(home, '.claude', 'projects', project(n).replace(/[:\\]/g, '-'), `${id(1, n)}.jsonl`);
const codexFile = (home, n, at) => join(home, '.codex', 'sessions', ...iso(at).slice(0, 10).split('-'),
  `rollout-${iso(at).slice(0, 19).replaceAll(':', '-')}-${id(2, n)}.jsonl`);
const write = (file, text) => { mkdirSync(dirname(file), { recursive: true }); writeFileSync(file, text); };

const [mode, home, seconds] = process.argv.slice(2);
if (mode === 'seed') {
  for (const name of ['.claude', '.codex']) rmSync(join(home, name), { recursive: true, force: true });
  const end = Date.now() - 3 * 3_600_000;
  const start = (n, count) => end - Math.floor((count - n) / count * 28 * DAY) - REQUESTS * 60_000;
  let bytes = 0;
  for (let n = 0; n < CLAUDE; n++) {
    const text = lines(Array.from({ length: REQUESTS }, (_, seq) => claude(n, seq, start(n, CLAUDE) + seq * 60_000)).flat());
    write(claudeFile(home, n), text); bytes += text.length;
  }
  for (let n = 0; n < CODEX; n++) {
    const at = start(n, CODEX);
    const text = lines([...codexHead(n, at), ...Array.from({ length: REQUESTS }, (_, seq) => codex(n, seq, at + seq * 60_000)).flat()]);
    write(codexFile(home, n, at), text); bytes += text.length;
  }
  console.log(`${CLAUDE + CODEX} sessions, ${(CLAUDE + CODEX) * REQUESTS} requests, ${(bytes / 1048576).toFixed(0)} MB`);
} else if (mode === 'live') {
  const began = Date.now();
  const files = Array.from({ length: 6 }, (_, n) => codexFile(home, 1000 + n, began));
  files.forEach((file, n) => write(file, lines(codexHead(1000 + n, began))));
  mkdirSync(dirname(claudeFile(home, 1000)), { recursive: true });
  for (let seq = 0; Date.now() - began < seconds * 1000; seq++) {
    for (let n = 0; n < 6; n++) {
      const file = claudeFile(home, 1000 + n);
      mkdirSync(dirname(file), { recursive: true });
      appendFileSync(file, lines(claude(1000 + n, seq, Date.now() - 8000)));
      appendFileSync(files[n], lines(codex(1000 + n, seq, Date.now() - 8100)));
      await sleep(5000 / 6);
    }
  }
} else throw Error('Pass seed or live');
