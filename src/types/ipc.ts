export type PaletteTab = "all" | "apps" | "clipboard" | "pinned" | "commands";

export type PastelTone =
  | "sand"
  | "sage"
  | "sky"
  | "lilac"
  | "butter"
  | "rose"
  | "teal"
  | "peach"
  | "gray";

export type PaletteCategory =
  | "app"
  | "command"
  | "clipboard"
  | "calculator"
  | "file"
  | "plugin";

export type RiskLevel = "normal" | "caution" | "destructive";

export type ClipKind = "text" | "image" | "file_ref";

export type OriginPlatform = "macos" | "windows" | "ios" | "linux";

export type ExecuteMode = "default" | "copy_plain";

export type ThemeMode = "light" | "dark" | "system";

export type ResolvedTheme = "light" | "dark";

export type LocaleCode = "en" | "zh-CN";

export type HomeScreenMode =
  | "frequent_first"
  | "apps_only"
  | "clipboard_first";

export type AutoClearSearchMode =
  | "immediately"
  | "after_30s"
  | "after_1m"
  | "after_5m"
  | "never";

export type IdleMemoryReclaimMode =
  | "after_5m"
  | "after_15m"
  | "after_30m"
  | "never";

export interface PaletteOpenedEvent {
  shouldClear?: boolean;
  refreshNeeded?: boolean;
  syncRefreshNeeded?: boolean;
}

export type SyncMode = "relay" | "lan_p2p";

export type AutoReplaceClipboardMode = "off" | "text_only" | "text_and_images";

export type LanDiscoverySource = "multicast" | "manual";

export type SyncStateKind =
  | "disabled"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "auth_error";

export interface LanPeerDto {
  deviceId: string;
  platform: OriginPlatform;
  address: string;
  connected: boolean;
  latencyMs?: number | null;
  lastSeenMs: number;
  discoveredVia: LanDiscoverySource;
}

export type SettingsSectionId =
  | "general"
  | "clipboard"
  | "privacy"
  | "sync"
  | "extensions"
  | "appearance";

export interface PaletteBadge {
  label: string;
  tone: PastelTone;
}

export interface PaletteAction {
  id: string;
  label: string;
  shortcutHint?: string | null;
  isDefault?: boolean;
  risk?: RiskLevel;
}

export type IconRef =
  | { kind: "cached_path"; path: string }
  | { kind: "builtin"; name: string; tone?: PastelTone | null }
  | { kind: "ext_badge"; ext: string; tone?: PastelTone | null }
  | { kind: "data_url"; url: string };

export type DetailView =
  | {
      kind: "file_meta";
      path: string;
      isDir: boolean;
      sizeBytes?: number | null;
      modifiedMs?: number | null;
      extension?: string | null;
    }
  | {
      kind: "translation";
      sourceLang: string;
      targetLang: string;
      sourceText: string;
      translatedText: string;
      providerLabel: string;
      cached: boolean;
      note?: string | null;
    }
  | {
      kind: "color_swatch";
      hex: string;
      rgb: string;
      hsl: string;
    }
  | {
      kind: "rich_text";
      title: string;
      subtitle?: string | null;
      body: string;
      mono: boolean;
      badges: PaletteBadge[];
    }
  | {
      kind: "terminal_stream";
      taskId?: string | null;
      command: string;
      cwd?: string | null;
      stdout: string;
      stderr: string;
      running: boolean;
      exitCode?: number | null;
      durationMs?: number | null;
    };

export interface ScopeBadgeDto {
  id: string;
  trigger: string;
  label: string;
  tone: PastelTone;
}

export interface ConfirmationPrompt {
  prompt: string;
  commandPreview?: string | null;
}

export interface ClipboardEntryDto {
  id: string;
  kind: ClipKind;
  mime: string;
  sha256: string;
  byteSize: number;
  previewText: string;
  inlineText?: string | null;
  thumbDataUrl?: string | null;
  thumbPath?: string | null;
  blobPath?: string | null;
  imageWidth?: number | null;
  imageHeight?: number | null;
  originDeviceId: string;
  originPlatform: OriginPlatform;
  sourceApp?: string | null;
  createdAtMs: number;
  pinned: boolean;
  isTextComplete?: boolean;
  localFilePaths?: string[] | null;
}

export interface PaletteResultItem {
  id: string;
  title: string;
  subtitle: string;
  category: PaletteCategory;
  score: number;
  matchIndices: number[];
  iconPath?: string | null;
  commandId?: string | null;
  appPath?: string | null;
  calculatorValue?: string | null;
  clip?: ClipboardEntryDto | null;
  providerId?: string | null;
  badge?: PaletteBadge | null;
  icon?: IconRef | null;
  actions?: PaletteAction[];
  preview?: DetailView | null;
  payload?: unknown;
  highlightCard?: boolean;
  risk?: RiskLevel;
}

export interface PaletteSearchResponse {
  items: PaletteResultItem[];
  totalCount: number;
  indexedAppCount: number;
  clipboardCount: number;
  pinnedCount?: number;
  hasMore?: boolean;
  commandCount?: number;
  queryId?: number;
  activeScope?: ScopeBadgeDto | null;
  pendingProviders?: string[];
}

export interface ExecutePaletteItemResponse {
  action: string;
  message: string;
  keepOpen?: boolean;
  detail?: DetailView | null;
  taskId?: string | null;
  replaceQuery?: string | null;
  needsConfirmation?: ConfirmationPrompt | null;
}

export interface SearchPatchEvent {
  queryId: number;
  providerId: string;
  items: PaletteResultItem[];
  done: boolean;
  error?: string | null;
}

export interface TaskStreamEvent {
  taskId: string;
  command: string;
  cwd?: string | null;
  chunk: string;
  stream: "stdout" | "stderr";
  done: boolean;
  exitCode?: number | null;
  durationMs?: number | null;
}

export interface TogglePinClipResponse {
  id: string;
  pinned: boolean;
}

export interface DeleteClipResponse {
  deleted: boolean;
}

export interface ClearUnpinnedClipsResponse {
  removedCount: number;
}

export interface RefreshAppIndexResponse {
  indexedAppCount: number;
}

export type TranslatorBackend = "free" | "openai_compatible" | "deepl";

export interface FileSearchSettings {
  enabled: boolean;
  trigger: string;
  ambientEnabled: boolean;
  everythingInstance: string;
  maxResults: number;
}

export interface SmartEvalSettings {
  enabled: boolean;
  defaultCurrency: string;
  currencyAutoRefresh: boolean;
}

export interface TranslatorSettings {
  enabled: boolean;
  trigger: string;
  backend: TranslatorBackend;
  defaultTargetLang: string;
  openaiBaseUrl: string;
  openaiModel: string;
  deeplPro: boolean;
  hasOpenaiKey: boolean;
  hasDeeplKey: boolean;
}

export interface ShellSettings {
  enabled: boolean;
  trigger: string;
  confirmDestructive: boolean;
  preferredTerminal: string;
  sshEnabled: boolean;
}

export interface QuicklinkConfig {
  id: string;
  keyword: string;
  title: string;
  urlTemplate: string;
}

export interface QuicklinksSettings {
  enabled: boolean;
  items: QuicklinkConfig[];
}

export interface ExtensionsSettings {
  fileSearch: FileSearchSettings;
  smartEval: SmartEvalSettings;
  translator: TranslatorSettings;
  shell: ShellSettings;
  quicklinks: QuicklinksSettings;
  systemActionsEnabled: boolean;
  devUtilsEnabled: boolean;
  disabledPlugins: string[];
  pluginConfigs: Record<string, Record<string, unknown>>;
}

export interface FileTransferSettings {
  enabled: boolean;
  receiveDir: string;
  clipboardFileSyncEnabled: boolean;
  clipboardAutoPullMaxMb: number;
  autoAcceptFromPaired: boolean;
  modifyClipboardOnReceive: boolean;
}

export type FileTransferSourceMode =
  | "explicit_send"
  | "clipboard_auto"
  | "clipboard_pull";

export type TransferDirection = "send" | "receive";

export type TransferChannel = "lan_p2p" | "relay";

export type TransferStatus =
  | "queued"
  | "offering"
  | "transferring"
  | "available_to_pull"
  | "completed"
  | "failed"
  | "cancelled";

export interface TransferFileItemDto {
  fileIndex: number;
  fileName: string;
  byteSize: number;
  transferredBytes: number;
  sha256: string;
  mime: string;
  localPath?: string | null;
  status: TransferStatus;
  error?: string | null;
}

export interface FileTransferDto {
  transferId: string;
  direction: TransferDirection;
  channel: TransferChannel;
  sourceMode: FileTransferSourceMode;
  peerDeviceId: string;
  status: TransferStatus;
  files: TransferFileItemDto[];
  totalBytes: number;
  transferredBytes: number;
  speedBytesPerSec: number;
  createdAtMs: number;
  updatedAtMs: number;
  error?: string | null;
  skippedDirectories?: number;
}

export interface FileRefEntryDto {
  fileName: string;
  byteSize: number;
  sha256: string;
  mime: string;
  relayAvailable?: boolean;
}

export interface FileRefPayloadDto {
  version: number;
  transferId: string;
  sourceMode: FileTransferSourceMode;
  files: FileRefEntryDto[];
  totalBytes: number;
}

export interface FileDropHoverEvent {
  active: boolean;
  count: number;
}

export interface AppSettings {
  theme: ThemeMode;
  locale: LocaleCode;
  hotkey: string;
  homeScreenMode?: HomeScreenMode;
  autoClearSearch: AutoClearSearchMode;
  idleMemoryReclaim: IdleMemoryReclaimMode;
  maxClipboardItems: number;
  clipboardRetentionDays: number;
  denylistApps: string[];
  launchAtLogin: boolean;
  autoCheckUpdates: boolean;
  syncEnabled: boolean;
  syncMode: SyncMode;
  relayUrl: string;
  deviceId: string;
  autoCopyRemoteText: boolean;
  autoReplaceMode: AutoReplaceClipboardMode;
  autoReplaceMaxImageMb: number;
  autoReplaceCatchup: boolean;
  hasSyncToken: boolean;
  lanPort: number;
  lanDiscoveryEnabled: boolean;
  lanPeers: string[];
  hasLanSecret: boolean;
  fileTransfer?: FileTransferSettings;
  extensions?: ExtensionsSettings;
}

export type UpdatePhase =
  | "idle"
  | "checking"
  | "up_to_date"
  | "available"
  | "downloading"
  | "verifying"
  | "installing"
  | "error";

export interface UpdateStatusDto {
  phase: UpdatePhase;
  currentVersion: string;
  latestVersion?: string | null;
  releaseTag?: string | null;
  releaseNotes?: string | null;
  releaseUrl?: string | null;
  publishedAt?: string | null;
  assetName?: string | null;
  assetSize?: number | null;
  downloadedBytes: number;
  totalBytes?: number | null;
  canSelfInstall: boolean;
  checkedAtMs?: number | null;
  message?: string | null;
  noReleaseYet?: boolean;
  blockedReason?: string | null;
}

export interface UpdateApplyResultDto {
  success: boolean;
  fromVersion: string;
  toVersion: string;
  toTag: string;
  error?: string | null;
  appliedAtMs: number;
}

export interface SyncStatusDto {
  mode: SyncMode;
  state: SyncStateKind;
  latestSeq: number;
  latencyMs?: number | null;
  pendingCount: number;
  connectedPeers: number;
  listenPort?: number | null;
  peers: LanPeerDto[];
  message?: string | null;
  autoReplacePaused?: boolean;
}

export type SettingFieldKind =
  | "boolean"
  | "string"
  | "number"
  | "select"
  | "secret";

export interface SettingOption {
  value: string;
  label: string;
}

export interface SettingFieldSchema {
  key: string;
  label: string;
  description?: string | null;
  kind: SettingFieldKind;
  defaultValue?: unknown;
  required?: boolean;
  placeholder?: string | null;
  options?: SettingOption[];
  min?: number | null;
  max?: number | null;
}

export type ExtensionTier = "builtin" | "external";

export type ExtensionHealthState =
  | "ready"
  | "degraded"
  | "unavailable"
  | "disabled";

export interface ExtensionSummaryDto {
  id: string;
  name: string;
  description: string;
  version: string;
  tier: ExtensionTier;
  enabled: boolean;
  triggers: string[];
  health: ExtensionHealthState;
  healthMessage?: string | null;
  permissions: string[];
  settingsSchema: SettingFieldSchema[];
}

export interface CancelStreamTaskParams {
  taskId: string;
}

export interface CancelStreamTaskResponse {
  cancelled: boolean;
}

export interface SaveProviderSecretParams {
  providerId: string;
  key: string;
  value: string;
}

export interface SaveProviderSecretResponse {
  saved: boolean;
}

export interface ClearProviderSecretParams {
  providerId: string;
  key: string;
}

export interface ClearProviderSecretResponse {
  saved: boolean;
}

export interface FileSearchTestDto {
  ok: boolean;
  backendName: string;
  version?: string | null;
  message: string;
  latencyMs?: number | null;
}

export interface CurrencyRatesRefreshDto {
  ok: boolean;
  source: string;
  currencyCount: number;
  updatedAtMs?: number | null;
  message: string;
}

export interface SaveSyncTokenParams {
  token: string;
}

export interface SaveSyncTokenResponse {
  hasSyncToken: boolean;
}

export interface SaveLanSecretParams {
  secret: string;
}

export interface SaveLanSecretResponse {
  hasLanSecret: boolean;
}

export interface TestSyncConnectionParams {
  relayUrl: string;
  token?: string | null;
}

export interface SyncConnectionTestDto {
  ok: boolean;
  version?: string | null;
  latestSeq?: number | null;
  connectedDevices?: number | null;
  latencyMs?: number | null;
  errorCode?: string | null;
  message: string;
}

export interface SearchPaletteParams {
  query: string;
  tab: PaletteTab;
  limit: number;
  offset?: number;
  queryId?: number;
  scope?: string | null;
}

export interface ExecutePaletteItemParams {
  id: string;
  category: PaletteCategory;
  mode: ExecuteMode;
  actionId?: string | null;
  providerId?: string | null;
  payload?: unknown;
  confirmed?: boolean;
}

export interface TogglePinClipParams {
  id: string;
}

export interface DeleteClipParams {
  id: string;
}

export interface UpdateSettingsParams {
  settings: AppSettings;
}

export type MergeSeparatorPreset = "newline" | "blank_line" | "space" | "custom";

export type MergeClipIssueKind =
  | "not_found"
  | "unsupported_kind"
  | "truncated_legacy"
  | "missing_blob"
  | "integrity_mismatch"
  | "privacy_blocked";

export interface MergeClipIssueDto {
  id: string;
  previewText?: string | null;
  kind: MergeClipIssueKind;
  storedBytes?: number | null;
  expectedBytes?: number | null;
  sourceApp?: string | null;
  message: string;
}

export interface MergedClipEntrySummaryDto {
  id: string;
  previewText: string;
  byteSize: number;
  complete: boolean;
  sourceApp?: string | null;
}

export interface MergeClipsPreviewDto {
  entries: MergedClipEntrySummaryDto[];
  separator: string;
  mergedText: string;
  totalBytes: number;
  totalChars: number;
  complete: boolean;
  issues: MergeClipIssueDto[];
}

export interface CopyMergedClipsResponse {
  itemCount: number;
  byteSize: number;
  charCount: number;
  sha256: string;
}

export interface MergeClipsParams {
  ids: string[];
  separator: string;
}
