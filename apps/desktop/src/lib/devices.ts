import type { DeviceInfo, DeviceScope } from "@tokencup/contract";
import { useMemo } from "react";
import { useDevices, useSettings } from "@/data/queries";
import { usePageStore } from "@/hooks/pageStore";

/**
 * Device filter (MULTI-DEVICE.md §7): "all" | "local" | a paired device id. One choice per window, in
 * memory only (not in settings): Overview, Projects, Sessions, Models and Payback share it.
 */
export type DeviceSel = "all" | "local" | (string & {});

let sel: DeviceSel = "all";
const subs = new Set<() => void>();
export function setDeviceSel(v: DeviceSel) {
  if (v === sel) return;
  sel = v;
  subs.forEach((f) => f());
}
const subscribe = (f: () => void) => (subs.add(f), () => void subs.delete(f));
const getSel = () => sel;
/** Off-screen pages catch up on reveal (hooks/pageStore.ts). */
export const useDeviceSel = () => usePageStore(subscribe, getSel);

export const localDevice = (list: DeviceInfo[] | undefined) => list?.find((d) => d.link === "local");
export const pairedDevices = (list: DeviceInfo[] | undefined) => list?.filter((d) => d.link === "paired") ?? [];

/** Scope for a selection; null = every device (also when the chosen device is gone or nothing is paired). */
export function scopeFor(s: DeviceSel, list: DeviceInfo[] | undefined): DeviceScope | null {
  if (s === "all" || !pairedDevices(list).length) return null;
  if (s === "local") {
    const me = localDevice(list);
    return me ? { devices: [me.id] } : null;
  }
  return list?.some((d) => d.id === s && d.link === "paired") ? { devices: [s] } : null;
}

/** The current window's device scope for the read commands. */
export function useDeviceScope(): DeviceScope | null {
  const s = useDeviceSel();
  const { data } = useDevices();
  return useMemo(() => scopeFor(s, data), [s, data]);
}

/** Widget totals: all devices unless 设置 → 多设备同步 → 浮窗显示所有设备 is off (then this device only). */
export function useWidgetScope(enabled = true): DeviceScope | null {
  const settings = useSettings().data;
  const all = settings?.sync?.widgetAllDevices ?? true;
  const { data } = useDevices(enabled && !all);
  return useMemo(() => (all ? null : scopeFor("local", data)), [all, data]);
}

/** Name of a device id for badges; null id = this device. */
export function useDeviceName() {
  const { data } = useDevices();
  return useMemo(() => {
    const m = new Map((data ?? []).map((d) => [d.id, d.name]));
    return (id: string | null | undefined) => (id ? (m.get(id) ?? id.slice(0, 8)) : (localDevice(data)?.name ?? null));
  }, [data]);
}


/** Sync traffic: "820 KB", "2.4 MB" (format.bytes rounds to whole MB, too coarse here). */
export function traffic(n: number | null | undefined): string {
  if (n == null) return "—";
  if (n < 1024) return `${n} B`;
  if (n < 1024 ** 2) return `${Math.round(n / 1024)} KB`;
  if (n < 1024 ** 3) return `${(n / 1024 ** 2).toFixed(n < 10 * 1024 ** 2 ? 1 : 0)} MB`;
  return `${(n / 1024 ** 3).toFixed(1)} GB`;
}
/** One colour per device in breakdowns, this device first (theme variables, both themes). */
const DEVICE_COLORS = ["var(--accent)", "var(--cyan)", "var(--violet)", "var(--warn)", "var(--good)"];
export const deviceColor = (i: number) => DEVICE_COLORS[i % DEVICE_COLORS.length];