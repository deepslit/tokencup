import { missingCommand } from "@/lib/queryPolicy";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { COMMANDS, EVENTS, type AppSettings, type DataSource, type DeviceInfo, type HistorySource, type LiveSession, type UsageUpdated, type WrappedAgentInsights, type WrappedProgress, type YearWrapped } from "@tokencup/contract";

/** Commands this backend answered "not found" for: not invoked again this run (the binary does not change under us). */
const missing = new Set<string>();
async function invokeKnown<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (missing.has(cmd)) throw new Error(`${cmd}: not in this backend`);
  try {
    return await invoke<T>(cmd, args);
  } catch (e) {
    if (missingCommand(e)) missing.add(cmd);
    throw e;
  }
}

/** Real backend: `invoke(COMMANDS.x)` + `listen(EVENTS.x)`. Args are camelCase. */
export const tauriSource: DataSource = {
  getOverview: (a) => invoke(COMMANDS.getOverview, a),
  getProjects: (a) => invoke(COMMANDS.getProjects, a),
  getProject: (a) => invoke(COMMANDS.getProject, a),
  mergeProjects: (a) => invoke(COMMANDS.mergeProjects, a),
  splitProject: (a) => invoke(COMMANDS.splitProject, a),
  renameProject: (a) => invoke(COMMANDS.renameProject, a),
  setProjectHidden: (a) => invoke(COMMANDS.setProjectHidden, a),
  getProjectRules: () => invoke(COMMANDS.getProjectRules),
  deleteProjectRule: (a) => invoke(COMMANDS.deleteProjectRule, a),
  getProjectSuggestions: () => invoke(COMMANDS.getProjectSuggestions),
  // 0.14.0, optional until B41: an older backend rejects it and the picker falls back to the plain list
  getMergeCandidates: (a) => invoke(COMMANDS.getMergeCandidates, a),
  // 0.16.0, optional until B50: an older backend rejects them and the history UI stays hidden
  getHistorySources: () => invoke(COMMANDS.getHistorySources),
  getClaudeCollection: () => invokeKnown(COMMANDS.getClaudeCollection),
  setClaudeCollection: (a) => invoke(COMMANDS.setClaudeCollection, a),
  getCodexCollection: () => invokeKnown(COMMANDS.getCodexCollection),
  setCodexCollection: (a) => invoke(COMMANDS.setCodexCollection, a),
  setHistorySourceEnabled: (a) => invoke(COMMANDS.setHistorySourceEnabled, a),
  getSessions: (a) => invoke(COMMANDS.getSessions, a),
  rateSession: (a) => invoke(COMMANDS.rateSession, a),
  getModelStats: (a) => invoke(COMMANDS.getModelStats, a),
  // 0.19.0 / 0.20.0 analytics reads
  getRequests: (a) => invokeKnown(COMMANDS.getRequests, a),
  getBreakdown: (a) => invokeKnown(COMMANDS.getBreakdown, a),
  getSeries: (a) => invokeKnown(COMMANDS.getSeries, { ...a, bucket: a.bucket ?? null, groupBy: a.groupBy ?? null }),
  getQuotas: () => invoke(COMMANDS.getQuotas),
  refreshQuotas: () => invoke(COMMANDS.refreshQuotas),
  quotasPageOpened: () => invoke(COMMANDS.quotasPageOpened),
  // 0.27.0, optional until B81: an older backend rejects them (unknown command) once, then they are not called again
  // and every quota-share UI stays hidden (useQuotaShares turns the rejection into null: no error, no retry)
  getQuotaShares: (a) => invokeKnown(COMMANDS.getQuotaShares, { ...a, window: a.window ?? null, scope: a.scope ?? null }),
  getQuotaWeights: () => invokeKnown(COMMANDS.getQuotaWeights),
  // 0.29.0: an older backend rejects them and Settings has no 价格表
  getUpdateStatus: () => invokeKnown(COMMANDS.getUpdateStatus),
  checkForUpdate: () => invokeKnown(COMMANDS.checkForUpdate),
  installUpdate: (args) => invokeKnown(COMMANDS.installUpdate, args),
  skipUpdate: (args) => invokeKnown(COMMANDS.skipUpdate, args),
  openReleasePage: () => invokeKnown(COMMANDS.openReleasePage),
  onUpdateChanged: (cb) => listen<import("@tokencup/contract").UpdateStatus>(EVENTS.updateChanged, (e) => cb(e.payload)),
  getPriceStatus: () => invokeKnown(COMMANDS.getPriceStatus),
  refreshPrices: () => invokeKnown(COMMANDS.refreshPrices),
  setManualPrice: (a) => invokeKnown(COMMANDS.setManualPrice, { ...a, harness: a.harness ?? null }),
  getLive: () => invoke(COMMANDS.getLive),
  getHeatmap: (a) => invoke(COMMANDS.getHeatmap, a),
  getRhythm: (a) => invoke(COMMANDS.getRhythm, a),
  getSubscriptionRoi: (a) => invoke(COMMANDS.getSubscriptionRoi, a),
  getSubscriptionHistory: (a) => invoke(COMMANDS.getSubscriptionHistory, a),
  getDetectedPlans: () => invoke(COMMANDS.getDetectedPlans),
  getRecap: (a) => invoke(COMMANDS.getRecap, a),
  getYearWrapped: (a) => invoke(COMMANDS.getYearWrapped, a),
  getWrappedAgentPrompt: (a) => invoke(COMMANDS.getWrappedAgentPrompt, a),
  importWrappedAgent: (a) => invoke(COMMANDS.importWrappedAgent, a),
  clearYearWrapped: (a) => invoke(COMMANDS.clearYearWrapped, a),
  getSyncStatus: () => invoke(COMMANDS.getSyncStatus),
  syncNow: () => invoke(COMMANDS.syncNow),
  getSettings: () => invoke(COMMANDS.getSettings),
  getDesktopStatus: () => invokeKnown(COMMANDS.getDesktopStatus),
  retryDesktopSettings: () => invokeKnown(COMMANDS.retryDesktopSettings),
  setSettings: (a) => invoke(COMMANDS.setSettings, a),
  showWidget: () => invoke(COMMANDS.showWidget),
  hideWidget: () => invoke(COMMANDS.hideWidget),
  showWidgetMenu: () => invoke(COMMANDS.showWidgetMenu),
  // 0.15.0, optional until B46: an older backend rejects it (unknown command) and the widget keeps its size
  fitWidget: (a) => invoke(COMMANDS.fitWidget, a),
  openMainWindow: (a) => invoke(COMMANDS.openMainWindow, { path: a?.path ?? null }),
  savePng: (a) => invoke(COMMANDS.savePng, a),
  onSyncHealth: (cb) => listen(EVENTS.syncHealth, () => cb()),
  onUsageUpdated: (cb) => listen<UsageUpdated>(EVENTS.usageUpdated, (e) => cb(e.payload)),
  onQuotaUpdated: (cb) => listen(EVENTS.quotaUpdated, () => cb()),
  // 0.27.1: allocations or weights changed (B86, ≤ 1/s); an older backend just never emits it
  onQuotaSharesUpdated: (cb) => listen(EVENTS.quotaSharesUpdated, () => cb()),
  onSettingsChanged: (cb) => listen<AppSettings>(EVENTS.settingsChanged, (e) => cb(e.payload)),
  onWrappedAgentImported: (cb) => listen<WrappedAgentInsights>(EVENTS.wrappedAgentImported, (e) => cb(e.payload)),
  onWrappedProgress: (cb) => listen<WrappedProgress>(EVENTS.wrappedProgress, (e) => cb(e.payload)),
  onWrappedUpdated: (cb) => listen<YearWrapped>(EVENTS.wrappedUpdated, (e) => cb(e.payload)),
  onNavigate: (cb) => listen<string>(EVENTS.navigate, (e) => cb(e.payload)),
  getLiveSessions: () => invoke(COMMANDS.getLiveSessions),
  onSessionsLive: (cb) => listen<LiveSession[]>(EVENTS.sessionsLive, (e) => cb(e.payload)),
  getProviders: () => invoke(COMMANDS.getProviders),
  saveProvider: (a) => invoke(COMMANDS.saveProvider, a),
  deleteProvider: (a) => invoke(COMMANDS.deleteProvider, a),
  setProviderQuota: (a) => invoke(COMMANDS.setProviderQuota, a),
  syncProviders: (a) => invoke(COMMANDS.syncProviders, { ids: a.ids ?? null }),
  getResources: () => invoke(COMMANDS.getResources),
  // multi-device sync (0.13.0)
  getDevices: () => invoke(COMMANDS.getDevices),
  startPairing: () => invoke(COMMANDS.startPairing),
  cancelPairing: () => invoke(COMMANDS.cancelPairing),
  pairDevice: (a) => invoke(COMMANDS.pairDevice, { id: a.id ?? null, address: a.address ?? null, code: a.code }),
  unpairDevice: (a) => invoke(COMMANDS.unpairDevice, a),
  addDeviceAddress: (a) => invoke(COMMANDS.addDeviceAddress, a),
  onHistoryUpdated: (cb) => listen<HistorySource[]>(EVENTS.historyUpdated, (e) => cb(e.payload)),
  onDevicesChanged: (cb) => listen<DeviceInfo[]>(EVENTS.devicesChanged, (e) => cb(e.payload)),
};
