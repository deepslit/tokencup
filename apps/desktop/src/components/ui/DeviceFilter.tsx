import type { DeviceKind } from "@tokencup/contract";
import { HardDrive, Laptop, Monitor, Server, SquareTerminal, type LucideProps } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "@/hooks";
import { useDevices } from "@/data/queries";
import { pairedDevices, setDeviceSel, useDeviceSel, type DeviceSel } from "@/lib/devices";
import { Segmented } from "./Segmented";
import { Select } from "./Select";

const KIND_ICON: Record<DeviceKind, (p: LucideProps) => React.ReactNode> = {
  desktop: Monitor,
  laptop: Laptop,
  server: Server,
  wsl: SquareTerminal,
  unknown: HardDrive,
};

export function DeviceIcon({ kind, size = 14, className }: { kind: DeviceKind | null | undefined; size?: number; className?: string }) {
  const Icon = KIND_ICON[kind ?? "unknown"] ?? HardDrive;
  return <Icon size={size} className={className} />;
}

/**
 * 全部设备 / 本机 / each paired device (MULTI-DEVICE.md §7). Renders nothing until a device is paired.
 * A short device list can use the segmented control on wide windows.
 */
export function DeviceFilter() {
  const { t } = useTranslation();
  const { data } = useDevices();
  const value = useDeviceSel();
  const peers = pairedDevices(data);
  const roomy = useMediaQuery("(min-width: 1300px)");
  if (!peers.length) return null;
  // a device that was unpaired falls back to "all"
  const current: DeviceSel = value === "all" || value === "local" || peers.some((d) => d.id === value) ? value : "all";
  const options = [
    { value: "all" as DeviceSel, label: t("devices.filterAll") },
    { value: "local" as DeviceSel, label: t("devices.filterLocal") },
    ...peers.map((d) => ({ value: d.id as DeviceSel, label: d.name, kind: d.kind })),
  ];
  if (roomy && peers.length === 1 && peers[0].name.length <= 16) {
    return (
      <div aria-label={t("devices.filterLabel")}>
        <Segmented<DeviceSel> label={t("devices.filterLabel")} value={current} onChange={setDeviceSel} options={options.map((o) => ({ value: o.value, label: o.label }))} />
      </div>
    );
  }
  return (
    <Select<DeviceSel>
      value={current}
      className="max-w-[158px]"
      onChange={setDeviceSel}
      label={t("devices.filterLabel")}
      options={options.map((o) => ({ value: o.value, label: o.label, icon: "kind" in o ? <DeviceIcon kind={o.kind} size={13} /> : o.value === "local" ? <DeviceIcon kind="desktop" size={13} /> : <Monitor size={13} /> }))}
    />
  );
}
