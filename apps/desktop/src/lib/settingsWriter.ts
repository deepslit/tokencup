import type { AppSettings, Subscription } from "@tokencup/contract";

type Patch = Partial<AppSettings>;
type Edit = { base: AppSettings | undefined; patch: Patch };
type Pending = Edit & { done: (saved: boolean) => void };
type Transport = {
  read: () => Promise<AppSettings>;
  write: (settings: AppSettings, base: AppSettings) => Promise<AppSettings>;
  // Optimistic data lives only in the view. Only the backend may refresh the cold-start snapshot.
  render: (settings: AppSettings) => void;
  committed: (settings: AppSettings, previous?: AppSettings) => void;
};

const same = (a: unknown, b: unknown) => Object.is(a, b) || JSON.stringify(a) === JSON.stringify(b);
const record = (v: unknown): v is Record<string, unknown> => v != null && typeof v === "object" && !Array.isArray(v);

function mergePlans(base: Subscription[], wanted: Subscription[], current: Subscription[]) {
  const before = new Map(base.map((s) => [s.id, s]));
  const after = new Map(wanted.map((s) => [s.id, s]));
  const merged: Subscription[] = [];
  for (const plan of current) {
    const old = before.get(plan.id);
    const next = after.get(plan.id);
    if (!old) merged.push(plan); // auto-detected or added by another window
    else if (next) merged.push(merge(old, next, plan) as Subscription);
    after.delete(plan.id);
  }
  // A concurrently removed subscription must not reappear on a label or price edit.
  for (const plan of after.values()) if (!before.has(plan.id)) merged.push(plan);
  return merged;
}

/** Replay only fields changed by a control, not every field captured by its render closure. */
function merge(base: unknown, wanted: unknown, current: unknown, key?: string): unknown {
  if (same(base, wanted)) return current;
  if (same(current, base) || same(current, wanted)) return wanted;
  if (record(wanted) && record(current)) {
    const old = record(base) ? base : {};
    const next = { ...current };
    for (const k of Object.keys(old)) if (!Object.hasOwn(wanted, k)) delete next[k];
    for (const [k, v] of Object.entries(wanted)) {
      if (!same(old[k], v)) next[k] = merge(old[k], v, current[k], k);
    }
    return next;
  }
  if (Array.isArray(wanted) && Array.isArray(current)) {
    const old = Array.isArray(base) ? base : [];
    if (key === "subscriptions") return mergePlans(old, wanted, current);
    if ([...old, ...wanted, ...current].every((v) => typeof v === "string")) {
      const removed = new Set(old.filter((v) => !wanted.includes(v)));
      return [...new Set([...current.filter((v) => !removed.has(v)), ...wanted.filter((v) => !old.includes(v))])];
    }
  }
  return wanted;
}

export function replaySettings(current: AppSettings, { base, patch }: Edit): AppSettings {
  if (!base) return { ...current, ...patch };
  const result = { ...current };
  for (const key of Object.keys(patch) as (keyof AppSettings)[]) {
    Object.assign(result, { [key]: merge(base[key], patch[key], current[key], key) });
  }
  return result;
}

// Compare the same successful edits with and without the failed drafts.
// Their difference contains only the fields still waiting for a retry, even
// when the UI submits whole nested objects (widget, plans, account labels).
function remainingEdits(confirmed: AppSettings, failed: Edit[], saved: Edit[]): Edit[] {
  const base = saved.reduce(replaySettings, confirmed);
  const draft = saved.reduce(replaySettings, failed.reduce(replaySettings, confirmed));

  // Editing a plan after its removal failed means keeping it. Do not let
  // retry delete it or silently suppress its future auto-detection.
  for (const edit of saved) {
    if (!edit.patch.subscriptions) continue;
    const previous = new Map(edit.base?.subscriptions?.map((plan) => [plan.id, plan]));
    for (const plan of edit.patch.subscriptions) {
      if (same(previous.get(plan.id), plan) || draft.subscriptions.some((s) => s.id === plan.id)) continue;
      const at = base.subscriptions.findIndex((s) => s.id === plan.id);
      if (at < 0) continue;
      draft.subscriptions = [...draft.subscriptions];
      draft.subscriptions.splice(at, 0, base.subscriptions[at]);
      if (!base.dismissedPlans?.includes(plan.id) && draft.dismissedPlans?.includes(plan.id)) {
        const ids = draft.dismissedPlans.filter((id) => id !== plan.id);
        draft.dismissedPlans = ids.length || base.dismissedPlans?.length ? ids : base.dismissedPlans;
      }
    }
  }

  const keys = new Set(failed.flatMap(({ patch }) => Object.keys(patch) as (keyof AppSettings)[]));
  const pending = [...keys].filter((key) => !same(draft[key], base[key]));
  return pending.length ? [{ base, patch: Object.fromEntries(pending.map((key) => [key, draft[key]])) }] : [];
}

export function createSettingsWriter(api: Transport) {
  let confirmed: AppSettings | undefined;
  let reading: Promise<void> | undefined;
  const queue: Pending[] = [];
  let running = false;
  let failed: Edit[] = [];
  let status = { saving: false, failed: false };
  const listeners = new Set<() => void>();
  const publish = () => {
    const saving = queue.length > 0;
    if (status.saving === saving && status.failed === !!failed.length) return;
    status = { saving, failed: !!failed.length };
    listeners.forEach((cb) => cb());
  };
  const accept = (saved: AppSettings) => {
    if (same(confirmed, saved)) return;
    const previous = confirmed;
    confirmed = saved;
    api.committed(saved, previous);
  };
  const visible = () => confirmed && queue.reduce(replaySettings, confirmed);
  const render = () => {
    const value = visible();
    if (value) api.render(value);
    publish();
  };
  async function read() {
    if (!reading) {
      const before = confirmed;
      reading = api.read().then((saved) => {
        if (before === confirmed) accept(saved);
      }).finally(() => { reading = undefined; });
    }
    await reading;
    return visible()!;
  }
  async function persist(batch: Pending[]) {
    if (!confirmed) await read();
    for (let attempt = 0; ; attempt++) {
      const base = confirmed!;
      const next = batch.reduce(replaySettings, base);
      if (same(base, next)) return;
      try {
        const saved = await api.write(next, base);
        // The settings event can precede the IPC response. Don't let a delayed
        // response undo a newer tray command, plan detection or another window.
        if (confirmed !== base && !same(saved, confirmed)) await read();
        else accept(saved);
        return;
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (message !== "settings_conflict" || attempt >= 2) throw error;
        await read();
      }
    }
  }
  // Edits in one turn share a write. During a slow write, later edits keep
  // rendering immediately, then commit as a single rebased batch.
  async function drain() {
    while (queue.length) {
      const batch = queue.slice();
      let ok = false;
      try {
        await persist(batch);
        ok = true;
      } catch {
        failed.push(...batch.map(({ base, patch }) => ({ base, patch })));
      }
      queue.splice(0, batch.length);
      if (ok && confirmed && failed.length) failed = remainingEdits(confirmed, failed, batch);
      render();
      batch.forEach((edit) => edit.done(ok));
    }
    running = false;
  }
  function save(patch: Patch, base = visible()) {
    const result = new Promise<boolean>((done) => queue.push({ base, patch, done }));
    render();
    if (!running) {
      running = true;
      queueMicrotask(() => void drain());
    }
    return result;
  }
  return {
    read,
    save,
    receive(saved: AppSettings) { accept(saved); render(); },
    getStatus: () => status,
    subscribe(cb: () => void) {
      listeners.add(cb);
      return () => { listeners.delete(cb); };
    },
    dismiss() { failed = []; publish(); },
    retry() {
      if (running) return;
      const edits = failed;
      failed = [];
      for (const { base, patch } of edits) void save(patch, base);
    },
  };
}
