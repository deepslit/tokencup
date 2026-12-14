import type { DeviceScope } from "@tokencup/contract";

/** Only a missing IPC verb means an old binary. "database not found" is a real failure. */
export function missingCommand(error: unknown) {
  const message = error instanceof Error ? error.message : String(error);
  return /^(?:command\s+[`'"\w:.-]+\s+not found|unknown command(?:\s*:?\s+[`'"\w:.-]+)?|[\w:.-]+: not in this backend)\.?$/i.test(message.trim());
}

export async function optional<T>(read: (() => Promise<T>) | undefined): Promise<T | null> {
  if (!read) return null;
  try {
    return await read();
  } catch (error) {
    if (missingCommand(error)) return null;
    throw error;
  }
}

export const hasScope = (s?: DeviceScope | null) => !!(s?.devices.length || s?.subscription || s?.projectId || s?.model);
export function scopeKey(s?: DeviceScope | null) {
  if (!s || !hasScope(s)) return "all";
  return [[...s.devices].sort(), s.subscription ?? null, s.model ?? null, s.projectId ?? null] as const;
}
