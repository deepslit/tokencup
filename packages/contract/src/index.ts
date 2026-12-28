/**
 * @tokencup/contract — the frontend's view of the backend.
 *
 * Source of truth is the Rust crate `crates/model`; the types under
 * `generated/` are produced by ts-rs (`pnpm contract`). This file adds the
 * command surface (`DataSource`), command names and event names, which must
 * match `apps/desktop/src-tauri` and `docs/API-CONTRACT.md`.
 *
 * The frontend implements `DataSource` twice:
 *   - `mock`  — fake data for UI work without the Rust backend
 *   - `tauri` — `invoke(COMMANDS.x, args)` + `listen(EVENTS.x)`
 */
import type {
  AppSettings,
  DesktopStatus,
  Harness,
  ManualPriceInput,
  PriceStatus,
  UpdateStatus,
  DetectedPlan,
  DeviceInfo,
  DeviceScope,
  PairingCode,
  HeatmapCell,
  LiveStats,
  ModelStats,
  Overview,
  ProjectRule,
  ProjectSuggestion,
  MergeCandidate,
  ProjectSummary,
  QuotaView,
  QuotaModelWeight,
  QuotaShareGroup,
  QuotaShares,
  QuotaWindowKind,
  RhythmCell,
  SessionQuery,
  SessionSummary,
  SubscriptionRoi,
  SyncStatus,
  HistorySource,
  TimeRange,
  UsageUpdated,
  RecapPeriod,
  RecapReport,
  WrappedAgentInsights,
  WrappedAgentPrompt,
  YearWrapped,
  LiveSession,
  ProviderConfig,
  ProviderInput,
  ResourceSnapshot,
  BreakdownBy,
  BreakdownRow,
  RequestPage,
  RequestQuery,
  SeriesBucket,
  UsageSeries,
  CommitPage,
  CommitQuery,
  GitProject,
  GitSummary,
} from "./types";

export * from "./types";
export type CollectionStatus = "off" | "on" | "blocked" | "degraded";
export type ClaudeCollection = CollectionStatus;

/** Tauri command names (snake_case, as registered in Rust). */
export const COMMANDS = {
  getOverview: "get_overview",
  getProjects: "get_projects",
  getProject: "get_project",
  mergeProjects: "merge_projects",
  splitProject: "split_project",
  renameProject: "rename_project",
  setProjectHidden: "set_project_hidden",
  getProjectRules: "get_project_rules",
  deleteProjectRule: "delete_project_rule",
  getProjectSuggestions: "get_project_suggestions",
  getMergeCandidates: "get_merge_candidates",
  getSessions: "get_sessions",
  rateSession: "rate_session",
  getModelStats: "get_model_stats",
  getRequests: "get_requests",
  getBreakdown: "get_breakdown",
  getSeries: "get_series",
  getGitProjects: "get_git_projects",
  getCommits: "get_commits",
  getGitSummary: "get_git_summary",
  getQuotas: "get_quotas",
  refreshQuotas: "refresh_quotas",
  quotasPageOpened: "quotas_page_opened",
  getLive: "get_live",
  getHeatmap: "get_heatmap",
  getRhythm: "get_rhythm",
  getSubscriptionRoi: "get_subscription_roi",
  getQuotaShares: "get_quota_shares",
  getQuotaWeights: "get_quota_weights",
  getSubscriptionHistory: "get_subscription_history",
  getDetectedPlans: "get_detected_plans",
  getRecap: "get_recap",
  getYearWrapped: "get_year_wrapped",
  getWrappedAgentPrompt: "get_wrapped_agent_prompt",
  importWrappedAgent: "import_wrapped_agent",
  clearYearWrapped: "clear_year_wrapped",
  getSyncStatus: "get_sync_status",
  syncNow: "sync_now",
  getSettings: "get_settings",
  setSettings: "set_settings",
  getDesktopStatus: "get_desktop_status",
  retryDesktopSettings: "retry_desktop_settings",
  getUpdateStatus: "get_update_status",
  checkForUpdate: "check_for_update",
  installUpdate: "install_update",
  skipUpdate: "skip_update",
  openReleasePage: "open_release_page",
  getPriceStatus: "get_price_status",
  refreshPrices: "refresh_prices",
  setManualPrice: "set_manual_price",
  showWidget: "show_widget",
  hideWidget: "hide_widget",
  showWidgetMenu: "show_widget_menu",
  fitWidget: "fit_widget",
  getHistorySources: "get_history_sources",
  getClaudeCollection: "get_claude_collection",
  setClaudeCollection: "set_claude_collection",
  getCodexCollection: "get_codex_collection",
  setCodexCollection: "set_codex_collection",
  setHistorySourceEnabled: "set_history_source_enabled",
  getLiveSessions: "get_live_sessions",
  getProviders: "get_providers",
  saveProvider: "save_provider",
  deleteProvider: "delete_provider",
  setProviderQuota: "set_provider_quota",
  syncProviders: "sync_providers",
  getResources: "get_resources",
  openMainWindow: "open_main_window",
  savePng: "save_png",
  getDevices: "get_devices",
  startPairing: "start_pairing",
  cancelPairing: "cancel_pairing",
  pairDevice: "pair_device",
  unpairDevice: "unpair_device",
  addDeviceAddress: "add_device_address",
} as const;

/** Events pushed from the backend. */
export const EVENTS = {
  updateChanged: "update://changed",
  /** payload: UsageUpdated — new events ingested; refetch usage queries. */
  usageUpdated: "usage://updated",
  syncHealth: "sync://health",
  /** payload: none — quota snapshots refreshed; refetch getQuotas/getLive. */
  quotaUpdated: "quota://updated",
  /** payload: none — quota-share allocations changed (0.27.1); refetch getQuotaShares/getQuotaWeights only. */
  quotaSharesUpdated: "quota-shares://updated",
  /** payload: AppSettings — settings changed in another window. */
  settingsChanged: "settings://changed",
  /** payload: WrappedAgentInsights — the agent's result file was imported. */
  wrappedAgentImported: "wrapped://agent-imported",
  /** payload: YearWrapped (with `year`) — the background transcript scan finished; replace the cached report (0.26.2). */
  wrappedUpdated: "wrapped://updated",
  wrappedProgress: "wrapped://progress",
  /** payload: HistorySource[] — another tracker's import state changed (found, progress, done). */
  historyUpdated: "history://updated",
  /** payload: string route, e.g. "/settings" — sent to the main window (e.g. from the widget menu). */
  navigate: "app://navigate",
  /** payload: LiveSession[] — live session states changed (at most twice per second). */
  sessionsLive: "sessions://live",
  /** payload: DeviceInfo[] — device list, pairing or online state changed (multi-device sync). */
  devicesChanged: "devices://changed",
} as const;

export type Unlisten = () => void;

/** Local scan coverage, including files reused from the previous checkpoint. */
export type WrappedProgress = {
  year: number;
  generatedMs: number;
  totalFiles: number;
  doneFiles: number;
  reusedFiles: number;
  totalBytes: number;
  doneBytes: number;
  remainingMs: number | null;
};

/**
 * Everything the UI can ask of the backend. Argument objects map 1:1 to the
 * Tauri command arguments (camelCase on the JS side).
 */
export interface DataSource {
  getOverview(args: { range: TimeRange; scope?: DeviceScope | null }): Promise<Overview>;
  getProjects(args: { range: TimeRange; scope?: DeviceScope | null }): Promise<ProjectSummary[]>;
  getProject(args: { id: string; range: TimeRange; scope?: DeviceScope | null }): Promise<ProjectSummary | null>;
  mergeProjects(args: { ids: string[]; name?: string | null }): Promise<ProjectRule>;
  splitProject(args: { path: string }): Promise<ProjectRule>;
  renameProject(args: { id: string; name: string }): Promise<ProjectRule>;
  setProjectHidden(args: { id: string; hidden: boolean }): Promise<ProjectRule>;
  getProjectRules(): Promise<ProjectRule[]>;
  deleteProjectRule(args: { id: string }): Promise<boolean>;
  getProjectSuggestions(): Promise<ProjectSuggestion[]>;
  /** 0.14.0: "合并到…" picker for one project, best first. Optional until the backend lands. */
  getMergeCandidates?(args: { projectId: string }): Promise<MergeCandidate[]>;
  getSessions(args: { query: SessionQuery; scope?: DeviceScope | null }): Promise<SessionSummary[]>;
  /** rating: 1 = 👍, -1 = 👎, null = clear */
  rateSession(args: { harness: string; sessionId: string; rating: 1 | -1 | null }): Promise<void>;
  getModelStats(args: { range: TimeRange; scope?: DeviceScope | null }): Promise<ModelStats[]>;
  /** Request log, paged (0.19.0). */
  getRequests?(args: { query: RequestQuery; scope?: DeviceScope | null; excludeHarnesses?: Harness[] }): Promise<RequestPage>;
  /** 模型 / 供应商 / harness / 项目 table for the range (0.19.0). */
  getBreakdown?(args: { range: TimeRange; by: BreakdownBy; scope?: DeviceScope | null; excludeHarnesses?: Harness[] }): Promise<BreakdownRow[]>;
  /** Bucketed series + this and the previous period's totals (0.19.0). */
  getSeries?(args: {
    range: TimeRange;
    bucket?: SeriesBucket | null;
    /** Stacked series by model / provider / harness / project (0.20.0). */
    groupBy?: BreakdownBy | null;
    scope?: DeviceScope | null;
  }): Promise<UsageSeries>;
  /** Known projects and their git state; switches live in `AppSettings.git` (0.21.0). */
  getGitProjects?(): Promise<GitProject[]>;
  /** Commits with the usage behind them (0.21.0, docs/design/GIT.md). */
  getCommits?(args: { query: CommitQuery; scope?: DeviceScope | null }): Promise<CommitPage>;
  getGitSummary?(args: { range: TimeRange; scope?: DeviceScope | null }): Promise<GitSummary>;
  getQuotas(): Promise<QuotaView[]>;
  refreshQuotas(): Promise<QuotaView[]>;
  /** Call when the Quotas page mounts (0.16.1). Lets CLI-backed quotas refresh if their result is > 5 min old. */
  quotasPageOpened?(): Promise<void>;
  /** Cheap; the widget polls it about once a second. */
  getLive(): Promise<LiveStats>;
  getHeatmap(args: { year: number; scope?: DeviceScope | null }): Promise<HeatmapCell[]>;
  getRhythm(args: { range: TimeRange; scope?: DeviceScope | null }): Promise<RhythmCell[]>;
  getSubscriptionRoi(args: { range: TimeRange; scope?: DeviceScope | null }): Promise<SubscriptionRoi[]>;
  /** 0.27.0 (docs/design/QUOTA-SHARE.md): percent of each subscription's quota window used per slice. `window`
   * defaults to "weekly". Honours `scope` (devices, subscription) like the other reads. */
  getQuotaShares?(args: {
    range: TimeRange;
    group: QuotaShareGroup;
    window?: QuotaWindowKind | null;
    scope?: DeviceScope | null;
  }): Promise<QuotaShares>;
  /** 0.27.0: learned per-model quota multipliers ("carbon uses quota 2× as fast as neon"). */
  getQuotaWeights?(): Promise<QuotaModelWeight[]>;
  /** One entry per subscription per billing cycle, newest cycle first; the current cycle has inProgress = true. */
  getSubscriptionHistory(args: { cycles: number; scope?: DeviceScope | null }): Promise<SubscriptionRoi[]>;
  /** Plans found in quota data that the user may want to add as subscriptions. */
  getDetectedPlans(): Promise<DetectedPlan[]>;
  /** Summary of any window: weekly/monthly recaps, or the year-end Wrapped (period "year"). */
  getRecap(args: { range: TimeRange; period: RecapPeriod; scope?: DeviceScope | null }): Promise<RecapReport>;
  /** Year-end easter egg (docs/design/YEAR-WRAPPED.md). First call scans logs (seconds); cached after. */
  getYearWrapped(args: { year: number; refresh?: boolean }): Promise<YearWrapped>;
  getWrappedAgentPrompt(args: { year: number; language: string }): Promise<WrappedAgentPrompt>;
  /** json = pasted agent output; null/undefined = read the result file. */
  importWrappedAgent(args: { year: number; json?: string | null }): Promise<WrappedAgentInsights>;
  clearYearWrapped(args: { year: number }): Promise<void>;
  getSyncStatus(): Promise<SyncStatus>;
  syncNow(): Promise<SyncStatus>;
  getSettings(): Promise<AppSettings>;
  getDesktopStatus?(): Promise<DesktopStatus>;
  retryDesktopSettings?(): Promise<void>;
  setSettings(args: { settings: AppSettings; base?: AppSettings }): Promise<AppSettings>;
  getUpdateStatus(): Promise<UpdateStatus>;
  checkForUpdate(): Promise<UpdateStatus>;
  installUpdate(args: { version: string }): Promise<UpdateStatus>;
  skipUpdate(args: { version: string }): Promise<UpdateStatus>;
  openReleasePage(): Promise<void>;
  onUpdateChanged(cb: (status: UpdateStatus) => void): Promise<Unlisten>;
  getPriceStatus?(): Promise<PriceStatus>;
  refreshPrices?(): Promise<PriceStatus>;
  setManualPrice?(args: { model: string; harness?: Harness | null; price: ManualPriceInput | null }): Promise<PriceStatus>;
  showWidget(): Promise<void>;
  hideWidget(): Promise<void>;
  /** Native context menu for the widget (call on `contextmenu`, after preventDefault). */
  showWidgetMenu(): Promise<void>;
  /**
   * Widget only: set the widget window's height (logical px) to its visible content. Width stays the size's
   * width; the height is clamped to the size's maximum. Call when the visible modules or content height
   * change, not per frame. Optional until backend B46 lands.
   */
  fitWidget?(args: { height: number }): Promise<void>;
  /**
   * Other trackers' usage stores found on this device and what was imported from each
   * (docs/design/HISTORY-SOURCES.md). Optional until backend B50 lands.
   */
  getHistorySources?(): Promise<HistorySource[]>;
  getClaudeCollection?(): Promise<ClaudeCollection>;
  setClaudeCollection?(args: { enabled: boolean }): Promise<ClaudeCollection>;
  getCodexCollection?(): Promise<CollectionStatus>;
  setCodexCollection?(args: { enabled: boolean }): Promise<CollectionStatus>;
  /** Turn one history source on or off; off removes its imported rows. Returns the updated list. */
  setHistorySourceEnabled?(args: { id: string; enabled: boolean }): Promise<HistorySource[]>;
  /** `history://updated`: a source was found, progressed or finished importing. */
  onHistoryUpdated?(cb: (sources: HistorySource[]) => void): Promise<Unlisten>;
  /** Show the main window; with `path` (e.g. "/sessions?session=…"), also route it there. */
  openMainWindow(args?: { path?: string | null }): Promise<void>;
  /** Save a rendered share card. `dataUrl` is a PNG data URL; returns saved path or null if cancelled. */
  savePng(args: { dataUrl: string; suggestedName: string }): Promise<string | null>;

  onUsageUpdated(cb: (e: UsageUpdated) => void): Promise<Unlisten>;
  onSyncHealth?(cb: () => void): Promise<Unlisten>;
  onQuotaUpdated(cb: () => void): Promise<Unlisten>;
  /** Optional (0.27.1): quota-share allocations changed. Without it, refetch shares on `quota://updated`. */
  onQuotaSharesUpdated?(cb: () => void): Promise<Unlisten>;
  onSettingsChanged(cb: (s: AppSettings) => void): Promise<Unlisten>;
  onWrappedAgentImported(cb: (i: WrappedAgentInsights) => void): Promise<Unlisten>;
  onWrappedProgress?(cb: (progress: WrappedProgress) => void): Promise<Unlisten>;
  /** Full `YearWrapped` after the background transcript scan. Match on `year`. */
  onWrappedUpdated?(cb: (w: YearWrapped) => void): Promise<Unlisten>;
  onNavigate(cb: (path: string) => void): Promise<Unlisten>;

  /** Sessions active recently (not ended, or ended within 10 min). Spec: docs/design/LIVE-SESSIONS.md. */
  getLiveSessions(): Promise<LiveSession[]>;
  onSessionsLive(cb: (sessions: LiveSession[]) => void): Promise<Unlisten>;

  /** API-key providers from cc-switch (read-only) and manual ones. Spec: docs/design/PROVIDERS.md. */
  getProviders(): Promise<ProviderConfig[]>;
  /** Manual providers only. `apiKey` goes to the OS keychain and is never returned. */
  saveProvider(args: { provider: ProviderInput }): Promise<ProviderConfig>;
  deleteProvider(args: { id: string }): Promise<void>;
  setProviderQuota(args: { id: string; enabled: boolean }): Promise<ProviderConfig>;
  /** The only path that first contacts a provider's quota API (user clicked 同步/Sync). */
  syncProviders(args: { ids?: string[] | null }): Promise<ProviderConfig[]>;

  /** CPU / memory per harness. Call only while it is on screen (≥ 5 s apart); sampling stops when nobody calls. */
  getResources(): Promise<ResourceSnapshot>;

  /*
   * Multi-device sync (docs/design/MULTI-DEVICE.md, contract 0.13.0). Optional members until the device UI lands;
   * the tauri source implements them. `scope` on the read commands above: null = all devices.
   */
  /** This device, paired devices and discovered (unpaired) ones. */
  getDevices?(): Promise<DeviceInfo[]>;
  /** Show a code on this device and wait (2 min) for another device to enter it. */
  startPairing?(): Promise<PairingCode>;
  cancelPairing?(): Promise<void>;
  /** Pair with a discovered device (`id`) or one at `address`, using the code shown on it. */
  pairDevice?(args: { id?: string | null; address?: string | null; code: string }): Promise<DeviceInfo>;
  /** Forget a paired device and its data on this side. */
  unpairDevice?(args: { id: string }): Promise<boolean>;
  /** Probe a host name / host:port that mDNS cannot find; returns it as a discovered device. */
  addDeviceAddress?(args: { address: string }): Promise<DeviceInfo>;
  onDevicesChanged?(cb: (devices: DeviceInfo[]) => void): Promise<Unlisten>;
}
