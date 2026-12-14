import type { ProjectRule, ProjectSuggestion } from "@tokencup/contract";
import { PROJECTS } from "./catalog";
import { hash, type MockSession } from "./generator";

/**
 * Mock of the backend's project-identity resolver (docs/design/PROJECT-IDENTITY.md):
 * cwd → raw project (repo root, worktrees folded in) → manual rules (split /
 * merge / rename / hide) → canonical project. Rules persist in localStorage.
 */

interface Raw {
  id: string;
  root: string;
  remote: string | null;
  /** cwd prefixes that belong to this raw project (root + external worktree dirs) */
  prefixes: string[];
}

const B32 = "abcdefghijklmnopqrstuvwxyz234567";
export function pid(key: string): string {
  let n = BigInt(hash(key) >>> 0) * 4294967296n + BigInt(hash(key + "#") >>> 0);
  let out = "";
  for (let i = 0; i < 12; i++) {
    out += B32[Number(n % 32n)];
    n /= 32n;
  }
  return "p_" + out;
}

const REMOTES: Record<string, string | null> = {
  "g:/code/tokencup": "github.com/dev/tokencup",
  "d:/work/storefront": "github.com/acme/storefront",
  "d:/work/atlas-api": "github.com/acme/atlas-api",
  "e:/forks/atlas-api": "github.com/dev/atlas-api",
  "d:/work/mobile-shell": "github.com/acme/mobile-shell",
  "g:/code/motion-lab": "github.com/dev/motion-lab",
  "d:/oss/glass-panel": "github.com/dev/glass-panel",
  "d:/work/infra-terraform": "gitlab.com/acme/infra-terraform",
  "d:/work/ledger-sync": "github.com/acme/ledger-sync",
  "f:/render-cli": "github.com/dev/render-cli",
};

const RAW: Raw[] = [
  ...PROJECTS.filter((p) => p.path !== "__unknown__").map((p) => p.path),
  "e:/forks/atlas-api",
  "g:/code/motion-lab/examples/thread-weave",
].map((root) => {
  const name = root.split("/").pop()!;
  const ownWt = !root.startsWith("e:/forks") && !root.includes("/examples/");
  return { id: pid(root), root, remote: REMOTES[root] ?? null, prefixes: ownWt ? [root, `g:/${name}-wt`] : [root] };
});

export const under = (path: string, prefix: string) => path === prefix || path.startsWith(prefix + "/");
export const normPath = (p: string) =>
  p
    .trim()
    .replace(/^\\\\\?\\/, "")
    .replace(/\\/g, "/")
    .replace(/\/+$/, "")
    .toLowerCase();

// ── rules ───────────────────────────────────────────────────────────────────
const KEY = "tokencup.mock.projectRules";
let rules: ProjectRule[] = JSON.parse(localStorage.getItem(KEY) ?? "[]");
let version = 0;
const cache = new Map<string, Canon | null>();

function save() {
  localStorage.setItem(KEY, JSON.stringify(rules));
  version++;
  cache.clear();
  canonCache = null;
}
const ruleId = () => "r_" + Date.now().toString(36) + Math.random().toString(36).slice(2, 6);

export function getRules(): ProjectRule[] {
  return rules;
}
type RuleBody = ProjectRule extends infer R ? (R extends { id: string } ? Omit<R, "id"> : never) : never;
export function addRule(r: RuleBody): ProjectRule {
  const rule = { ...r, id: ruleId() } as ProjectRule;
  // rename replaces an earlier rule for the same project; hide appends, as the backend does (the latest applies)
  if (rule.kind === "rename") {
    const target = canonicalId(rule.projectId);
    rules = rules.filter((x) => !(x.kind === rule.kind && canonicalId(x.projectId) === target));
  }
  rules = [...rules, rule];
  save();
  return rule;
}
export function deleteRule(id: string): boolean {
  const before = rules.length;
  rules = rules.filter((r) => r.id !== id);
  if (rules.length === before) return false;
  save();
  return true;
}
export const rulesVersion = () => version;

// ── resolution ──────────────────────────────────────────────────────────────
interface RawHit {
  id: string;
  root: string;
  remote: string | null;
}

function rawOf(cwd: string): RawHit | null {
  if (cwd.includes("/appdata/local/temp/")) return null;
  const split = rules
    .filter((r): r is Extract<ProjectRule, { kind: "split" }> => r.kind === "split" && under(cwd, r.path))
    .sort((a, b) => b.path.length - a.path.length)[0];
  if (split) return { id: pid("split:" + split.path), root: split.path, remote: null };
  let best: { raw: Raw; len: number } | null = null;
  for (const raw of RAW) for (const p of raw.prefixes) if (under(cwd, p) && (!best || p.length > best.len)) best = { raw, len: p.length };
  if (best) return { id: best.raw.id, root: best.raw.root, remote: best.raw.remote };
  return { id: pid(cwd), root: cwd, remote: null };
}

/** merged ids → surviving id (first id of the merge rule; chains resolve) */
export function canonicalId(id: string): string {
  const alias = new Map<string, string>();
  const find = (x: string): string => {
    let y = x;
    for (let i = 0; i < 32 && alias.has(y); i++) y = alias.get(y)!;
    return y;
  };
  for (const r of rules) {
    if (r.kind !== "merge" || r.projectIds.length < 2) continue;
    const head = find(r.projectIds[0]);
    for (const o of r.projectIds.slice(1)) {
      const t = find(o);
      if (t !== head) alias.set(t, head);
    }
  }
  return find(id);
}

export interface Canon {
  id: string;
  name: string;
  rootPath: string;
  remote: string | null;
  hidden: boolean;
}

let canonCache: Map<string, Canon> | null = null;
const rawInfo = new Map<string, RawHit>();

/** Every canonical project the resolver knows about (raw roots + split subtrees), with display names. */
export function canonProjects(): Map<string, Canon> {
  if (canonCache) return canonCache;
  for (const r of RAW) rawInfo.set(r.id, { id: r.id, root: r.root, remote: r.remote });
  for (const r of rules) if (r.kind === "split") rawInfo.set(pid("split:" + r.path), { id: pid("split:" + r.path), root: r.path, remote: null });
  const out = new Map<string, Canon>();
  for (const raw of rawInfo.values()) {
    const id = canonicalId(raw.id);
    if (out.has(id)) continue;
    const head = rawInfo.get(id) ?? raw;
    out.set(id, { id, name: "", rootPath: head.root, remote: head.remote, hidden: false });
  }
  // names: rename › merge name › remote repo › folder; duplicates get a parent-folder suffix
  const base = (c: Canon) => (c.remote ? c.remote.split("/").pop()! : c.rootPath.split("/").pop()!);
  const counts = new Map<string, number>();
  for (const c of out.values()) counts.set(base(c), (counts.get(base(c)) ?? 0) + 1);
  for (const c of out.values()) {
    const b = base(c);
    const parent = c.rootPath.split("/").slice(-2, -1)[0];
    c.name = (counts.get(b) ?? 0) > 1 && parent ? `${b} (${parent})` : b;
  }
  for (const r of rules) {
    if (r.kind === "merge" && r.name) {
      const c = out.get(canonicalId(r.projectIds[0]));
      if (c) c.name = r.name;
    }
  }
  for (const r of rules) {
    const c = r.kind === "rename" || r.kind === "hide" ? out.get(canonicalId(r.projectId)) : undefined;
    if (!c) continue;
    if (r.kind === "rename") c.name = r.name;
    if (r.kind === "hide") c.hidden = r.hidden;
  }
  canonCache = out;
  return out;
}

export function resolve(cwd: string | null): Canon | null {
  if (!cwd) return null;
  const hit = cache.get(cwd);
  if (hit !== undefined) return hit;
  const raw = rawOf(cwd);
  let res: Canon | null = null;
  if (raw) {
    if (!rawInfo.has(raw.id)) {
      rawInfo.set(raw.id, raw);
      canonCache = null;
    }
    res = canonProjects().get(canonicalId(raw.id)) ?? null;
  }
  cache.set(cwd, res);
  return res;
}

export const projectOf = (s: MockSession) => resolve(s.cwd);

export function suggestions(): ProjectSuggestion[] {
  const all = [...canonProjects().values()];
  const out: ProjectSuggestion[] = [];
  const folder = (c: Canon) => c.rootPath.split("/").pop()!;
  for (let i = 0; i < all.length; i++)
    for (let j = i + 1; j < all.length; j++) {
      const [a, b] = [all[i], all[j]];
      if (under(b.rootPath, a.rootPath) || under(a.rootPath, b.rootPath)) {
        const [outer, inner] = under(b.rootPath, a.rootPath) ? [a, b] : [b, a];
        out.push({ projectIds: [outer.id, inner.id], kind: "nested", reason: `${inner.rootPath} is inside ${outer.rootPath}` });
      } else if (folder(a) === folder(b)) {
        out.push({ projectIds: [a.id, b.id], kind: "same_name", reason: `Both folders are named "${folder(a)}": ${a.rootPath}, ${b.rootPath}` });
      }
    }
  return out;
}
