import type { DataSource, UpdateStatus } from "@tokencup/contract";

// tokencup.mock.update accepts any UpdateState, skipped, portable, or an UpdateError.
const mode = localStorage.getItem("tokencup.mock.update") ?? "available";
const listeners = new Set<(status: UpdateStatus) => void>();
const offered = { version: "0.2.0", publishedMs: Date.now() - 86400000,
  notes: { en: "- See quota reset times in the widget.\n- Find settings faster.", "zh-CN": "- 浮窗显示额度重置时间。\n- 更快找到需要的设置。" } };
const newer = { version: "0.2.1", publishedMs: Date.now(),
  notes: { en: "- Everything in 0.2.0.\n- Fixes a crash on start.", "zh-CN": "- 包含 0.2.0 的全部内容。\n- 修复启动时崩溃。" } };
const phase = ["idle", "checking", "unavailable", "downloading", "installing"].includes(mode) ? mode as UpdateStatus["state"] : "available";
let snapshot: UpdateStatus = {
  state: phase, currentVersion: "0.1.0", canInstall: mode !== "portable" && phase !== "unavailable",
  skipped: mode === "skipped", checkedMs: phase === "unavailable" ? null : Date.now(),
  ...(["idle", "checking", "unavailable"].includes(phase) ? {} : offered),
  progress: phase === "downloading" ? 0.42 : null,
  error: ["invalid", "network", "signature", "install", "busy"].includes(mode) ? mode as UpdateStatus["error"] : null,
};
function change(patch: Partial<UpdateStatus>) {
  snapshot = { ...snapshot, ...patch };
  listeners.forEach((listener) => listener(snapshot));
  return snapshot;
}

const wait = () => new Promise<void>((resolve) => setTimeout(resolve, 250));
export const mockUpdates: Pick<DataSource,
  "getUpdateStatus" | "onUpdateChanged" | "checkForUpdate" | "skipUpdate" | "installUpdate" | "openReleasePage"> = {
  getUpdateStatus: async () => snapshot,
  onUpdateChanged: async (cb) => { listeners.add(cb); return () => listeners.delete(cb); },
  checkForUpdate: async () => {
    if (snapshot.state === "unavailable") throw new Error("invalid");
    change({ state: "checking", error: null });
    await wait();
    return change({ state: snapshot.version ? "available" : "idle", checkedMs: Date.now() });
  },
  skipUpdate: async ({ version }) => {
    if (version !== snapshot.version) throw new Error("invalid");
    return change({ skipped: true });
  },
  installUpdate: async ({ version }) => {
    if (version !== snapshot.version || !snapshot.canInstall) throw new Error("invalid");
    // "stale": the update site has moved on to a newer release since the offer.
    if (mode === "stale" && version === offered.version) {
      snapshot = { ...snapshot, ...newer };
      throw new Error("invalid");
    }
    for (const progress of [0, 0.3, 0.65, 1]) {
      change({ state: "downloading", progress, error: null });
      await wait();
    }
    change({ state: "installing", progress: null });
    await wait();
    return change({ state: "idle", currentVersion: version, version: null, skipped: false });
  },
  openReleasePage: async () => { window.open("https://github.com/deepslit/tokencup/releases/latest", "_blank", "noopener,noreferrer"); },
};
