export type PaletteTab = "all" | "apps" | "clipboard" | "pinned";

export type PaletteCategory = "app" | "command" | "clipboard" | "calculator";

export type ClipKind = "text" | "image" | "file_ref";

export type OriginPlatform = "macos" | "windows" | "ios" | "linux";

export type ExecuteMode = "default" | "copy_plain";

export type ThemeMode = "light" | "dark" | "system";

export type ResolvedTheme = "light" | "dark";

export type LocaleCode = "en" | "zh-CN";

export type SyncStateKind =
  | "disabled"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "auth_error";

export type SettingsSectionId =
  | "general"
  | "clipboard"
  | "privacy"
  | "sync"
  | "appearance";

export interface ClipboardEntryDto {
  id: string;
  kind: ClipKind;
  mime: string;
  sha256: string;
  byteSize: number;
  previewText: string;
  inlineText?: string | null;
  thumbDataUrl?: string | null;
  blobPath?: string | null;
  imageWidth?: number | null;
  imageHeight?: number | null;
  originDeviceId: string;
  originPlatform: OriginPlatform;
  sourceApp?: string | null;
  createdAtMs: number;
  pinned: boolean;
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
}

export interface PaletteSearchResponse {
  items: PaletteResultItem[];
  totalCount: number;
  indexedAppCount: number;
  clipboardCount: number;
}

export interface ExecutePaletteItemResponse {
  action: string;
  message: string;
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

export interface AppSettings {
  theme: ThemeMode;
  locale: LocaleCode;
  hotkey: string;
  maxClipboardItems: number;
  clipboardRetentionDays: number;
  denylistApps: string[];
  launchAtLogin: boolean;
  syncEnabled: boolean;
  relayUrl: string;
  deviceId: string;
  autoCopyRemoteText: boolean;
  hasSyncToken: boolean;
}

export interface SyncStatusDto {
  state: SyncStateKind;
  latestSeq: number;
  latencyMs?: number | null;
  pendingCount: number;
  message?: string | null;
}

export interface SaveSyncTokenParams {
  token: string;
}

export interface SaveSyncTokenResponse {
  hasSyncToken: boolean;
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
}

export interface ExecutePaletteItemParams {
  id: string;
  category: PaletteCategory;
  mode: ExecuteMode;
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
