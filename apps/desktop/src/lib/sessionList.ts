import type { Harness } from "@tokencup/contract";

export const PAGE_SIZE = 60;
export const sessionPage = (page: number) => ({
  limit: PAGE_SIZE + 1,
  offset: page * PAGE_SIZE,
});

export function sessionWindow<T>(entries: T[], page: number) {
  const rows = entries.slice(0, PAGE_SIZE);
  const offset = sessionPage(page).offset;
  return {
    rows,
    first: rows.length ? offset + 1 : 0,
    last: offset + rows.length,
    hasNext: entries.length > PAGE_SIZE,
  };
}

interface Identity {
  harness: Harness;
  sessionId: string;
  deviceId?: string | null;
}

export function sessionKey(s: Identity) {
  return [s.harness, s.deviceId ?? "", s.sessionId].map(encodeURIComponent).join(":");
}

export function historyUrl(params: URLSearchParams, projectId: string, s?: Identity) {
  const next = new URLSearchParams({ project: projectId });
  for (const name of ["span", "sub"]) {
    const value = params.get(name);
    if (value) next.set(name, value);
  }
  if (s) {
    next.set("session", s.sessionId);
    next.set("h", s.harness);
    if (s.deviceId) next.set("device", s.deviceId);
  }
  return "/sessions?" + next;
}
