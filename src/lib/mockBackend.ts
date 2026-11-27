import type {
  AppSettings,
  ClearUnpinnedClipsResponse,
  ClipboardEntryDto,
  DeleteClipParams,
  DeleteClipResponse,
  ExecutePaletteItemParams,
  ExecutePaletteItemResponse,
  LanPeerDto,
  LocaleCode,
  PaletteResultItem,
  PaletteSearchResponse,
  RefreshAppIndexResponse,
  SaveLanSecretParams,
  SaveLanSecretResponse,
  SaveSyncTokenParams,
  SaveSyncTokenResponse,
  SearchPaletteParams,
  SyncConnectionTestDto,
  SyncMode,
  SyncStateKind,
  SyncStatusDto,
  TestSyncConnectionParams,
  TogglePinClipParams,
  TogglePinClipResponse,
  UpdateSettingsParams,
} from "../types/ipc";
import { evaluateCalculator } from "./calculator";
import { fuzzyScoreText } from "./fuzzy";

const SETTINGS_STORAGE_KEY = "palex:settings:v1";

export const DEFAULT_DENYLIST_APPS: readonly string[] = [
  "1Password",
  "com.1password",
  "Bitwarden",
  "com.bitwarden",
  "KeePassXC",
  "org.keepassxc",
  "Keychain Access",
  "com.apple.keychainaccess",
  "LastPass",
  "Dashlane",
  "Enpass",
  "Secrets",
];

function createWarmStudioCardThumb(
  accentHex: string,
  secondaryHex: string,
  label: string,
  dims: string,
): string {
  const svg = [
    "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 320 200'>",
    "<rect width='320' height='200' rx='14' fill='#f5f3ef'/>",
    "<rect x='16' y='16' width='288' height='168' rx='12' fill='#ffffff' stroke='rgba(70,52,28,0.12)'/>",
    `<rect x='28' y='28' width='124' height='64' rx='10' fill='${accentHex}'/>`,
    `<rect x='164' y='28' width='128' height='28' rx='8' fill='${secondaryHex}'/>`,
    "<rect x='164' y='64' width='96' height='12' rx='6' fill='#e7e2d9'/>",
    "<rect x='164' y='82' width='72' height='10' rx='5' fill='#f1ede6'/>",
    "<rect x='28' y='106' width='264' height='1' fill='rgba(70,52,28,0.1)'/>",
    "<rect x='28' y='120' width='80' height='24' rx='12' fill='#e4efe2'/>",
    "<rect x='116' y='120' width='80' height='24' rx='12' fill='#e1ecf5'/>",
    "<rect x='204' y='120' width='88' height='24' rx='12' fill='#fae5d8'/>",
    `<text x='28' y='168' font-family='system-ui,sans-serif' font-size='11' font-weight='600' fill='#625c53'>${label}</text>`,
    `<text x='292' y='168' text-anchor='end' font-family='ui-monospace,monospace' font-size='11' fill='#6e685e'>${dims}</text>`,
    "</svg>",
  ].join("");
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

interface MockAppEntry {
  id: string;
  title: string;
  subtitle: string;
  appPath: string;
  keywords: string[];
}

interface MockCommandEntry {
  id: string;
  commandId: string;
  title: string;
  subtitle: string;
  keywords: string[];
}

const MOCK_APPS: MockAppEntry[] = [
  {
    id: "app:notes",
    title: "Notes",
    subtitle: "/System/Applications/Notes.app",
    appPath: "/System/Applications/Notes.app",
    keywords: ["memo", "writing", "journal"],
  },
  {
    id: "app:arc",
    title: "Arc",
    subtitle: "/Applications/Arc.app",
    appPath: "/Applications/Arc.app",
    keywords: ["browser", "web", "tabs"],
  },
  {
    id: "app:vscode",
    title: "Visual Studio Code",
    subtitle: "/Applications/Visual Studio Code.app",
    appPath: "/Applications/Visual Studio Code.app",
    keywords: ["code", "editor", "ide", "vsc"],
  },
  {
    id: "app:figma",
    title: "Figma",
    subtitle: "/Applications/Figma.app",
    appPath: "/Applications/Figma.app",
    keywords: ["design", "canvas", "ui"],
  },
  {
    id: "app:terminal",
    title: "Terminal",
    subtitle: "/System/Applications/Utilities/Terminal.app",
    appPath: "/System/Applications/Utilities/Terminal.app",
    keywords: ["shell", "zsh", "cli"],
  },
  {
    id: "app:linear",
    title: "Linear",
    subtitle: "/Applications/Linear.app",
    appPath: "/Applications/Linear.app",
    keywords: ["issues", "roadmap", "tasks"],
  },
  {
    id: "app:safari",
    title: "Safari",
    subtitle: "/System/Applications/Safari.app",
    appPath: "/System/Applications/Safari.app",
    keywords: ["browser", "apple", "web"],
  },
  {
    id: "app:finder",
    title: "Finder",
    subtitle: "/System/Library/CoreServices/Finder.app",
    appPath: "/System/Library/CoreServices/Finder.app",
    keywords: ["files", "folders", "disk"],
  },
];

const MOCK_COMMANDS: MockCommandEntry[] = [
  {
    id: "cmd:settings",
    commandId: "cmd:settings",
    title: "Open Settings",
    subtitle: "Configure theme, language, retention, and privacy denylist",
    keywords: ["preferences", "config", "theme", "language", "settings"],
  },
  {
    id: "cmd:refresh_apps",
    commandId: "cmd:refresh_apps",
    title: "Refresh Application Index",
    subtitle: "Rescan installed desktop applications and icons",
    keywords: ["reload", "rescan", "apps", "index"],
  },
  {
    id: "cmd:clear_clipboard",
    commandId: "cmd:clear_clipboard",
    title: "Clear Unpinned Clipboard History",
    subtitle: "Remove all unpinned items while keeping pinned clips",
    keywords: ["wipe", "reset", "history", "clipboard", "clear"],
  },
  {
    id: "cmd:toggle_theme",
    commandId: "cmd:toggle_theme",
    title: "Toggle Light / Dark Theme",
    subtitle: "Switch between Warm Paper Light and Espresso Charcoal Dark",
    keywords: ["appearance", "dark", "light", "theme"],
  },
  {
    id: "cmd:quit",
    commandId: "cmd:quit",
    title: "Quit Palex",
    subtitle: "Exit the local launcher and clipboard agent",
    keywords: ["exit", "close", "quit"],
  },
];

function createInitialClips(nowMs: number): ClipboardEntryDto[] {
  return [
    {
      id: "clip:rust-lint",
      kind: "text",
      mime: "text/plain",
      sha256: "9b4a2f7e81d0c35e4a1c8b92f0d7e3148a9c61b0e2f3a7d5c8910e4b7a2c6f11",
      byteSize: 54,
      previewText: "cargo clippy --workspace --all-targets -- -D warnings",
      inlineText: "cargo clippy --workspace --all-targets -- -D warnings",
      originDeviceId: "studio-macbook",
      originPlatform: "macos",
      sourceApp: "Visual Studio Code",
      createdAtMs: nowMs - 3 * 60 * 1000,
      pinned: true,
    },
    {
      id: "clip:palette-spec-img",
      kind: "image",
      mime: "image/webp",
      sha256: "4e81d7a9c0f3b2168e54d9a1c72f0384b6e1c9d2a7f0841b3c5e9a2d6f180b42",
      byteSize: 84210,
      previewText: "Warm Paper Studio Palette Spec (1280 x 800)",
      thumbDataUrl: createWarmStudioCardThumb(
        "#cf4529",
        "#f1ebe0",
        "Warm Paper Tokens",
        "1280x800",
      ),
      blobPath: "blobs/4e81d7a9.webp",
      imageWidth: 1280,
      imageHeight: 800,
      originDeviceId: "iphone-studio",
      originPlatform: "ios",
      sourceApp: "Photos",
      createdAtMs: nowMs - 14 * 60 * 1000,
      pinned: true,
    },
    {
      id: "clip:tauri-ipc-url",
      kind: "text",
      mime: "text/plain",
      sha256: "7c29e1b5a4d0f8362e91c4b7a805d3f16e2a9c4b7d10e5f83a2c6b9d0e4f1a83",
      byteSize: 44,
      previewText: "https://v2.tauri.app/develop/calling-rust/",
      inlineText: "https://v2.tauri.app/develop/calling-rust/",
      originDeviceId: "studio-macbook",
      originPlatform: "macos",
      sourceApp: "Arc",
      createdAtMs: nowMs - 28 * 60 * 1000,
      pinned: false,
    },
    {
      id: "clip:release-notes",
      kind: "text",
      mime: "text/plain",
      sha256: "3a6c8e1f5b2d9047c1e3a5b8d2f46091a7c3e5b8d1f2a4c6e8b0d2f4a6c8e012",
      byteSize: 218,
      previewText:
        "Phase 1 launch checklist: verify <1.5 idle wakeups/s, enforce ConcealedType privacy guard, confirm 64px icon disk cache cap, and run dual-theme contrast review.",
      inlineText: [
        "Phase 1 launch checklist:",
        "- Verify < 1.5 idle wakeups/s on macOS and Windows",
        "- Enforce ConcealedType / TransientType privacy guard",
        "- Confirm 64px icon disk cache cap and <= 16 MB thumbnail LRU",
        "- Run dual-theme contrast review in Light and Dark",
      ].join("\n"),
      originDeviceId: "workstation-win",
      originPlatform: "windows",
      sourceApp: "Windows Terminal",
      createdAtMs: nowMs - 2 * 60 * 60 * 1000,
      pinned: false,
    },
    {
      id: "clip:figma-card-img",
      kind: "image",
      mime: "image/webp",
      sha256: "1f90c3b6e2a8d4519c73e1b4a6d8f025c9e1a3b5d7f90246a8c0e2b4d6f8a135",
      byteSize: 52480,
      previewText: "Settings Sidebar Geometry Reference (960 x 600)",
      thumbDataUrl: createWarmStudioCardThumb(
        "#25666a",
        "#ece6f4",
        "Sidebar Tile Grid",
        "960x600",
      ),
      blobPath: "blobs/1f90c3b6.webp",
      imageWidth: 960,
      imageHeight: 600,
      originDeviceId: "studio-macbook",
      originPlatform: "macos",
      sourceApp: "Figma",
      createdAtMs: nowMs - 5 * 60 * 60 * 1000,
      pinned: false,
    },
    {
      id: "clip:color-tokens",
      kind: "text",
      mime: "text/plain",
      sha256: "6d2e4f8a1c3b5079e2d4f6a8c0b13579d2e4f6a8c0b1d3e5f7a9c1b3d5e7f901",
      byteSize: 132,
      previewText:
        "Warm Paper Studio accents: Terracotta #cf4529 (Light) and Coral #f0785d (Dark) over warm linen #f5f3ef and espresso charcoal #1f1e1c.",
      inlineText:
        "Warm Paper Studio accents: Terracotta #cf4529 (Light) and Coral #f0785d (Dark) over warm linen #f5f3ef and espresso charcoal #1f1e1c.",
      originDeviceId: "iphone-studio",
      originPlatform: "ios",
      sourceApp: "Notes",
      createdAtMs: nowMs - 26 * 60 * 60 * 1000,
      pinned: false,
    },
  ];
}

export function detectInitialLocale(): LocaleCode {
  if (typeof navigator !== "undefined" && typeof navigator.language === "string") {
    if (navigator.language.toLowerCase().startsWith("zh")) {
      return "zh-CN";
    }
  }
  return "en";
}

const DEFAULT_LAN_PORT = 48787;

function clampLanPort(port: unknown): number {
  if (typeof port === "number" && Number.isFinite(port)) {
    const rounded = Math.round(port);
    if (rounded >= 1024 && rounded <= 65535) {
      return rounded;
    }
  }
  return DEFAULT_LAN_PORT;
}

function createMockMulticastPeers(nowMs: number, port: number): LanPeerDto[] {
  return [
    {
      deviceId: "macbook-air-m3",
      platform: "macos",
      address: `192.168.1.18:${port}`,
      connected: true,
      latencyMs: 1,
      lastSeenMs: nowMs - 2000,
      discoveredVia: "multicast",
    },
    {
      deviceId: "workstation-win",
      platform: "windows",
      address: `192.168.1.42:${port}`,
      connected: true,
      latencyMs: 2,
      lastSeenMs: nowMs - 4500,
      discoveredVia: "multicast",
    },
  ];
}

function buildManualPeerDtos(manualPeers: string[], nowMs: number): LanPeerDto[] {
  return manualPeers.map((address, index) => {
    const hostPart = address.replace(/^\[|\].*$/g, "").split(":")[0] || `peer-${index + 1}`;
    const safeId = hostPart.replace(/[^a-zA-Z0-9-]/g, "-").slice(0, 20);
    return {
      deviceId: `lan-${safeId}`,
      platform: "linux",
      address,
      connected: true,
      latencyMs: 3 + index,
      lastSeenMs: nowMs - 1500,
      discoveredVia: "manual",
    };
  });
}

function createDefaultSettings(): AppSettings {
  return {
    theme: "light",
    locale: detectInitialLocale(),
    hotkey: "CmdOrCtrl+Shift+Space",
    maxClipboardItems: 500,
    clipboardRetentionDays: 30,
    denylistApps: [...DEFAULT_DENYLIST_APPS],
    launchAtLogin: true,
    syncEnabled: false,
    syncMode: "relay",
    relayUrl: "",
    deviceId: "mac-studio01",
    autoCopyRemoteText: false,
    hasSyncToken: false,
    lanPort: DEFAULT_LAN_PORT,
    lanDiscoveryEnabled: true,
    lanPeers: [],
    hasLanSecret: false,
  };
}

function loadPersistedSettings(): AppSettings {
  const defaults = createDefaultSettings();
  if (typeof window === "undefined") {
    return defaults;
  }
  const params = new URLSearchParams(window.location.search);
  const queryTheme = params.get("theme");
  const queryLocale = params.get("locale");
  const querySyncState = params.get("syncState");
  const querySyncMode = params.get("syncMode");
  const queryLanPeer = params.get("lanPeer");
  const themeOverride =
    queryTheme === "light" || queryTheme === "dark" || queryTheme === "system"
      ? queryTheme
      : null;
  const localeOverride =
    queryLocale === "en" || queryLocale === "zh-CN" ? queryLocale : null;
  const syncModeOverride: SyncMode | null =
    querySyncMode === "relay" || querySyncMode === "lan_p2p" ? querySyncMode : null;

  let base = defaults;
  try {
    const raw = window.localStorage.getItem(SETTINGS_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<AppSettings>;
      const validTheme =
        parsed.theme === "light" || parsed.theme === "dark" || parsed.theme === "system"
          ? parsed.theme
          : defaults.theme;
      const validLocale =
        parsed.locale === "en" || parsed.locale === "zh-CN"
          ? parsed.locale
          : defaults.locale;
      const validSyncMode: SyncMode =
        parsed.syncMode === "relay" || parsed.syncMode === "lan_p2p"
          ? parsed.syncMode
          : defaults.syncMode;
      base = {
        theme: validTheme,
        locale: validLocale,
        hotkey:
          typeof parsed.hotkey === "string" && parsed.hotkey.trim()
            ? parsed.hotkey
            : defaults.hotkey,
        maxClipboardItems:
          typeof parsed.maxClipboardItems === "number" && parsed.maxClipboardItems >= 50
            ? Math.min(5000, Math.round(parsed.maxClipboardItems))
            : defaults.maxClipboardItems,
        clipboardRetentionDays:
          typeof parsed.clipboardRetentionDays === "number" &&
          parsed.clipboardRetentionDays >= 1
            ? Math.min(365, Math.round(parsed.clipboardRetentionDays))
            : defaults.clipboardRetentionDays,
        denylistApps: Array.isArray(parsed.denylistApps)
          ? parsed.denylistApps.filter(
              (v): v is string => typeof v === "string" && v.trim().length > 0,
            )
          : defaults.denylistApps,
        launchAtLogin:
          typeof parsed.launchAtLogin === "boolean"
            ? parsed.launchAtLogin
            : defaults.launchAtLogin,
        syncEnabled:
          typeof parsed.syncEnabled === "boolean" ? parsed.syncEnabled : defaults.syncEnabled,
        syncMode: validSyncMode,
        relayUrl:
          typeof parsed.relayUrl === "string" ? parsed.relayUrl.trim() : defaults.relayUrl,
        deviceId:
          typeof parsed.deviceId === "string" && parsed.deviceId.trim()
            ? parsed.deviceId.trim()
            : defaults.deviceId,
        autoCopyRemoteText:
          typeof parsed.autoCopyRemoteText === "boolean"
            ? parsed.autoCopyRemoteText
            : defaults.autoCopyRemoteText,
        hasSyncToken: false,
        lanPort: clampLanPort(parsed.lanPort),
        lanDiscoveryEnabled:
          typeof parsed.lanDiscoveryEnabled === "boolean"
            ? parsed.lanDiscoveryEnabled
            : defaults.lanDiscoveryEnabled,
        lanPeers: Array.isArray(parsed.lanPeers)
          ? parsed.lanPeers.filter(
              (v): v is string => typeof v === "string" && v.trim().length > 0,
            )
          : defaults.lanPeers,
        hasLanSecret: false,
      };
    }
  } catch {
    base = defaults;
  }

  const effectiveMode = syncModeOverride ?? base.syncMode;
  const activeQuerySync =
    querySyncState === "connected" ||
    querySyncState === "connecting" ||
    querySyncState === "reconnecting" ||
    querySyncState === "auth_error";

  const seededLanPeers =
    queryLanPeer && queryLanPeer.trim()
      ? Array.from(new Set([...base.lanPeers, queryLanPeer.trim()]))
      : base.lanPeers;

  return {
    ...base,
    theme: themeOverride ?? base.theme,
    locale: localeOverride ?? base.locale,
    syncMode: effectiveMode,
    syncEnabled: activeQuerySync ? true : base.syncEnabled,
    relayUrl:
      !base.relayUrl && effectiveMode === "relay" && activeQuerySync
        ? "https://relay.example.com"
        : base.relayUrl,
    lanPeers: seededLanPeers,
  };
}

function persistSettings(settings: AppSettings): void {
  if (typeof window === "undefined") return;
  try {
    const { hasSyncToken: _omitToken, hasLanSecret: _omitLanSecret, ...nonSecret } = settings;
    void _omitToken;
    void _omitLanSecret;
    window.localStorage.setItem(SETTINGS_STORAGE_KEY, JSON.stringify(nonSecret));
  } catch {
    // Ignore storage quota or sandbox errors.
  }
}

function resolveInitialPreviewSyncStatus(settings: AppSettings): SyncStatusDto {
  const mode = settings.syncMode;
  if (typeof window !== "undefined") {
    const params = new URLSearchParams(window.location.search);
    const raw = params.get("syncState") as SyncStateKind | null;
    if (mode === "lan_p2p") {
      if (raw === "connected") {
        const now = Date.now();
        const multicastPeers = createMockMulticastPeers(now, settings.lanPort);
        const manualPeers = buildManualPeerDtos(settings.lanPeers, now);
        const peers = [...multicastPeers, ...manualPeers];
        return {
          mode: "lan_p2p",
          state: "connected",
          latestSeq: 0,
          latencyMs: 2,
          pendingCount: 0,
          connectedPeers: peers.filter((p) => p.connected).length,
          listenPort: settings.lanPort,
          peers,
          message: null,
        };
      }
      if (raw === "connecting") {
        return {
          mode: "lan_p2p",
          state: "connecting",
          latestSeq: 0,
          latencyMs: null,
          pendingCount: 0,
          connectedPeers: 0,
          listenPort: settings.lanPort,
          peers: [],
          message: null,
        };
      }
      if (raw === "auth_error") {
        return {
          mode: "lan_p2p",
          state: "auth_error",
          latestSeq: 0,
          latencyMs: null,
          pendingCount: 0,
          connectedPeers: 0,
          listenPort: settings.lanPort,
          peers: [],
          message: "LAN peer rejected pairing key (handshake auth failed)",
        };
      }
    } else {
      if (raw === "connected") {
        return {
          mode: "relay",
          state: "connected",
          latestSeq: 42,
          latencyMs: 8,
          pendingCount: 0,
          connectedPeers: 0,
          listenPort: null,
          peers: [],
          message: null,
        };
      }
      if (raw === "reconnecting") {
        return {
          mode: "relay",
          state: "reconnecting",
          latestSeq: 42,
          latencyMs: null,
          pendingCount: 2,
          connectedPeers: 0,
          listenPort: null,
          peers: [],
          message: "Relay unreachable; retrying with backoff",
        };
      }
      if (raw === "auth_error") {
        return {
          mode: "relay",
          state: "auth_error",
          latestSeq: 0,
          latencyMs: null,
          pendingCount: 0,
          connectedPeers: 0,
          listenPort: null,
          peers: [],
          message: "Relay rejected Bearer token (401 unauthorized)",
        };
      }
      if (raw === "connecting") {
        return {
          mode: "relay",
          state: "connecting",
          latestSeq: 0,
          latencyMs: null,
          pendingCount: 0,
          connectedPeers: 0,
          listenPort: null,
          peers: [],
          message: null,
        };
      }
    }
  }
  return {
    mode,
    state: "disabled",
    latestSeq: 0,
    latencyMs: null,
    pendingCount: 0,
    connectedPeers: 0,
    listenPort: null,
    peers: [],
    message: null,
  };
}

type ClipboardListener = () => void;
type SettingsListener = (settings: AppSettings) => void;
type SyncStatusListener = (status: SyncStatusDto) => void;

class MockPalexBackend {
  private clips: ClipboardEntryDto[] = createInitialClips(Date.now());
  private settings: AppSettings = loadPersistedSettings();
  private syncToken: string | null =
    typeof window !== "undefined" &&
    (new URLSearchParams(window.location.search).get("syncMode") ?? "relay") !== "lan_p2p" &&
    ["connected", "reconnecting"].includes(
      new URLSearchParams(window.location.search).get("syncState") ?? "",
    )
      ? "preview-keychain-token"
      : null;
  private lanSecret: string | null =
    typeof window !== "undefined" &&
    new URLSearchParams(window.location.search).get("syncMode") === "lan_p2p" &&
    ["connected", "connecting"].includes(
      new URLSearchParams(window.location.search).get("syncState") ?? "",
    )
      ? "palex-demo-94k2-m7p3"
      : null;
  private syncStatus: SyncStatusDto = resolveInitialPreviewSyncStatus(this.settings);
  private readonly clipboardListeners = new Set<ClipboardListener>();
  private readonly settingsListeners = new Set<SettingsListener>();
  private readonly syncStatusListeners = new Set<SyncStatusListener>();

  reset(overrides?: {
    settings?: Partial<AppSettings>;
    clips?: ClipboardEntryDto[];
    syncToken?: string | null;
    lanSecret?: string | null;
    syncStatus?: SyncStatusDto;
  }): void {
    this.clips = overrides?.clips
      ? overrides.clips.map((c) => ({ ...c }))
      : createInitialClips(Date.now());
    const defaults = createDefaultSettings();
    this.syncToken = overrides?.syncToken ?? null;
    this.lanSecret = overrides?.lanSecret ?? null;
    this.settings = {
      ...defaults,
      ...overrides?.settings,
      denylistApps: overrides?.settings?.denylistApps
        ? [...overrides.settings.denylistApps]
        : [...defaults.denylistApps],
      lanPeers: overrides?.settings?.lanPeers
        ? [...overrides.settings.lanPeers]
        : [...defaults.lanPeers],
      lanPort: clampLanPort(overrides?.settings?.lanPort ?? defaults.lanPort),
      hasSyncToken: this.syncToken !== null,
      hasLanSecret: this.lanSecret !== null,
    };
    this.syncStatus = overrides?.syncStatus
      ? {
          ...overrides.syncStatus,
          peers: overrides.syncStatus.peers.map((p) => ({ ...p })),
        }
      : resolveInitialPreviewSyncStatus(this.settings);
    persistSettings(this.settings);
  }

  onClipboardUpdated(listener: ClipboardListener): () => void {
    this.clipboardListeners.add(listener);
    return () => {
      this.clipboardListeners.delete(listener);
    };
  }

  onSettingsUpdated(listener: SettingsListener): () => void {
    this.settingsListeners.add(listener);
    return () => {
      this.settingsListeners.delete(listener);
    };
  }

  onSyncStatus(listener: SyncStatusListener): () => void {
    this.syncStatusListeners.add(listener);
    return () => {
      this.syncStatusListeners.delete(listener);
    };
  }

  setSyncStatusForTest(next: SyncStatusDto): void {
    this.syncStatus = {
      ...next,
      peers: next.peers.map((p) => ({ ...p })),
    };
    this.emitSyncStatus();
  }

  private emitClipboardUpdated(): void {
    for (const listener of this.clipboardListeners) {
      listener();
    }
  }

  private emitSettingsUpdated(): void {
    const snapshot = this.cloneSettings();
    for (const listener of this.settingsListeners) {
      listener(snapshot);
    }
  }

  private emitSyncStatus(): void {
    const snapshot = this.cloneSyncStatus();
    for (const listener of this.syncStatusListeners) {
      listener(snapshot);
    }
  }

  private cloneSettings(): AppSettings {
    return {
      ...this.settings,
      hasSyncToken: this.syncToken !== null,
      hasLanSecret: this.lanSecret !== null,
      denylistApps: [...this.settings.denylistApps],
      lanPeers: [...this.settings.lanPeers],
    };
  }

  private cloneSyncStatus(): SyncStatusDto {
    return {
      ...this.syncStatus,
      peers: this.syncStatus.peers.map((p) => ({ ...p })),
    };
  }

  private reconcileMockSync(): void {
    const mode = this.settings.syncMode;

    if (!this.settings.syncEnabled) {
      this.syncStatus = {
        mode,
        state: "disabled",
        latestSeq: this.syncStatus.latestSeq,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: null,
      };
      this.emitSyncStatus();
      return;
    }

    if (mode === "lan_p2p") {
      if (!this.lanSecret) {
        this.syncStatus = {
          mode: "lan_p2p",
          state: "disabled",
          latestSeq: 0,
          latencyMs: null,
          pendingCount: 0,
          connectedPeers: 0,
          listenPort: null,
          peers: [],
          message: "Save a LAN pairing key in Keychain to start P2P sync.",
        };
        this.emitSyncStatus();
        return;
      }

      if (this.lanSecret === "wrong-key") {
        this.syncStatus = {
          mode: "lan_p2p",
          state: "auth_error",
          latestSeq: 0,
          latencyMs: null,
          pendingCount: 0,
          connectedPeers: 0,
          listenPort: this.settings.lanPort,
          peers: [],
          message: "LAN peer rejected pairing key (handshake auth failed)",
        };
        this.emitSyncStatus();
        return;
      }

      const now = Date.now();
      const multicastPeers = this.settings.lanDiscoveryEnabled
        ? createMockMulticastPeers(now, this.settings.lanPort)
        : [];
      const manualPeers = buildManualPeerDtos(this.settings.lanPeers, now);
      const peers = [...multicastPeers, ...manualPeers];
      const connectedCount = peers.filter((p) => p.connected).length;

      if (connectedCount === 0) {
        this.syncStatus = {
          mode: "lan_p2p",
          state: "connecting",
          latestSeq: 0,
          latencyMs: null,
          pendingCount: 0,
          connectedPeers: 0,
          listenPort: this.settings.lanPort,
          peers: [],
          message: null,
        };
      } else {
        const latencies = peers
          .map((p) => p.latencyMs)
          .filter((ms): ms is number => typeof ms === "number");
        const bestLatency = latencies.length > 0 ? Math.min(...latencies) : 2;
        this.syncStatus = {
          mode: "lan_p2p",
          state: "connected",
          latestSeq: 0,
          latencyMs: bestLatency,
          pendingCount: 0,
          connectedPeers: connectedCount,
          listenPort: this.settings.lanPort,
          peers,
          message: null,
        };
      }
      this.emitSyncStatus();
      return;
    }

    if (!this.settings.relayUrl.trim()) {
      this.syncStatus = {
        mode: "relay",
        state: "disabled",
        latestSeq: this.syncStatus.latestSeq,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: "Relay URL is required to enable sync.",
      };
      this.emitSyncStatus();
      return;
    }
    if (!this.syncToken) {
      this.syncStatus = {
        mode: "relay",
        state: "disabled",
        latestSeq: this.syncStatus.latestSeq,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: "Save a relay Bearer token in Keychain to sync.",
      };
      this.emitSyncStatus();
      return;
    }
    if (this.syncToken === "wrong-token") {
      this.syncStatus = {
        mode: "relay",
        state: "auth_error",
        latestSeq: this.syncStatus.latestSeq,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: "Relay rejected authentication (401 unauthorized)",
      };
      this.emitSyncStatus();
      return;
    }
    this.syncStatus = {
      mode: "relay",
      state: "connected",
      latestSeq: Math.max(this.syncStatus.latestSeq, 12),
      latencyMs: 4,
      pendingCount: 0,
      connectedPeers: 0,
      listenPort: null,
      peers: [],
      message: null,
    };
    this.emitSyncStatus();
  }

  searchPalette(params: SearchPaletteParams): PaletteSearchResponse {
    const query = params.query.trim();
    const tab = params.tab;
    const limit = Math.max(1, params.limit || 40);
    const results: PaletteResultItem[] = [];

    if (tab === "all" && query.length > 0) {
      const calcValue = evaluateCalculator(query);
      if (calcValue !== null) {
        results.push({
          id: `calc:${query}`,
          title: calcValue,
          subtitle: `${query} = ${calcValue}`,
          category: "calculator",
          score: 10000,
          matchIndices: [],
          calculatorValue: calcValue,
        });
      }
    }

    if (tab === "all" || tab === "apps") {
      for (let idx = 0; idx < MOCK_APPS.length; idx += 1) {
        const app = MOCK_APPS[idx];
        if (!query) {
          results.push({
            id: app.id,
            title: app.title,
            subtitle: app.subtitle,
            category: "app",
            score: 500 - idx * 8,
            matchIndices: [],
            appPath: app.appPath,
          });
        } else {
          const titleMatch = fuzzyScoreText(query, app.title);
          const keywordMatch = app.keywords
            .map((k) => fuzzyScoreText(query, k))
            .find((m) => m !== null);
          const subMatch = fuzzyScoreText(query, app.subtitle);
          if (titleMatch || keywordMatch || subMatch) {
            const bestScore = Math.max(
              titleMatch ? titleMatch.score + 80 : 0,
              keywordMatch ? keywordMatch.score + 40 : 0,
              subMatch ? subMatch.score + 10 : 0,
            );
            results.push({
              id: app.id,
              title: app.title,
              subtitle: app.subtitle,
              category: "app",
              score: bestScore,
              matchIndices: titleMatch ? titleMatch.matchIndices : [],
              appPath: app.appPath,
            });
          }
        }
      }
    }

    if (tab === "all") {
      for (let idx = 0; idx < MOCK_COMMANDS.length; idx += 1) {
        const cmd = MOCK_COMMANDS[idx];
        if (!query) {
          results.push({
            id: cmd.id,
            title: cmd.title,
            subtitle: cmd.subtitle,
            category: "command",
            score: 420 - idx * 6,
            matchIndices: [],
            commandId: cmd.commandId,
          });
        } else {
          const titleMatch = fuzzyScoreText(query, cmd.title);
          const keywordMatch = cmd.keywords
            .map((k) => fuzzyScoreText(query, k))
            .find((m) => m !== null);
          const subMatch = fuzzyScoreText(query, cmd.subtitle);
          if (titleMatch || keywordMatch || subMatch) {
            const bestScore = Math.max(
              titleMatch ? titleMatch.score + 75 : 0,
              keywordMatch ? keywordMatch.score + 45 : 0,
              subMatch ? subMatch.score + 15 : 0,
            );
            results.push({
              id: cmd.id,
              title: cmd.title,
              subtitle: cmd.subtitle,
              category: "command",
              score: bestScore,
              matchIndices: titleMatch ? titleMatch.matchIndices : [],
              commandId: cmd.commandId,
            });
          }
        }
      }
    }

    if (tab === "all" || tab === "clipboard" || tab === "pinned") {
      const sortedClips = [...this.clips].sort((a, b) => {
        if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
        return b.createdAtMs - a.createdAtMs;
      });

      for (let idx = 0; idx < sortedClips.length; idx += 1) {
        const clip = sortedClips[idx];
        if (tab === "pinned" && !clip.pinned) {
          continue;
        }
        const subtitle = clip.sourceApp
          ? `${clip.sourceApp} - ${clip.originDeviceId}`
          : clip.originDeviceId;

        if (!query) {
          const baseScore = tab === "all" ? 560 : 800;
          const pinnedBoost = clip.pinned ? 45 : 0;
          results.push({
            id: clip.id,
            title: clip.previewText,
            subtitle,
            category: "clipboard",
            score: baseScore + pinnedBoost - idx * 10,
            matchIndices: [],
            clip: { ...clip },
          });
        } else {
          const titleMatch = fuzzyScoreText(query, clip.previewText);
          const bodyMatch = clip.inlineText ? fuzzyScoreText(query, clip.inlineText) : null;
          const appMatch = clip.sourceApp ? fuzzyScoreText(query, clip.sourceApp) : null;
          const platformMatch = fuzzyScoreText(query, clip.originPlatform);
          if (titleMatch || bodyMatch || appMatch || platformMatch) {
            const bestScore =
              Math.max(
                titleMatch ? titleMatch.score + 70 : 0,
                bodyMatch ? bodyMatch.score + 50 : 0,
                appMatch ? appMatch.score + 35 : 0,
                platformMatch ? platformMatch.score + 25 : 0,
              ) + (clip.pinned ? 18 : 0);
            results.push({
              id: clip.id,
              title: clip.previewText,
              subtitle,
              category: "clipboard",
              score: bestScore,
              matchIndices: titleMatch ? titleMatch.matchIndices : [],
              clip: { ...clip },
            });
          }
        }
      }
    }

    results.sort((a, b) => b.score - a.score);
    const totalCount = results.length;

    return {
      items: results.slice(0, limit),
      totalCount,
      indexedAppCount: MOCK_APPS.length,
      clipboardCount: this.clips.length,
    };
  }

  private async tryWriteBrowserClipboard(text: string): Promise<void> {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(text);
      } catch {
        // Ignore clipboard permission errors in non-secure or headless contexts.
      }
    }
  }

  async executePaletteItem(
    params: ExecutePaletteItemParams,
  ): Promise<ExecutePaletteItemResponse> {
    if (params.category === "calculator") {
      const expr = params.id.startsWith("calc:") ? params.id.slice(5) : params.id;
      const value = evaluateCalculator(expr) ?? expr;
      await this.tryWriteBrowserClipboard(value);
      return {
        action: "copied_calculator",
        message: value,
      };
    }

    if (params.category === "clipboard") {
      const clip = this.clips.find((c) => c.id === params.id);
      if (!clip) {
        return { action: "noop", message: "Clipboard item not found" };
      }
      const copyPayload = clip.inlineText ?? clip.previewText;
      await this.tryWriteBrowserClipboard(copyPayload);
      return {
        action: params.mode === "copy_plain" ? "copied_plain" : "copied_clip",
        message: clip.previewText,
      };
    }

    if (params.category === "app") {
      const app = MOCK_APPS.find((a) => a.id === params.id);
      if (params.mode === "copy_plain" && app) {
        await this.tryWriteBrowserClipboard(app.appPath);
        return { action: "copied_path", message: app.appPath };
      }
      return {
        action: "launched_app",
        message: app?.title ?? params.id,
      };
    }

    if (params.category === "command") {
      switch (params.id) {
        case "cmd:settings":
          return { action: "open_settings", message: "open_settings" };
        case "cmd:refresh_apps":
          return {
            action: "refreshed_apps",
            message: String(MOCK_APPS.length),
          };
        case "cmd:clear_clipboard": {
          const { removedCount } = this.clearUnpinnedClips();
          return {
            action: "cleared_unpinned",
            message: String(removedCount),
          };
        }
        case "cmd:toggle_theme": {
          const nextTheme = this.settings.theme === "dark" ? "light" : "dark";
          this.updateSettings({
            settings: {
              ...this.settings,
              theme: nextTheme,
            },
          });
          return {
            action: "toggled_theme",
            message: nextTheme,
          };
        }
        case "cmd:quit":
          return { action: "quit", message: "quit" };
        default:
          return { action: "command_executed", message: params.id };
      }
    }

    return { action: "noop", message: "" };
  }

  togglePinClip(params: TogglePinClipParams): TogglePinClipResponse {
    const clip = this.clips.find((c) => c.id === params.id);
    if (!clip) {
      return { id: params.id, pinned: false };
    }
    clip.pinned = !clip.pinned;
    this.emitClipboardUpdated();
    return { id: clip.id, pinned: clip.pinned };
  }

  deleteClip(params: DeleteClipParams): DeleteClipResponse {
    const before = this.clips.length;
    this.clips = this.clips.filter((c) => c.id !== params.id);
    const deleted = this.clips.length < before;
    if (deleted) {
      this.emitClipboardUpdated();
    }
    return { deleted };
  }

  clearUnpinnedClips(): ClearUnpinnedClipsResponse {
    const before = this.clips.length;
    this.clips = this.clips.filter((c) => c.pinned);
    const removedCount = before - this.clips.length;
    if (removedCount > 0) {
      this.emitClipboardUpdated();
    }
    return { removedCount };
  }

  refreshAppIndex(): RefreshAppIndexResponse {
    return { indexedAppCount: MOCK_APPS.length };
  }

  getSettings(): AppSettings {
    return this.cloneSettings();
  }

  updateSettings(params: UpdateSettingsParams): AppSettings {
    const cleanedDenylist = Array.from(
      new Set(
        params.settings.denylistApps
          .map((item) => item.trim())
          .filter((item) => item.length > 0),
      ),
    );
    const cleanedLanPeers = Array.from(
      new Set(
        (params.settings.lanPeers ?? [])
          .map((item) => item.trim())
          .filter((item) => item.length > 0),
      ),
    );
    const cleanedDeviceId = params.settings.deviceId.trim() || this.settings.deviceId;
    const nextMode: SyncMode =
      params.settings.syncMode === "lan_p2p" ? "lan_p2p" : "relay";
    this.settings = {
      ...params.settings,
      syncMode: nextMode,
      maxClipboardItems: Math.max(50, Math.min(5000, Math.round(params.settings.maxClipboardItems))),
      clipboardRetentionDays: Math.max(
        1,
        Math.min(365, Math.round(params.settings.clipboardRetentionDays)),
      ),
      denylistApps: cleanedDenylist,
      relayUrl: params.settings.relayUrl.trim(),
      deviceId: cleanedDeviceId,
      hasSyncToken: this.syncToken !== null,
      lanPort: clampLanPort(params.settings.lanPort),
      lanDiscoveryEnabled: Boolean(params.settings.lanDiscoveryEnabled),
      lanPeers: cleanedLanPeers,
      hasLanSecret: this.lanSecret !== null,
    };
    persistSettings(this.settings);
    this.emitSettingsUpdated();
    this.reconcileMockSync();
    return this.cloneSettings();
  }

  getSyncStatus(): SyncStatusDto {
    return this.cloneSyncStatus();
  }

  saveSyncToken(params: SaveSyncTokenParams): SaveSyncTokenResponse {
    const trimmed = params.token.trim();
    if (!trimmed) {
      throw new Error("sync token must not be empty");
    }
    if (/\s/.test(trimmed)) {
      throw new Error("sync token must not contain whitespace characters");
    }
    this.syncToken = trimmed;
    this.settings = { ...this.settings, hasSyncToken: true };
    this.emitSettingsUpdated();
    this.reconcileMockSync();
    return { hasSyncToken: true };
  }

  clearSyncToken(): SaveSyncTokenResponse {
    this.syncToken = null;
    this.settings = { ...this.settings, hasSyncToken: false };
    this.emitSettingsUpdated();
    this.reconcileMockSync();
    return { hasSyncToken: false };
  }

  saveLanSecret(params: SaveLanSecretParams): SaveLanSecretResponse {
    const trimmed = params.secret.trim();
    if (trimmed.length < 8) {
      throw new Error("pairing key must be at least 8 characters");
    }
    if (/[\x00-\x1f\x7f]/.test(trimmed)) {
      throw new Error("pairing key must not contain control characters");
    }
    this.lanSecret = trimmed;
    this.settings = { ...this.settings, hasLanSecret: true };
    this.emitSettingsUpdated();
    this.reconcileMockSync();
    return { hasLanSecret: true };
  }

  clearLanSecret(): SaveLanSecretResponse {
    this.lanSecret = null;
    this.settings = { ...this.settings, hasLanSecret: false };
    this.emitSettingsUpdated();
    this.reconcileMockSync();
    return { hasLanSecret: false };
  }

  getLanPeers(): LanPeerDto[] {
    return this.syncStatus.peers.map((p) => ({ ...p }));
  }

  testSyncConnection(params: TestSyncConnectionParams): SyncConnectionTestDto {
    const url = params.relayUrl.trim();
    if (!url || !/^(https?|wss?):\/\/[^/\s]+/i.test(url)) {
      return {
        ok: false,
        version: null,
        latestSeq: null,
        connectedDevices: null,
        latencyMs: null,
        errorCode: "invalid_config",
        message: "Enter a valid relay URL starting with http://, https://, ws://, or wss://.",
      };
    }
    const candidate = params.token?.trim() || this.syncToken;
    if (!candidate) {
      return {
        ok: false,
        version: null,
        latestSeq: null,
        connectedDevices: null,
        latencyMs: null,
        errorCode: "missing_token",
        message: "No sync token saved in Keychain. Enter a token or save one first.",
      };
    }
    if (/\s/.test(candidate)) {
      return {
        ok: false,
        version: null,
        latestSeq: null,
        connectedDevices: null,
        latencyMs: null,
        errorCode: "invalid_config",
        message: "Sync token must not contain whitespace characters.",
      };
    }
    if (candidate === "wrong-token") {
      return {
        ok: false,
        version: null,
        latestSeq: null,
        connectedDevices: null,
        latencyMs: null,
        errorCode: "unauthorized",
        message: "unauthorized: invalid bearer token",
      };
    }
    return {
      ok: true,
      version: "0.1.0",
      latestSeq: Math.max(this.syncStatus.latestSeq, 12),
      connectedDevices: 1,
      latencyMs: 4,
      errorCode: null,
      message: "Connected | v0.1.0 | 4 ms | 1 device(s)",
    };
  }
}

export const mockBackend = new MockPalexBackend();
