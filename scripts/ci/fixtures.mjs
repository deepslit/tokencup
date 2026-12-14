import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

export function layout(platform) {
  const base = { darwin: 'Library/Application Support', linux: '.local/share', win32: 'AppData/Local' }[platform];
  if (!base) throw new Error('Unsupported platform');
  const ide = base + '/CodeBuddyExtension/Data/account/jetbrains/scope/history/workspace';
  return {
    'antigravity/cli.jsonl': '.gemini/antigravity-cli/brain/cli/.system_generated/logs/transcript_full',
    'claude/rewritten.jsonl': '.claude/projects/demo/session-main.jsonl',
    'codebuddy/steps.jsonl': '.codebuddy/projects/demo/s1.jsonl',
    'codebuddy_ide/workspace.json': ide + '/index.json',
    'codebuddy_ide/conversation.json': ide + '/conv/index.json',
    'codebuddy_ide/prompt.json': ide + '/conv/messages/prompt.json',
    'codebuddy_ide/answer.json': ide + '/conv/messages/answer.json',
    'codex/rewritten.jsonl': '.codex/sessions/2026/11/26/rollout-demo.jsonl',
    'copilot/usage.jsonl': '.copilot/session-state/local-1/events.jsonl',
    'dsh/session.v4.jsonl': '.dsh/sessions/project/dsh-demo/session.v4.jsonl',
    'gemini/legacy.json': '.gemini/tmp/legacy/chats/session-old.json',
    'grokbuild/updates.jsonl': '.grok/sessions/demo/session-grok/updates.jsonl',
    'kimi/wire.jsonl': '.kimi-code/sessions/ws/modern/agents/main/wire.jsonl',
    'mcode/runtime-state.sql': '.minimax/v2/sqlite/runtime-state.sqlite',
    'omp/usage.jsonl': '.omp/agent/sessions/project/session.jsonl',
    'opencode/mixed.sql': '.local/share/opencode/opencode.db',
    'pi/usage-carriers.jsonl': '.pi/agent/sessions/project/session.jsonl',
    'qoder/transcript.jsonl': '.qoder/projects/demo/session.jsonl',
    'workbuddy/requests.jsonl': '.workbuddy/projects/demo/s1.jsonl',
    'zcode/usage.sql': '.zcode/cli/db/db.sqlite',
  };
}

export async function seed(home) {
  const { DatabaseSync } = await import('node:sqlite');
  for (const [source, relative] of Object.entries(layout(process.platform))) {
    const dest = join(home, relative);
    mkdirSync(dirname(dest), { recursive: true });
    const contents = readFileSync(new URL('../../fixtures/' + source, import.meta.url));
    if (source.endsWith('.sql')) {
      const db = new DatabaseSync(dest);
      try { db.exec(contents.toString()); } finally { db.close(); }
    } else {
      writeFileSync(dest, contents);
    }
  }
}
