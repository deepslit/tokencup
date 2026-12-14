import type { DeviceInfo, DeviceScope, Harness, PairingCode, SyncSettings } from "@tokencup/contract";
import { BOOT, hash, setDeviceFilter, type MockSession } from "./generator";

/**
 * Multi-device sync mock (docs/design/MULTI-DEVICE.md, contract 0.13.0): this device, a paired laptop
 * ("WORK-LAPTOP", online, synced a minute before launch) and a discovered Mac mini. Pairing works with
 * code 123456. Sessions are split by a hash: ~30 % ran on the laptop, ~12 % on the Mac mini (counted
 * only once it is paired). Dev knob `localStorage["tokencup.mock.devices"] = "issues"`: the laptop
 * reports overlapping sessions and a failed exchange.
 */
export const LOCAL_ID = "dev-local-7f3a";
const LAPTOP_ID = "dev-laptop-b41d";
const MINI_ID = "dev-mini-2c6e";
export const MOCK_CODE = "123456";

const PAIRED_KEY = "tokencup.mock.paired";
const EXTRA_KEY = "tokencup.mock.manualDevices";
const issues = () => localStorage.getItem("tokencup.mock.devices") === "issues";

const peers: Record<string, Omit<DeviceInfo, "link">> = {
  [LAPTOP_ID]: {
    id: LAPTOP_ID,
    name: "WORK-LAPTOP",
    kind: "laptop",
    online: true,
    address: "WORK-LAPTOP.local",
    appVersion: "0.13.0",
    timeZone: "Asia/Shanghai",
    fingerprint: "B41D · 8E07 · 5C9A",
  },
  [MINI_ID]: {
    id: MINI_ID,
    name: "Mac-mini",
    kind: "desktop",
    online: true,
    address: "Mac-mini.local",
    appVersion: "0.13.0",
    timeZone: "Asia/Shanghai",
    fingerprint: "2C6E · A913 · 07DF",
  },
};

/** Ids paired with this device (persisted like the real pairing store; cached, the filter runs per session). */
let pairedCache: Set<string> | null = null;
function paired(): Set<string> {
  if (pairedCache) return pairedCache;
  try {
    const raw = localStorage.getItem(PAIRED_KEY);
    pairedCache = raw ? new Set(JSON.parse(raw) as string[]) : new Set([LAPTOP_ID]);
  } catch {
    pairedCache = new Set([LAPTOP_ID]);
  }
  return pairedCache;
}
const savePaired = (s: Set<string>) => {
  pairedCache = new Set(s);
  localStorage.setItem(PAIRED_KEY, JSON.stringify([...s]));
};
// the widget window shares the pairing store
window.addEventListener("storage", (e) => {
  if (e.key === PAIRED_KEY) pairedCache = null;
});

/** Addresses added by hand (mDNS cannot see them); they show up as discovered devices. */
function manual(): Omit<DeviceInfo, "link">[] {
  try {
    return JSON.parse(localStorage.getItem(EXTRA_KEY) ?? "[]") as Omit<DeviceInfo, "link">[];
  } catch {
    return [];
  }
}

const pairedAt = new Map<string, number>([[LAPTOP_ID, BOOT - 60_000]]);

export function deviceList(sync: SyncSettings | null | undefined, now = Date.now()): DeviceInfo[] {
  const on = !!sync?.enabled;
  const p = paired();
  const local: DeviceInfo = {
    id: LOCAL_ID,
    name: sync?.deviceName?.trim() || "STUDIO-PC",
    kind: "desktop",
    link: "local",
    online: true,
    appVersion: "0.13.0",
    timeZone: "Asia/Shanghai",
    fingerprint: "7F3A · 19C2 · E04B",
  };
  const all = [...Object.values(peers), ...manual()];
  const out: DeviceInfo[] = [local];
  for (const d of all) {
    if (p.has(d.id)) {
      const since = pairedAt.get(d.id) ?? now - 60_000;
      // the laptop has a history; a device paired just now has had one first full sync
      const base = d.id === LAPTOP_ID ? 1 : 0.17;
      const kb = Math.max(1, (now - Math.max(BOOT, since)) / 60_000);
      const bad = issues() && d.id === LAPTOP_ID;
      out.push({
        ...d,
        link: "paired",
        online: on && d.online && !bad,
        // pushes at most once per 60 s while there is something new
        lastSyncMs: on ? Math.max(since, now - ((now - BOOT) % 60_000) - 60_000) : since,
        lastSeenMs: on ? now - 20_000 : since,
        bytesSent: Math.round(1.8e6 * base + kb * 3_100),
        bytesReceived: Math.round(2.4e6 * base + kb * 4_700),
        overlappingSessions: bad ? 3 : 0,
        lastError: bad ? "连接超时（对方可能已休眠）" : null,
      });
    } else if (on) {
      out.push({ ...d, link: "discovered", lastSeenMs: now - 8_000 });
    }
  }
  return out;
}

export function pairedIds(): string[] {
  return [...paired()];
}

/** Which device a mock session ran on. Live / pinned demo sessions stay on this device. */
const ofSession = new Map<string, string>();
export function deviceOfSession(s: MockSession): string {
  let d = ofSession.get(s.id);
  if (d) return d;
  const x = hash("dev:" + s.id) % 100;
  d = s.id.includes("live") ? LOCAL_ID : x < 30 ? LAPTOP_ID : x < 42 ? MINI_ID : LOCAL_ID;
  ofSession.set(s.id, d);
  return d;
}

// ── scope: the read commands run synchronously, so the filter is set for one call ──
let scoped: Set<string> | null = null;
/** 0.17.0 `scope.subscription`: the mock keeps the subscription's harnesses only (no model / account rules). */
let subHarnesses: Set<Harness> | null = null;
let harnessesOf: (subscription: string) => Harness[] | null = () => null;
export const setSubscriptionHarnesses = (f: (subscription: string) => Harness[] | null) => void (harnessesOf = f);
setDeviceFilter((s) => {
  const d = deviceOfSession(s);
  if (d !== LOCAL_ID && !paired().has(d)) return false;
  if (subHarnesses && !subHarnesses.has(s.harness)) return false;
  return !scoped || scoped.has(d);
});

export function withScope<T>(scope: (DeviceScope & { subscription?: string }) | null | undefined, fn: () => T): T {
  scoped = scope && scope.devices.length ? new Set(scope.devices) : null;
  // an unknown subscription id gives empty results, as the backend does
  subHarnesses = scope?.subscription ? new Set(harnessesOf(scope.subscription) ?? []) : null;
  try {
    return fn();
  } finally {
    scoped = null;
    subHarnesses = null;
  }
}

// ── pairing ──
let code: PairingCode | null = null;
let failures = 0;

export function startPairing(now = Date.now()): PairingCode {
  code = { code: MOCK_CODE, expiresMs: now + 120_000 };
  return code;
}
export function cancelPairing() {
  code = null;
}

export function pairDevice(a: { id?: string | null; address?: string | null; code: string }, sync: SyncSettings | null | undefined): DeviceInfo {
  if (failures >= 5) throw new Error("配对失败次数过多，请 10 分钟后再试");
  const list = deviceList(sync);
  const target = list.find((d) => d.link === "discovered" && (d.id === a.id || (!!a.address && d.address?.toLowerCase() === a.address.toLowerCase())));
  if (!target) throw new Error("找不到这台设备，请确认它已开启多设备同步");
  if (a.code.trim() !== MOCK_CODE) {
    failures++;
    throw new Error(`配对码不正确（还可再试 ${5 - failures} 次）`);
  }
  failures = 0;
  const p = paired();
  p.add(target.id);
  savePaired(p);
  pairedAt.set(target.id, Date.now());
  return deviceList(sync).find((d) => d.id === target.id)!;
}

export function unpairDevice(id: string): boolean {
  const p = paired();
  const had = p.delete(id);
  savePaired(p);
  return had;
}

export function addDeviceAddress(address: string, sync: SyncSettings | null | undefined): DeviceInfo {
  const host = address.trim();
  if (!host) throw new Error("请输入主机名或地址");
  const known = deviceList(sync).find((d) => d.address?.toLowerCase() === host.toLowerCase() || d.name.toLowerCase() === host.toLowerCase());
  if (known) return known;
  const h = hash(host.toLowerCase());
  const hex = (n: number) => (n & 0xffff).toString(16).toUpperCase().padStart(4, "0");
  const d: Omit<DeviceInfo, "link"> = {
    id: `dev-manual-${hex(h)}`,
    name: host.split(":")[0],
    kind: /^100\./.test(host) || /\.ts\.net$/i.test(host) ? "laptop" : "unknown",
    online: true,
    address: host,
    appVersion: "0.13.0",
    timeZone: "Asia/Shanghai",
    fingerprint: `${hex(h)} · ${hex(h >>> 7)} · ${hex(h >>> 13)}`,
  };
  localStorage.setItem(EXTRA_KEY, JSON.stringify([...manual(), d]));
  return { ...d, link: "discovered", lastSeenMs: Date.now() };
}
