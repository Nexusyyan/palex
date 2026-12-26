import type {
  AppSettings,
  AutoClearSearchMode,
  AutoReplaceClipboardMode,
  CancelStreamTaskParams,
  CancelStreamTaskResponse,
  ClearProviderSecretParams,
  ClearProviderSecretResponse,
  ClearUnpinnedClipsResponse,
  ClipboardEntryDto,
  CopyMergedClipsResponse,
  CurrencyRatesRefreshDto,
  DeleteClipParams,
  DeleteClipResponse,
  DetailView,
  ExecutePaletteItemParams,
  ExecutePaletteItemResponse,
  ExtensionSummaryDto,
  ExtensionsSettings,
  FileSearchTestDto,
  FileTransferDto,
  FileTransferSettings,
  HomeScreenMode,
  IdleMemoryReclaimMode,
  LanPeerDto,
  LocaleCode,
  MergeClipIssueDto,
  MergeClipsParams,
  MergeClipsPreviewDto,
  MergedClipEntrySummaryDto,
  PaletteResultItem,
  PaletteSearchResponse,
  QuicklinkConfig,
  RefreshAppIndexResponse,
  RiskLevel,
  SaveLanSecretParams,
  SaveLanSecretResponse,
  SaveProviderSecretParams,
  SaveProviderSecretResponse,
  SaveSyncTokenParams,
  SaveSyncTokenResponse,
  ScopeBadgeDto,
  SearchPaletteParams,
  SearchPatchEvent,
  SyncConnectionTestDto,
  SyncMode,
  SyncStateKind,
  SyncStatusDto,
  TaskStreamEvent,
  TestSyncConnectionParams,
  TogglePinClipParams,
  TogglePinClipResponse,
  TranslatorBackend,
  UpdatePhase,
  UpdateSettingsParams,
  UpdateStatusDto,
} from "../types/ipc";
import { evaluateCalculator } from "./calculator";
import { fuzzyScoreText } from "./fuzzy";
import { isMacPlatform } from "./platform";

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

export const DEFAULT_QUICKLINKS: readonly QuicklinkConfig[] = [
  {
    id: "ql:google",
    keyword: "g",
    title: "Google",
    urlTemplate: "https://www.google.com/search?q={query}",
  },
  {
    id: "ql:github",
    keyword: "gh",
    title: "GitHub",
    urlTemplate: "https://github.com/search?q={query}",
  },
  {
    id: "ql:ddg",
    keyword: "ddg",
    title: "DuckDuckGo",
    urlTemplate: "https://duckduckgo.com/?q={query}",
  },
  {
    id: "ql:wiki",
    keyword: "wiki",
    title: "Wikipedia",
    urlTemplate: "https://en.wikipedia.org/wiki/Special:Search?search={query}",
  },
  {
    id: "ql:mdn",
    keyword: "mdn",
    title: "MDN Web Docs",
    urlTemplate: "https://developer.mozilla.org/en-US/search?q={query}",
  },
  {
    id: "ql:crates",
    keyword: "crates",
    title: "Crates.io",
    urlTemplate: "https://crates.io/search?q={query}",
  },
  {
    id: "ql:youtube",
    keyword: "yt",
    title: "YouTube",
    urlTemplate: "https://www.youtube.com/results?search_query={query}",
  },
];

export function createDefaultFileTransferSettings(): FileTransferSettings {
  return {
    enabled: true,
    receiveDir: "",
    clipboardFileSyncEnabled: true,
    clipboardAutoPullMaxMb: 50,
    autoAcceptFromPaired: true,
    modifyClipboardOnReceive: false,
  };
}

export function normalizeFileTransferSettings(
  raw?: Partial<FileTransferSettings> | null,
): FileTransferSettings {
  const defaults = createDefaultFileTransferSettings();
  if (!raw || typeof raw !== "object") {
    return { ...defaults };
  }
  const autoPullMb =
    typeof raw.clipboardAutoPullMaxMb === "number" &&
    Number.isFinite(raw.clipboardAutoPullMaxMb)
      ? Math.max(0, Math.min(500, Math.round(raw.clipboardAutoPullMaxMb)))
      : defaults.clipboardAutoPullMaxMb;
  return {
    enabled: typeof raw.enabled === "boolean" ? raw.enabled : defaults.enabled,
    receiveDir: typeof raw.receiveDir === "string" ? raw.receiveDir.trim() : defaults.receiveDir,
    clipboardFileSyncEnabled:
      typeof raw.clipboardFileSyncEnabled === "boolean"
        ? raw.clipboardFileSyncEnabled
        : defaults.clipboardFileSyncEnabled,
    clipboardAutoPullMaxMb: autoPullMb,
    autoAcceptFromPaired:
      typeof raw.autoAcceptFromPaired === "boolean"
        ? raw.autoAcceptFromPaired
        : defaults.autoAcceptFromPaired,
    modifyClipboardOnReceive:
      typeof raw.modifyClipboardOnReceive === "boolean"
        ? raw.modifyClipboardOnReceive
        : defaults.modifyClipboardOnReceive,
  };
}

export function createDefaultExtensionsSettings(): ExtensionsSettings {
  return {
    fileSearch: {
      enabled: true,
      trigger: "f",
      ambientEnabled: true,
      everythingInstance: "",
      maxResults: 30,
    },
    smartEval: {
      enabled: true,
      defaultCurrency: "CNY",
      currencyAutoRefresh: true,
    },
    translator: {
      enabled: true,
      trigger: "tr",
      backend: "free",
      defaultTargetLang: "zh-CN",
      openaiBaseUrl: "https://api.openai.com/v1",
      openaiModel: "gpt-4o-mini",
      deeplPro: false,
      hasOpenaiKey: false,
      hasDeeplKey: false,
    },
    shell: {
      enabled: true,
      trigger: ">",
      confirmDestructive: true,
      preferredTerminal: "",
      sshEnabled: true,
    },
    quicklinks: {
      enabled: true,
      items: DEFAULT_QUICKLINKS.map((item) => ({ ...item })),
    },
    systemActionsEnabled: true,
    devUtilsEnabled: true,
    disabledPlugins: [],
    pluginConfigs: {},
  };
}

export function normalizeExtensionsSettings(
  raw?: Partial<ExtensionsSettings> | null,
  secretFlags?: { hasOpenaiKey?: boolean; hasDeeplKey?: boolean },
): ExtensionsSettings {
  const defaults = createDefaultExtensionsSettings();
  if (!raw || typeof raw !== "object") {
    return {
      ...defaults,
      translator: {
        ...defaults.translator,
        hasOpenaiKey: secretFlags?.hasOpenaiKey ?? defaults.translator.hasOpenaiKey,
        hasDeeplKey: secretFlags?.hasDeeplKey ?? defaults.translator.hasDeeplKey,
      },
    };
  }

  const rawFile = raw.fileSearch;
  const rawEval = raw.smartEval;
  const rawTr = raw.translator;
  const rawShell = raw.shell;
  const rawQl = raw.quicklinks;

  const validBackend: TranslatorBackend =
    rawTr?.backend === "openai_compatible" ||
    rawTr?.backend === "deepl" ||
    rawTr?.backend === "free"
      ? rawTr.backend
      : defaults.translator.backend;

  const maxResults =
    typeof rawFile?.maxResults === "number" && Number.isFinite(rawFile.maxResults)
      ? Math.max(5, Math.min(100, Math.round(rawFile.maxResults)))
      : defaults.fileSearch.maxResults;

  const seenKeywords = new Set<string>();
  const quicklinkItems: QuicklinkConfig[] = Array.isArray(rawQl?.items)
    ? rawQl.items
        .filter(
          (entry): entry is QuicklinkConfig =>
            Boolean(entry) &&
            typeof entry.keyword === "string" &&
            entry.keyword.trim().length > 0 &&
            typeof entry.title === "string" &&
            entry.title.trim().length > 0 &&
            typeof entry.urlTemplate === "string" &&
            entry.urlTemplate.trim().length > 0,
        )
        .map((entry, idx) => ({
          id:
            typeof entry.id === "string" && entry.id.trim()
              ? entry.id.trim()
              : `ql:${entry.keyword.trim().toLowerCase()}-${idx}`,
          keyword: entry.keyword.trim().toLowerCase(),
          title: entry.title.trim(),
          urlTemplate: entry.urlTemplate.trim(),
        }))
        .filter((entry) => {
          if (seenKeywords.has(entry.keyword)) return false;
          seenKeywords.add(entry.keyword);
          return true;
        })
    : defaults.quicklinks.items;

  const disabledPlugins = Array.isArray(raw.disabledPlugins)
    ? Array.from(
        new Set(
          raw.disabledPlugins
            .filter((v): v is string => typeof v === "string" && v.trim().length > 0)
            .map((v) => v.trim()),
        ),
      )
    : [];

  const pluginConfigs: Record<string, Record<string, unknown>> = {};
  if (raw.pluginConfigs && typeof raw.pluginConfigs === "object") {
    for (const [pluginId, cfg] of Object.entries(raw.pluginConfigs)) {
      if (cfg && typeof cfg === "object" && !Array.isArray(cfg)) {
        pluginConfigs[pluginId] = { ...(cfg as Record<string, unknown>) };
      }
    }
  }

  return {
    fileSearch: {
      enabled:
        typeof rawFile?.enabled === "boolean"
          ? rawFile.enabled
          : defaults.fileSearch.enabled,
      trigger:
        typeof rawFile?.trigger === "string" && rawFile.trigger.trim()
          ? rawFile.trigger.trim()
          : defaults.fileSearch.trigger,
      ambientEnabled:
        typeof rawFile?.ambientEnabled === "boolean"
          ? rawFile.ambientEnabled
          : defaults.fileSearch.ambientEnabled,
      everythingInstance:
        typeof rawFile?.everythingInstance === "string"
          ? rawFile.everythingInstance.trim()
          : defaults.fileSearch.everythingInstance,
      maxResults,
    },
    smartEval: {
      enabled:
        typeof rawEval?.enabled === "boolean"
          ? rawEval.enabled
          : defaults.smartEval.enabled,
      defaultCurrency:
        typeof rawEval?.defaultCurrency === "string" && rawEval.defaultCurrency.trim()
          ? rawEval.defaultCurrency.trim().toUpperCase()
          : defaults.smartEval.defaultCurrency,
      currencyAutoRefresh:
        typeof rawEval?.currencyAutoRefresh === "boolean"
          ? rawEval.currencyAutoRefresh
          : defaults.smartEval.currencyAutoRefresh,
    },
    translator: {
      enabled:
        typeof rawTr?.enabled === "boolean"
          ? rawTr.enabled
          : defaults.translator.enabled,
      trigger:
        typeof rawTr?.trigger === "string" && rawTr.trigger.trim()
          ? rawTr.trigger.trim()
          : defaults.translator.trigger,
      backend: validBackend,
      defaultTargetLang:
        typeof rawTr?.defaultTargetLang === "string" && rawTr.defaultTargetLang.trim()
          ? rawTr.defaultTargetLang.trim()
          : defaults.translator.defaultTargetLang,
      openaiBaseUrl:
        typeof rawTr?.openaiBaseUrl === "string" && rawTr.openaiBaseUrl.trim()
          ? rawTr.openaiBaseUrl.trim()
          : defaults.translator.openaiBaseUrl,
      openaiModel:
        typeof rawTr?.openaiModel === "string" && rawTr.openaiModel.trim()
          ? rawTr.openaiModel.trim()
          : defaults.translator.openaiModel,
      deeplPro:
        typeof rawTr?.deeplPro === "boolean"
          ? rawTr.deeplPro
          : defaults.translator.deeplPro,
      hasOpenaiKey:
        secretFlags?.hasOpenaiKey ??
        (typeof rawTr?.hasOpenaiKey === "boolean" ? rawTr.hasOpenaiKey : false),
      hasDeeplKey:
        secretFlags?.hasDeeplKey ??
        (typeof rawTr?.hasDeeplKey === "boolean" ? rawTr.hasDeeplKey : false),
    },
    shell: {
      enabled:
        typeof rawShell?.enabled === "boolean"
          ? rawShell.enabled
          : defaults.shell.enabled,
      trigger:
        typeof rawShell?.trigger === "string" && rawShell.trigger.trim()
          ? rawShell.trigger.trim()
          : defaults.shell.trigger,
      confirmDestructive:
        typeof rawShell?.confirmDestructive === "boolean"
          ? rawShell.confirmDestructive
          : defaults.shell.confirmDestructive,
      preferredTerminal:
        typeof rawShell?.preferredTerminal === "string"
          ? rawShell.preferredTerminal.trim()
          : defaults.shell.preferredTerminal,
      sshEnabled:
        typeof rawShell?.sshEnabled === "boolean"
          ? rawShell.sshEnabled
          : defaults.shell.sshEnabled,
    },
    quicklinks: {
      enabled:
        typeof rawQl?.enabled === "boolean"
          ? rawQl.enabled
          : defaults.quicklinks.enabled,
      items: quicklinkItems,
    },
    systemActionsEnabled:
      typeof raw.systemActionsEnabled === "boolean"
        ? raw.systemActionsEnabled
        : defaults.systemActionsEnabled,
    devUtilsEnabled:
      typeof raw.devUtilsEnabled === "boolean"
        ? raw.devUtilsEnabled
        : defaults.devUtilsEnabled,
    disabledPlugins,
    pluginConfigs,
  };
}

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

interface MockFileEntry {
  id: string;
  name: string;
  path: string;
  isDir: boolean;
  sizeBytes: number | null;
  modifiedOffsetMs: number;
  extension: string | null;
}

interface MockSshHostEntry {
  alias: string;
  hostName: string;
  user: string;
  port: number;
  note: string;
}

interface MockSystemActionEntry {
  id: string;
  title: string;
  subtitle: string;
  keywords: string[];
  risk: RiskLevel;
  confirmPrompt?: string;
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
    id: "cmd:send_files",
    commandId: "cmd:send_files",
    title: "Quick File Transfer",
    subtitle: "Send files to a paired device or view active transfers",
    keywords: ["send", "transfer", "file", "share", "drop"],
  },
  {
    id: "cmd:check_updates",
    commandId: "cmd:check_updates",
    title: "Check for Updates",
    subtitle: "Check GitHub Releases for a newer version of Palex",
    keywords: ["update", "upgrade", "release", "version", "check"],
  },
  {
    id: "cmd:quit",
    commandId: "cmd:quit",
    title: "Quit Palex",
    subtitle: "Exit the local launcher and clipboard agent",
    keywords: ["exit", "close", "quit"],
  },
];

const MOCK_FILES: MockFileEntry[] = [
  {
    id: "file:quarterly-report",
    name: "quarterly-report-2026.pdf",
    path: "~/Documents/Finance/quarterly-report-2026.pdf",
    isDir: false,
    sizeBytes: 1_842_900,
    modifiedOffsetMs: 22 * 60 * 1000,
    extension: "pdf",
  },
  {
    id: "file:design-md",
    name: "DESIGN.md",
    path: "~/Workspace/palex/DESIGN.md",
    isDir: false,
    sizeBytes: 8_420,
    modifiedOffsetMs: 45 * 60 * 1000,
    extension: "md",
  },
  {
    id: "file:cargo-toml",
    name: "Cargo.toml",
    path: "~/Workspace/palex/Cargo.toml",
    isDir: false,
    sizeBytes: 1_964,
    modifiedOffsetMs: 2 * 60 * 60 * 1000,
    extension: "toml",
  },
  {
    id: "file:provider-hub",
    name: "provider_hub.rs",
    path: "~/Workspace/palex/src-tauri/src/provider_hub.rs",
    isDir: false,
    sizeBytes: 14_320,
    modifiedOffsetMs: 4 * 60 * 60 * 1000,
    extension: "rs",
  },
  {
    id: "file:release-dir",
    name: "Releases",
    path: "~/Documents/Releases",
    isDir: true,
    sizeBytes: null,
    modifiedOffsetMs: 18 * 60 * 60 * 1000,
    extension: null,
  },
  {
    id: "file:tokens-css",
    name: "tokens.css",
    path: "~/Workspace/palex/src/styles/tokens.css",
    isDir: false,
    sizeBytes: 4_810,
    modifiedOffsetMs: 28 * 60 * 60 * 1000,
    extension: "css",
  },
];

const MOCK_SSH_HOSTS: MockSshHostEntry[] = [
  {
    alias: "dev-gateway",
    hostName: "198.51.100.2",
    user: "root",
    port: 22,
    note: "Staging edge gateway",
  },
  {
    alias: "relay-arm",
    hostName: "198.51.100.8",
    user: "ubuntu",
    port: 2222,
    note: "Private palex-relay host (ARM64)",
  },
  {
    alias: "workstation-win",
    hostName: "198.51.100.42",
    user: "studio",
    port: 22,
    note: "Windows desktop build workstation",
  },
  {
    alias: "prod-eu-01",
    hostName: "203.0.113.14",
    user: "deploy",
    port: 22,
    note: "Staging release mirror",
  },
];

const MOCK_SYSTEM_ACTIONS: MockSystemActionEntry[] = [
  {
    id: "sys:lock_screen",
    title: "Lock Screen",
    subtitle: "Lock the current desktop session immediately",
    keywords: ["lock", "screen", "security"],
    risk: "normal",
  },
  {
    id: "sys:sleep",
    title: "Sleep Computer",
    subtitle: "Put this workstation into low-power sleep",
    keywords: ["sleep", "suspend", "power"],
    risk: "caution",
  },
  {
    id: "sys:empty_trash",
    title: "Empty Trash",
    subtitle: "Permanently remove all files in the system Trash",
    keywords: ["trash", "recycle", "empty", "bin"],
    risk: "destructive",
    confirmPrompt:
      "Permanently delete all items currently in the system Trash? This cannot be undone.",
  },
  {
    id: "sys:copy_lan_ip",
    title: "Copy Local LAN IP",
    subtitle: "192.168.1.18 (zero external network packets)",
    keywords: ["ip", "lan", "network", "address"],
    risk: "normal",
  },
  {
    id: "sys:restart_file_manager",
    title: "Restart Finder / Explorer",
    subtitle: "Relaunch the desktop shell file manager cleanly",
    keywords: ["finder", "explorer", "restart", "shell"],
    risk: "caution",
  },
];

const BASELINE_USD_RATES: Record<string, number> = {
  USD: 1,
  CNY: 7.245,
  RMB: 7.245,
  EUR: 0.924,
  GBP: 0.788,
  JPY: 154.2,
  HKD: 7.78,
  TWD: 32.4,
  KRW: 1385.0,
  AUD: 1.53,
  CAD: 1.39,
  SGD: 1.34,
  CHF: 0.88,
  NZD: 1.67,
  SEK: 10.75,
  NOK: 11.0,
  DKK: 6.87,
  INR: 84.3,
  MYR: 4.42,
  THB: 34.4,
  VND: 25350.0,
  IDR: 15800.0,
  PHP: 58.6,
  BRL: 5.75,
  MXN: 20.2,
  ZAR: 18.0,
  TRY: 34.3,
  PLN: 4.04,
  CZK: 23.4,
  HUF: 378.0,
  ILS: 3.74,
  AED: 3.6725,
  SAR: 3.75,
  RUB: 97.5,
  ARS: 995.0,
  CLP: 965.0,
  COP: 4350.0,
};

const CURRENCY_ALIASES: Record<string, string> = {
  $: "USD",
  "\u20AC": "EUR",
  "\u00A3": "GBP",
  "\u00A5": "JPY",
  "\u20A9": "KRW",
  "\u20B9": "INR",
  "\u20BA": "TRY",
  "\u20BD": "RUB",
  "\u0E3F": "THB",
  "\u20B1": "PHP",
  "\u20AA": "ILS",
  "\u20AB": "VND",
  USD: "USD",
  "US$": "USD",
  DOLLAR: "USD",
  DOLLARS: "USD",
  CNY: "CNY",
  RMB: "CNY",
  CNH: "CNY",
  YUAN: "CNY",
  EUR: "EUR",
  EURO: "EUR",
  EUROS: "EUR",
  GBP: "GBP",
  POUND: "GBP",
  POUNDS: "GBP",
  JPY: "JPY",
  YEN: "JPY",
  HKD: "HKD",
  "HK$": "HKD",
  TWD: "TWD",
  NTD: "TWD",
  "NT$": "TWD",
  KRW: "KRW",
  WON: "KRW",
  AUD: "AUD",
  "A$": "AUD",
  "AU$": "AUD",
  CAD: "CAD",
  "C$": "CAD",
  "CA$": "CAD",
  SGD: "SGD",
  "S$": "SGD",
  "SG$": "SGD",
  CHF: "CHF",
  NZD: "NZD",
  "NZ$": "NZD",
  SEK: "SEK",
  NOK: "NOK",
  DKK: "DKK",
  INR: "INR",
  RUPEE: "INR",
  RUPEES: "INR",
  MYR: "MYR",
  THB: "THB",
  BAHT: "THB",
  VND: "VND",
  IDR: "IDR",
  PHP: "PHP",
  BRL: "BRL",
  "R$": "BRL",
  MXN: "MXN",
  ZAR: "ZAR",
  TRY: "TRY",
  PLN: "PLN",
  CZK: "CZK",
  HUF: "HUF",
  ILS: "ILS",
  AED: "AED",
  SAR: "SAR",
  RUB: "RUB",
  RUBLE: "RUB",
  RUBLES: "RUB",
  ARS: "ARS",
  CLP: "CLP",
  COP: "COP",
  "\u7F8E\u5143": "USD",
  "\u7F8E\u91D1": "USD",
  "\u7F8E\u5200": "USD",
  "\u4EBA\u6C11\u5E01": "CNY",
  "\u5143": "CNY",
  "\u5757": "CNY",
  "\u6B27\u5143": "EUR",
  "\u6B27\u5E01": "EUR",
  "\u82F1\u9551": "GBP",
  "\u9551": "GBP",
  "\u65E5\u5143": "JPY",
  "\u65E5\u5E01": "JPY",
  "\u65E5\u5706": "JPY",
  "\u6E2F\u5E01": "HKD",
  "\u6E2F\u5143": "HKD",
  "\u53F0\u5E01": "TWD",
  "\u65B0\u53F0\u5E01": "TWD",
  "\u97E9\u5143": "KRW",
  "\u97E9\u5E01": "KRW",
  "\u6FB3\u5143": "AUD",
  "\u6FB3\u5E01": "AUD",
  "\u6FB3\u5927\u5229\u4E9A\u5143": "AUD",
  "\u52A0\u5143": "CAD",
  "\u52A0\u5E01": "CAD",
  "\u52A0\u62FF\u5927\u5143": "CAD",
  "\u65B0\u5143": "SGD",
  "\u65B0\u5E01": "SGD",
  "\u65B0\u52A0\u5761\u5143": "SGD",
  "\u5761\u5E01": "SGD",
  "\u745E\u90CE": "CHF",
  "\u745E\u58EB\u6CD5\u90CE": "CHF",
  "\u6CD5\u90CE": "CHF",
  "\u7EBD\u5143": "NZD",
  "\u7EBD\u5E01": "NZD",
  "\u65B0\u897F\u5170\u5143": "NZD",
  "\u745E\u5178\u514B\u6717": "SEK",
  "\u632A\u5A01\u514B\u6717": "NOK",
  "\u4E39\u9EA6\u514B\u6717": "DKK",
  "\u5362\u6BD4": "INR",
  "\u5370\u5EA6\u5362\u6BD4": "INR",
  "\u9A6C\u5E01": "MYR",
  "\u6797\u5409\u7279": "MYR",
  "\u4EE4\u5409": "MYR",
  "\u9A6C\u6765\u897F\u4E9A\u6797\u5409\u7279": "MYR",
  "\u6CF0\u94E2": "THB",
  "\u94E2": "THB",
  "\u8D8A\u5357\u76FE": "VND",
  "\u5370\u5C3C\u76FE": "IDR",
  "\u5370\u5C3C\u5362\u6BD4": "IDR",
  "\u83F2\u5F8B\u5BBE\u6BD4\u7D22": "PHP",
  "\u83F2\u6BD4\u7D22": "PHP",
  "\u96F7\u4E9A\u5C14": "BRL",
  "\u5DF4\u897F\u96F7\u4E9A\u5C14": "BRL",
  "\u58A8\u897F\u54E5\u6BD4\u7D22": "MXN",
  "\u5170\u7279": "ZAR",
  "\u5357\u975E\u5170\u7279": "ZAR",
  "\u91CC\u62C9": "TRY",
  "\u571F\u8033\u5176\u91CC\u62C9": "TRY",
  "\u5179\u7F57\u63D0": "PLN",
  "\u6CE2\u5170\u5179\u7F57\u63D0": "PLN",
  "\u6377\u514B\u514B\u6717": "CZK",
  "\u798F\u6797": "HUF",
  "\u5308\u7259\u5229\u798F\u6797": "HUF",
  "\u8C22\u514B\u5C14": "ILS",
  "\u4EE5\u8272\u5217\u8C22\u514B\u5C14": "ILS",
  "\u4EE5\u8272\u5217\u65B0\u8C22\u514B\u5C14": "ILS",
  "\u8FEA\u62C9\u59C6": "AED",
  "\u963F\u8054\u914B\u8FEA\u62C9\u59C6": "AED",
  "\u91CC\u4E9A\u5C14": "SAR",
  "\u6C99\u7279\u91CC\u4E9A\u5C14": "SAR",
  "\u5362\u5E03": "RUB",
  "\u4FC4\u7F57\u65AF\u5362\u5E03": "RUB",
  "\u963F\u6839\u5EF7\u6BD4\u7D22": "ARS",
  "\u667A\u5229\u6BD4\u7D22": "CLP",
  "\u54E5\u4F26\u6BD4\u4E9A\u6BD4\u7D22": "COP",
};

const DESTRUCTIVE_SHELL_PATTERNS: RegExp[] = [
  /\brm\s+-[a-z]*r[a-z]*f\b/i,
  /\brm\s+-[a-z]*f[a-z]*r\b/i,
  /\bsudo\s+rm\b/i,
  /\bmkfs(\.[a-z0-9]+)?\b/i,
  /\bdd\s+if=/i,
  /\b(shutdown|reboot|poweroff)\b/i,
  /\bformat\s+[a-z]:/i,
  /\bdel\s+\/f\s+\/s\b/i,
  /\bremove-item\b.*-recurse/i,
  /\b(curl|wget)\b.*\|\s*(sh|bash|zsh|iex)\b/i,
];

function classifyShellRisk(command: string): RiskLevel {
  for (const pattern of DESTRUCTIVE_SHELL_PATTERNS) {
    if (pattern.test(command)) {
      return "destructive";
    }
  }
  if (/\bsudo\b|\bgit\s+push\s+--force\b|\bgit\s+reset\s+--hard\b/i.test(command)) {
    return "caution";
  }
  return "normal";
}

function normalizeCurrencyCode(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const direct = CURRENCY_ALIASES[trimmed] ?? CURRENCY_ALIASES[trimmed.toUpperCase()];
  if (direct && direct in BASELINE_USD_RATES) {
    return direct;
  }
  const upper = trimmed.toUpperCase();
  if (upper in BASELINE_USD_RATES) return upper;
  return null;
}

function parseRgbToHsl(r: number, g: number, b: number): string {
  const rn = r / 255;
  const gn = g / 255;
  const bn = b / 255;
  const max = Math.max(rn, gn, bn);
  const min = Math.min(rn, gn, bn);
  const delta = max - min;
  const l = (max + min) / 2;
  let h = 0;
  let s = 0;
  if (delta !== 0) {
    s = delta / (1 - Math.abs(2 * l - 1));
    if (max === rn) {
      h = 60 * (((gn - bn) / delta) % 6);
    } else if (max === gn) {
      h = 60 * ((bn - rn) / delta + 2);
    } else {
      h = 60 * ((rn - gn) / delta + 4);
    }
  }
  if (h < 0) h += 360;
  return `hsl(${Math.round(h)}, ${Math.round(s * 100)}%, ${Math.round(l * 100)}%)`;
}

function evaluateColorSwatch(query: string): PaletteResultItem | null {
  const trimmed = query.trim();
  let r: number;
  let g: number;
  let b: number;

  const hexMatch = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(trimmed);
  if (hexMatch) {
    const rawHex = hexMatch[1];
    if (rawHex.length === 3) {
      r = parseInt(rawHex[0] + rawHex[0], 16);
      g = parseInt(rawHex[1] + rawHex[1], 16);
      b = parseInt(rawHex[2] + rawHex[2], 16);
    } else {
      r = parseInt(rawHex.slice(0, 2), 16);
      g = parseInt(rawHex.slice(2, 4), 16);
      b = parseInt(rawHex.slice(4, 6), 16);
    }
  } else {
    const rgbMatch = /^rgb\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})\s*\)$/i.exec(trimmed);
    if (!rgbMatch) return null;
    r = Number(rgbMatch[1]);
    g = Number(rgbMatch[2]);
    b = Number(rgbMatch[3]);
    if (r > 255 || g > 255 || b > 255) return null;
  }

  const hex =
    "#" +
    [r, g, b]
      .map((n) => n.toString(16).padStart(2, "0"))
      .join("")
      .toUpperCase();
  const rgb = `rgb(${r}, ${g}, ${b})`;
  const hsl = parseRgbToHsl(r, g, b);

  return {
    id: `eval:color:${hex}`,
    providerId: "smart_eval",
    title: hex,
    subtitle: `${rgb} | ${hsl}`,
    category: "calculator",
    score: 9950,
    matchIndices: [],
    calculatorValue: hex,
    highlightCard: true,
    badge: { label: "Color", tone: "peach" },
    icon: { kind: "builtin", name: "swatch", tone: "peach" },
    actions: [
      { id: "copy", label: "Copy HEX", shortcutHint: "Enter", isDefault: true },
      { id: "copy_rgb", label: "Copy RGB", shortcutHint: "Shift+Enter" },
    ],
    preview: {
      kind: "color_swatch",
      hex,
      rgb,
      hsl,
    },
    payload: { hex, rgb, hsl },
  };
}

function evaluateCurrency(query: string, defaultTarget: string): PaletteResultItem | null {
  const trimmed = query.trim();
  const symPrefixMatch = /^([$\u20AC\u00A3\u00A5\u20A9\u20B9\u20BA\u20BD\u0E3F])\s*([\d,.]+)(?:\s*(?:to|in|as|->|=>|=|\u8F6C|\u6362|\u5151)?\s*([^\s]+))?$/i.exec(
    trimmed,
  );
  const fullMatch = /^([\d,.]+)\s*([^\s\d]+)\s*(?:to|in|as|->|=>|=|\u8F6C|\u6362|\u5151)\s*([^\s]+)$/i.exec(
    trimmed,
  );
  const singleMatch = /^([\d,.]+)\s*([^\s\d]+)$/i.exec(trimmed);

  let amount = 0;
  let fromCode: string | null = null;
  let toCode: string | null = null;

  if (symPrefixMatch) {
    amount = Number(symPrefixMatch[2].replace(/,/g, ""));
    fromCode = normalizeCurrencyCode(symPrefixMatch[1]);
    toCode = normalizeCurrencyCode(
      symPrefixMatch[3] || (fromCode === defaultTarget.toUpperCase() ? "USD" : defaultTarget),
    );
  } else if (fullMatch) {
    amount = Number(fullMatch[1].replace(/,/g, ""));
    fromCode = normalizeCurrencyCode(fullMatch[2]);
    toCode = normalizeCurrencyCode(fullMatch[3]);
  } else if (singleMatch) {
    amount = Number(singleMatch[1].replace(/,/g, ""));
    fromCode = normalizeCurrencyCode(singleMatch[2]);
    toCode = normalizeCurrencyCode(
      fromCode === defaultTarget.toUpperCase() ? "USD" : defaultTarget,
    );
  } else {
    return null;
  }

  if (!Number.isFinite(amount) || !fromCode || !toCode || fromCode === toCode) {
    return null;
  }

  const usdAmount = amount / BASELINE_USD_RATES[fromCode];
  const converted = usdAmount * BASELINE_USD_RATES[toCode];
  const unitRate = BASELINE_USD_RATES[toCode] / BASELINE_USD_RATES[fromCode];
  const formatted = converted.toLocaleString("en-US", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
  const plainValue = converted.toFixed(2);

  return {
    id: `eval:currency:${amount}:${fromCode}:${toCode}`,
    providerId: "smart_eval",
    title: `${formatted} ${toCode}`,
    subtitle: `${amount} ${fromCode} -> ${toCode} (1 ${fromCode} = ${unitRate.toFixed(4)} ${toCode}, cached rate)`,
    category: "calculator",
    score: 9960,
    matchIndices: [],
    calculatorValue: plainValue,
    highlightCard: true,
    badge: { label: "Currency", tone: "butter" },
    icon: { kind: "builtin", name: "currency", tone: "butter" },
    actions: [{ id: "copy", label: "Copy Result", shortcutHint: "Enter", isDefault: true }],
    payload: { value: plainValue, formatted: `${formatted} ${toCode}` },
  };
}

function evaluateUnits(query: string): PaletteResultItem | null {
  const match = /^(-?[\d.]+)\s*([a-z]+)\s+(?:to|in)\s+([a-z]+)$/i.exec(query.trim());
  if (!match) return null;
  const amount = Number(match[1]);
  if (!Number.isFinite(amount)) return null;
  const from = match[2].toLowerCase();
  const to = match[3].toLowerCase();

  let result: number | null = null;
  if (from === "km" && to === "mi") result = amount * 0.621371;
  else if (from === "mi" && to === "km") result = amount * 1.60934;
  else if (from === "cm" && to === "in") result = amount / 2.54;
  else if (from === "in" && to === "cm") result = amount * 2.54;
  else if (from === "kg" && to === "lb") result = amount * 2.20462;
  else if (from === "lb" && to === "kg") result = amount / 2.20462;
  else if (from === "c" && to === "f") result = (amount * 9) / 5 + 32;
  else if (from === "f" && to === "c") result = ((amount - 32) * 5) / 9;
  else if (from === "px" && to === "rem") result = amount / 16;
  else if (from === "rem" && to === "px") result = amount * 16;
  else if (from === "gb" && to === "mb") result = amount * 1024;
  else if (from === "mb" && to === "gb") result = amount / 1024;

  if (result === null) return null;
  const value = Number(result.toFixed(4)).toString();
  return {
    id: `eval:unit:${amount}:${from}:${to}`,
    providerId: "smart_eval",
    title: `${value} ${to}`,
    subtitle: `${amount} ${from} = ${value} ${to}`,
    category: "calculator",
    score: 9940,
    matchIndices: [],
    calculatorValue: value,
    highlightCard: true,
    badge: { label: "Units", tone: "butter" },
    icon: { kind: "builtin", name: "calc", tone: "butter" },
    actions: [{ id: "copy", label: "Copy Value", shortcutHint: "Enter", isDefault: true }],
    payload: { value },
  };
}

function evaluateRadixOrTimestamp(query: string): PaletteResultItem | null {
  const trimmed = query.trim();
  if (trimmed.toLowerCase() === "now" || trimmed.toLowerCase() === "utc") {
    const now = new Date();
    const unixSec = Math.floor(now.getTime() / 1000);
    const iso = now.toISOString();
    return {
      id: `eval:time:${unixSec}`,
      providerId: "smart_eval",
      title: iso,
      subtitle: `Unix ${unixSec} | ${now.toUTCString()}`,
      category: "calculator",
      score: 9920,
      matchIndices: [],
      calculatorValue: iso,
      highlightCard: true,
      badge: { label: "Time", tone: "butter" },
      icon: { kind: "builtin", name: "calc", tone: "butter" },
      actions: [{ id: "copy", label: "Copy ISO-8601", shortcutHint: "Enter", isDefault: true }],
      payload: { value: iso },
    };
  }
  if (/^0x[0-9a-f]+$/i.test(trimmed)) {
    const val = parseInt(trimmed, 16);
    if (Number.isSafeInteger(val)) {
      return {
        id: `eval:radix:${trimmed}`,
        providerId: "smart_eval",
        title: String(val),
        subtitle: `${trimmed.toUpperCase()} = ${val} (bin: 0b${val.toString(2)})`,
        category: "calculator",
        score: 9920,
        matchIndices: [],
        calculatorValue: String(val),
        highlightCard: true,
        badge: { label: "Radix", tone: "butter" },
        icon: { kind: "builtin", name: "code", tone: "butter" },
        actions: [{ id: "copy", label: "Copy Decimal", shortcutHint: "Enter", isDefault: true }],
        payload: { value: String(val) },
      };
    }
  }
  return null;
}

function mockTranslateText(
  text: string,
  defaultTarget: string,
): { sourceLang: string; targetLang: string; translatedText: string } {
  let sourceLang = "auto";
  let targetLang = defaultTarget || "zh-CN";
  let body = text.trim();

  const arrowMatch = /^->([a-zA-Z-]+)\s+(.+)$/.exec(body);
  const pairMatch = /^([a-zA-Z-]+):([a-zA-Z-]+)\s+(.+)$/.exec(body);
  if (arrowMatch) {
    targetLang = arrowMatch[1];
    body = arrowMatch[2].trim();
  } else if (pairMatch) {
    sourceLang = pairMatch[1];
    targetLang = pairMatch[2];
    body = pairMatch[3].trim();
  }

  const hasNonAscii = /[^\x00-\x7f]/.test(body);
  if (sourceLang === "auto") {
    sourceLang = hasNonAscii ? "zh-CN" : "en";
    if (!arrowMatch && hasNonAscii && targetLang.toLowerCase().startsWith("zh")) {
      targetLang = "en";
    }
  }

  const lowered = body.toLowerCase();
  const dict: Record<string, Record<string, string>> = {
    hello: {
      "zh-CN": "Ni hao (Hello in Simplified Chinese)",
      ja: "Konnichiwa (Hello in Japanese)",
      fr: "Bonjour",
      de: "Hallo",
      es: "Hola",
      en: "Hello",
    },
    "hello world": {
      "zh-CN": "Ni hao, shijie (Hello World)",
      ja: "Konnichiwa sekai",
      fr: "Bonjour le monde",
      en: "Hello world",
    },
    "warm paper": {
      "zh-CN": "Nuan zhi (Warm Paper)",
      en: "Warm paper",
    },
  };

  const exact = dict[lowered]?.[targetLang] ?? dict[lowered]?.[targetLang.toLowerCase()];
  if (exact) {
    return { sourceLang, targetLang, translatedText: exact };
  }

  if (sourceLang !== "en" && targetLang === "en") {
    return {
      sourceLang,
      targetLang,
      translatedText: `Translated to English: ${body}`,
    };
  }
  return {
    sourceLang,
    targetLang,
    translatedText: `[${targetLang}] ${body}`,
  };
}

function generateMockUuid(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return "6f9619ff-8b86-4d01-b42d-00cf4fc964ff";
}

function generateMockPassword(length: number): string {
  const clamped = Math.max(8, Math.min(128, Math.round(length || 20)));
  const chars = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*";
  let out = "";
  for (let i = 0; i < clamped; i += 1) {
    out += chars[(i * 17 + 7) % chars.length];
  }
  return out;
}

function decodeBase64UrlJson(segment: string): string {
  try {
    const normalized = segment.replace(/-/g, "+").replace(/_/g, "/");
    const padded = normalized + "=".repeat((4 - (normalized.length % 4)) % 4);
    const decoded = atob(padded);
    return JSON.stringify(JSON.parse(decoded), null, 2);
  } catch {
    return "{}";
  }
}

const UTF8_ENCODER = new TextEncoder();

function utf8ByteLength(text: string): number {
  return UTF8_ENCODER.encode(text).byteLength;
}

function mockSha256Hex(text: string): string {
  const bytes = UTF8_ENCODER.encode(text);
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b1;
  for (let i = 0; i < bytes.length; i += 1) {
    h1 ^= bytes[i];
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= bytes[i] ^ (i & 0xff);
    h2 = Math.imul(h2, 0x85ebca6b);
  }
  const partA = (h1 >>> 0).toString(16).padStart(8, "0");
  const partB = (h2 >>> 0).toString(16).padStart(8, "0");
  return `${partA}${partB}`.repeat(4);
}

function isSourceAppDenied(sourceApp: string | null | undefined, denylist: readonly string[]): boolean {
  const candidate = sourceApp?.trim().toLowerCase();
  if (!candidate) return false;
  return denylist.some((rule) => {
    const normalized = rule.trim().toLowerCase();
    return normalized.length > 0 && candidate.includes(normalized);
  });
}

function createInitialClips(nowMs: number): ClipboardEntryDto[] {
  const rustLintText = "cargo clippy --workspace --all-targets -- -D warnings";
  const tauriUrlText = "https://v2.tauri.app/develop/calling-rust/";
  const releaseNotesText = [
    "Phase 1 launch checklist:",
    "- Verify < 1.5 idle wakeups/s on macOS and Windows",
    "- Enforce ConcealedType / TransientType privacy guard",
    "- Confirm 64px icon disk cache cap and <= 16 MB thumbnail LRU",
    "- Run dual-theme contrast review in Light and Dark",
  ].join("\n");
  const colorTokensText =
    "Warm Paper Studio accents: Terracotta #cf4529 (Light) and Coral #f0785d (Dark) over warm linen #f5f3ef and espresso charcoal #1f1e1c.";

  const base: ClipboardEntryDto[] = [
    {
      id: "clip:rust-lint",
      kind: "text",
      mime: "text/plain",
      sha256: "9b4a2f7e81d0c35e4a1c8b92f0d7e3148a9c61b0e2f3a7d5c8910e4b7a2c6f11",
      byteSize: utf8ByteLength(rustLintText),
      previewText: rustLintText,
      inlineText: rustLintText,
      originDeviceId: "studio-macbook",
      originPlatform: "macos",
      sourceApp: "Visual Studio Code",
      createdAtMs: nowMs - 3 * 60 * 1000,
      pinned: true,
      isTextComplete: true,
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
      isTextComplete: true,
    },
    {
      id: "clip:tauri-ipc-url",
      kind: "text",
      mime: "text/plain",
      sha256: "7c29e1b5a4d0f8362e91c4b7a805d3f16e2a9c4b7d10e5f83a2c6b9d0e4f1a83",
      byteSize: utf8ByteLength(tauriUrlText),
      previewText: tauriUrlText,
      inlineText: tauriUrlText,
      originDeviceId: "studio-macbook",
      originPlatform: "macos",
      sourceApp: "Arc",
      createdAtMs: nowMs - 28 * 60 * 1000,
      pinned: false,
      isTextComplete: true,
    },
    {
      id: "clip:release-notes",
      kind: "text",
      mime: "text/plain",
      sha256: "3a6c8e1f5b2d9047c1e3a5b8d2f46091a7c3e5b8d1f2a4c6e8b0d2f4a6c8e012",
      byteSize: utf8ByteLength(releaseNotesText),
      previewText:
        "Phase 1 launch checklist: verify <1.5 idle wakeups/s, enforce ConcealedType privacy guard, confirm 64px icon disk cache cap, and run dual-theme contrast review.",
      inlineText: releaseNotesText,
      originDeviceId: "workstation-win",
      originPlatform: "windows",
      sourceApp: "Windows Terminal",
      createdAtMs: nowMs - 2 * 60 * 60 * 1000,
      pinned: false,
      isTextComplete: true,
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
      isTextComplete: true,
    },
    {
      id: "clip:color-tokens",
      kind: "text",
      mime: "text/plain",
      sha256: "6d2e4f8a1c3b5079e2d4f6a8c0b13579d2e4f6a8c0b1d3e5f7a9c1b3d5e7f901",
      byteSize: utf8ByteLength(colorTokensText),
      previewText: colorTokensText,
      inlineText: colorTokensText,
      originDeviceId: "iphone-studio",
      originPlatform: "ios",
      sourceApp: "Notes",
      createdAtMs: nowMs - 26 * 60 * 60 * 1000,
      pinned: false,
      isTextComplete: true,
    },
  ];

  if (typeof window !== "undefined") {
    const params = new URLSearchParams(window.location.search);
    const requestedRaw = params.get("demoClips");
    const requestedCount = requestedRaw ? Number.parseInt(requestedRaw, 10) : 0;
    if (Number.isFinite(requestedCount) && requestedCount > base.length) {
      const target = Math.min(2000, requestedCount);
      const apps = ["VS Code", "Terminal", "Safari", "Slack", "Notes", "Figma"];
      const platforms: Array<ClipboardEntryDto["originPlatform"]> = [
        "macos",
        "windows",
        "ios",
      ];
      const sampleThumb = createWarmStudioCardThumb(
        "#cf4529",
        "#f7ede2",
        "Snapshot",
        "1280x720",
      );
      for (let i = base.length; i < target; i += 1) {
        const idx = i + 1;
        const isImg = idx % 7 === 0;
        const text = `Clipboard history sample #${String(idx).padStart(4, "0")} -- quick searchable snippet for pagination audit`;
        const hex = idx.toString(16).padStart(8, "0").repeat(8);
        base.push({
          id: `clip:demo-${String(idx).padStart(4, "0")}`,
          kind: isImg ? "image" : "text",
          mime: isImg ? "image/webp" : "text/plain",
          sha256: hex,
          byteSize: isImg ? 48200 : utf8ByteLength(text),
          previewText: isImg
            ? `Captured Screenshot #${String(idx).padStart(4, "0")} (1280 x 720)`
            : text,
          inlineText: isImg ? undefined : text,
          thumbDataUrl: isImg ? sampleThumb : undefined,
          blobPath: isImg ? `blobs/demo-${idx}.webp` : undefined,
          imageWidth: isImg ? 1280 : undefined,
          imageHeight: isImg ? 720 : undefined,
          originDeviceId: platforms[idx % platforms.length] === "macos" ? "mac-studio01" : "workstation-win",
          originPlatform: platforms[idx % platforms.length],
          sourceApp: apps[idx % apps.length],
          createdAtMs: nowMs - (30 * 60 * 60 * 1000 + idx * 60_000),
          pinned: false,
          isTextComplete: true,
        });
      }
    }
  }

  return base;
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

const DEFAULT_AUTO_REPLACE_MAX_IMAGE_MB = 4;

function isAutoReplaceClipboardMode(value: unknown): value is AutoReplaceClipboardMode {
  return value === "off" || value === "text_only" || value === "text_and_images";
}

function clampAutoReplaceMaxImageMb(value: unknown): number {
  if (typeof value === "number" && Number.isFinite(value)) {
    return Math.max(1, Math.min(20, Math.round(value)));
  }
  return DEFAULT_AUTO_REPLACE_MAX_IMAGE_MB;
}

function isHomeScreenMode(value: unknown): value is HomeScreenMode {
  return (
    value === "frequent_first" ||
    value === "apps_only" ||
    value === "clipboard_first"
  );
}

function isAutoClearSearchMode(value: unknown): value is AutoClearSearchMode {
  return (
    value === "immediately" ||
    value === "after_30s" ||
    value === "after_1m" ||
    value === "after_5m" ||
    value === "never"
  );
}

function isIdleMemoryReclaimMode(value: unknown): value is IdleMemoryReclaimMode {
  return (
    value === "after_5m" ||
    value === "after_15m" ||
    value === "after_30m" ||
    value === "never"
  );
}

function createDefaultSettings(): AppSettings {
  return {
    theme: "light",
    locale: detectInitialLocale(),
    hotkey: "CmdOrCtrl+Shift+Space",
    homeScreenMode: "frequent_first",
    autoClearSearch: "immediately",
    idleMemoryReclaim: "after_15m",
    maxClipboardItems: 500,
    clipboardRetentionDays: 30,
    denylistApps: [...DEFAULT_DENYLIST_APPS],
    launchAtLogin: true,
    autoCheckUpdates: true,
    syncEnabled: false,
    syncMode: "relay",
    relayUrl: "",
    deviceId: "mac-studio01",
    autoCopyRemoteText: true,
    autoReplaceMode: "text_and_images",
    autoReplaceMaxImageMb: DEFAULT_AUTO_REPLACE_MAX_IMAGE_MB,
    autoReplaceCatchup: false,
    hasSyncToken: false,
    lanPort: DEFAULT_LAN_PORT,
    lanDiscoveryEnabled: true,
    lanPeers: [],
    hasLanSecret: false,
    fileTransfer: createDefaultFileTransferSettings(),
    extensions: createDefaultExtensionsSettings(),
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
      const resolvedAutoReplaceMode: AutoReplaceClipboardMode = isAutoReplaceClipboardMode(
        parsed.autoReplaceMode,
      )
        ? parsed.autoReplaceMode
        : typeof parsed.autoCopyRemoteText === "boolean"
          ? parsed.autoCopyRemoteText
            ? "text_and_images"
            : "off"
          : defaults.autoReplaceMode;
      base = {
        theme: validTheme,
        locale: validLocale,
        hotkey:
          typeof parsed.hotkey === "string" && parsed.hotkey.trim()
            ? parsed.hotkey
            : defaults.hotkey,
        homeScreenMode: isHomeScreenMode(parsed.homeScreenMode)
          ? parsed.homeScreenMode
          : defaults.homeScreenMode,
        autoClearSearch: isAutoClearSearchMode(parsed.autoClearSearch)
          ? parsed.autoClearSearch
          : defaults.autoClearSearch,
        idleMemoryReclaim: isIdleMemoryReclaimMode(parsed.idleMemoryReclaim)
          ? parsed.idleMemoryReclaim
          : defaults.idleMemoryReclaim,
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
        autoCheckUpdates:
          typeof parsed.autoCheckUpdates === "boolean"
            ? parsed.autoCheckUpdates
            : defaults.autoCheckUpdates,
        syncEnabled:
          typeof parsed.syncEnabled === "boolean" ? parsed.syncEnabled : defaults.syncEnabled,
        syncMode: validSyncMode,
        relayUrl:
          typeof parsed.relayUrl === "string" ? parsed.relayUrl.trim() : defaults.relayUrl,
        deviceId:
          typeof parsed.deviceId === "string" && parsed.deviceId.trim()
            ? parsed.deviceId.trim()
            : defaults.deviceId,
        autoCopyRemoteText: resolvedAutoReplaceMode !== "off",
        autoReplaceMode: resolvedAutoReplaceMode,
        autoReplaceMaxImageMb: clampAutoReplaceMaxImageMb(parsed.autoReplaceMaxImageMb),
        autoReplaceCatchup:
          typeof parsed.autoReplaceCatchup === "boolean"
            ? parsed.autoReplaceCatchup
            : defaults.autoReplaceCatchup,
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
        fileTransfer: normalizeFileTransferSettings(parsed.fileTransfer),
        extensions: normalizeExtensionsSettings(parsed.extensions, {
          hasOpenaiKey: false,
          hasDeeplKey: false,
        }),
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
    const {
      hasSyncToken: _omitToken,
      hasLanSecret: _omitLanSecret,
      extensions,
      ...nonSecret
    } = settings;
    void _omitToken;
    void _omitLanSecret;
    const sanitizedExtensions = extensions
      ? {
          ...extensions,
          translator: (() => {
            const {
              hasOpenaiKey: _omitOpenai,
              hasDeeplKey: _omitDeepl,
              ...nonSecretTranslator
            } = extensions.translator;
            void _omitOpenai;
            void _omitDeepl;
            return nonSecretTranslator;
          })(),
        }
      : undefined;
    window.localStorage.setItem(
      SETTINGS_STORAGE_KEY,
      JSON.stringify({
        ...nonSecret,
        ...(sanitizedExtensions ? { extensions: sanitizedExtensions } : {}),
      }),
    );
  } catch {
    // Ignore storage quota or sandbox errors.
  }
}

function resolveInitialPreviewAutoReplacePaused(): boolean {
  if (typeof window === "undefined") return false;
  const raw = new URLSearchParams(window.location.search).get("autoReplacePaused");
  return raw === "true" || raw === "1";
}

function resolveInitialPreviewSyncStatus(settings: AppSettings): SyncStatusDto {
  const mode = settings.syncMode;
  const autoReplacePaused = resolveInitialPreviewAutoReplacePaused();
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
          autoReplacePaused,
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
          autoReplacePaused,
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
          autoReplacePaused,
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
          autoReplacePaused,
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
          autoReplacePaused,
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
          autoReplacePaused,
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
          autoReplacePaused,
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
    autoReplacePaused,
  };
}

type ClipboardListener = () => void;
type SettingsListener = (settings: AppSettings) => void;
type SyncStatusListener = (status: SyncStatusDto) => void;
type SearchPatchListener = (patch: SearchPatchEvent) => void;
type TaskStreamListener = (event: TaskStreamEvent) => void;
type UpdateStatusListener = (status: UpdateStatusDto) => void;
type TransferUpdatedListener = (transfer: FileTransferDto) => void;
type PendingSendFilesListener = (paths: string[]) => void;

function createInitialMockTransfers(nowMs: number): FileTransferDto[] {
  return [
    {
      transferId: "xfer-demo-recv-1",
      direction: "receive",
      channel: "lan_p2p",
      sourceMode: "explicit_send",
      peerDeviceId: "macbook-air-m3",
      status: "completed",
      files: [
        {
          fileIndex: 0,
          fileName: "Palex-Wireframes-v2.pdf",
          byteSize: 4_820_400,
          transferredBytes: 4_820_400,
          sha256: "a4f8b92c7e1345a8b09c2e7a90f32d11b8234a912c0918ab45312d89c12e0144",
          mime: "application/pdf",
          localPath: "~/Downloads/Palex/Palex-Wireframes-v2.pdf",
          status: "completed",
        },
      ],
      totalBytes: 4_820_400,
      transferredBytes: 4_820_400,
      speedBytesPerSec: 0,
      createdAtMs: nowMs - 4 * 60_000,
      updatedAtMs: nowMs - 4 * 60_000 + 800,
      skippedDirectories: 0,
    },
    {
      transferId: "xfer-demo-pull-2",
      direction: "receive",
      channel: "lan_p2p",
      sourceMode: "clipboard_pull",
      peerDeviceId: "macbook-air-m3",
      status: "available_to_pull",
      files: [
        {
          fileIndex: 0,
          fileName: "design-assets-bundle.zip",
          byteSize: 82_208_000,
          transferredBytes: 0,
          sha256: "c19e4a77f20b889c45210a33f90b12e471a98c02b114d55e820f31a7c99d0012",
          mime: "application/zip",
          localPath: null,
          status: "available_to_pull",
        },
      ],
      totalBytes: 82_208_000,
      transferredBytes: 0,
      speedBytesPerSec: 0,
      createdAtMs: nowMs - 14 * 60_000,
      updatedAtMs: nowMs - 14 * 60_000,
      skippedDirectories: 0,
    },
  ];
}

const MOCK_CURRENT_VERSION = "0.1.1";
const MOCK_LATEST_VERSION = "0.1.2";
const MOCK_RELEASE_URL = "https://github.com/Nexusyyan/palex/releases/tag/v0.1.2";
const MOCK_RELEASE_NOTES = [
  "- Add built-in cross-platform auto-updater with SHA-256 verification and atomic restart.",
  "- Add adaptive macOS menu bar & Windows live taskbar theme tray icons.",
  "- Dismiss command palette on first Escape right after copying an item.",
].join("\n");

function createIdleUpdateStatus(): UpdateStatusDto {
  return {
    phase: "idle",
    currentVersion: MOCK_CURRENT_VERSION,
    latestVersion: null,
    releaseTag: null,
    releaseNotes: null,
    releaseUrl: null,
    publishedAt: null,
    assetName: null,
    assetSize: null,
    downloadedBytes: 0,
    totalBytes: null,
    canSelfInstall: true,
    checkedAtMs: null,
    message: null,
  };
}

function createAvailableUpdateStatus(nowMs: number): UpdateStatusDto {
  const assetName = isMacPlatform()
    ? `palex-v${MOCK_LATEST_VERSION}-aarch64-macos.zip`
    : `palex-v${MOCK_LATEST_VERSION}-x86_64-windows.exe`;
  const assetSize = isMacPlatform() ? 4_920_000 : 5_480_000;
  return {
    phase: "available",
    currentVersion: MOCK_CURRENT_VERSION,
    latestVersion: MOCK_LATEST_VERSION,
    releaseTag: `v${MOCK_LATEST_VERSION}`,
    releaseNotes: MOCK_RELEASE_NOTES,
    releaseUrl: MOCK_RELEASE_URL,
    publishedAt: "2026-11-29T09:00:00Z",
    assetName,
    assetSize,
    downloadedBytes: 0,
    totalBytes: assetSize,
    canSelfInstall: true,
    checkedAtMs: nowMs,
    message: null,
  };
}

function resolveInitialPreviewUpdateStatus(): UpdateStatusDto {
  const now = Date.now();
  if (typeof window !== "undefined") {
    const raw = new URLSearchParams(window.location.search).get("updateState") as
      | UpdatePhase
      | null;
    if (raw === "available") {
      return createAvailableUpdateStatus(now);
    }
    if (raw === "up_to_date") {
      return {
        ...createIdleUpdateStatus(),
        phase: "up_to_date",
        latestVersion: MOCK_CURRENT_VERSION,
        releaseTag: `v${MOCK_CURRENT_VERSION}`,
        releaseUrl: `https://github.com/Nexusyyan/palex/releases/tag/v${MOCK_CURRENT_VERSION}`,
        checkedAtMs: now,
      };
    }
    if (raw === "downloading") {
      const avail = createAvailableUpdateStatus(now);
      return {
        ...avail,
        phase: "downloading",
        downloadedBytes: Math.round((avail.assetSize ?? 5_000_000) * 0.62),
      };
    }
    if (raw === "error") {
      return {
        ...createIdleUpdateStatus(),
        phase: "error",
        checkedAtMs: now,
        message: "GitHub Releases API returned HTTP 503 (preview error state)",
      };
    }
  }
  return createIdleUpdateStatus();
}

class MockPalexBackend {
  private clips: ClipboardEntryDto[] = createInitialClips(Date.now());
  private fullTextBlobs = new Map<string, string>();
  private appUsageCounts = new Map<string, { count: number; lastUsedMs: number }>();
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
  private providerSecrets = new Map<string, string>();
  private autoReplacePaused = resolveInitialPreviewAutoReplacePaused();
  private syncStatus: SyncStatusDto = resolveInitialPreviewSyncStatus(this.settings);
  private updateStatus: UpdateStatusDto = resolveInitialPreviewUpdateStatus();
  private readonly clipboardListeners = new Set<ClipboardListener>();
  private readonly settingsListeners = new Set<SettingsListener>();
  private readonly syncStatusListeners = new Set<SyncStatusListener>();
  private readonly searchPatchListeners = new Set<SearchPatchListener>();
  private readonly taskStreamListeners = new Set<TaskStreamListener>();
  private readonly updateStatusListeners = new Set<UpdateStatusListener>();
  private readonly transferListeners = new Set<TransferUpdatedListener>();
  private readonly pendingSendListeners = new Set<PendingSendFilesListener>();
  private transfers: FileTransferDto[] = createInitialMockTransfers(Date.now());
  private pendingSendFiles: string[] = [];
  private readonly activeTaskTimers = new Map<string, number[]>();
  private readonly activeUpdateTimers: number[] = [];
  private taskCounter = 0;

  private clearAllTaskTimers(): void {
    for (const timers of this.activeTaskTimers.values()) {
      for (const timer of timers) {
        clearTimeout(timer);
      }
    }
    this.activeTaskTimers.clear();
    while (this.activeUpdateTimers.length > 0) {
      const timer = this.activeUpdateTimers.pop();
      if (timer !== undefined) {
        clearTimeout(timer);
      }
    }
  }

  reset(overrides?: {
    settings?: Partial<AppSettings>;
    clips?: ClipboardEntryDto[];
    fullTexts?: Record<string, string>;
    syncToken?: string | null;
    lanSecret?: string | null;
    syncStatus?: SyncStatusDto;
    updateStatus?: UpdateStatusDto;
    providerSecrets?: Record<string, string>;
  }): void {
    this.clearAllTaskTimers();
    this.clips = overrides?.clips
      ? overrides.clips.map((c) => ({ ...c }))
      : createInitialClips(Date.now());
    this.fullTextBlobs.clear();
    this.appUsageCounts.clear();
    if (overrides?.fullTexts) {
      for (const [id, fullText] of Object.entries(overrides.fullTexts)) {
        this.fullTextBlobs.set(id, fullText);
      }
    }
    const defaults = createDefaultSettings();
    this.syncToken = overrides?.syncToken ?? null;
    this.lanSecret = overrides?.lanSecret ?? null;
    this.providerSecrets.clear();
    if (overrides?.providerSecrets) {
      for (const [k, v] of Object.entries(overrides.providerSecrets)) {
        this.providerSecrets.set(k, v);
      }
    }
    const normalizedExt = normalizeExtensionsSettings(
      overrides?.settings?.extensions ?? defaults.extensions,
      {
        hasOpenaiKey: this.providerSecrets.has("translator:openai_api_key"),
        hasDeeplKey: this.providerSecrets.has("translator:deepl_api_key"),
      },
    );
    const resolvedAutoReplaceMode: AutoReplaceClipboardMode = isAutoReplaceClipboardMode(
      overrides?.settings?.autoReplaceMode,
    )
      ? overrides.settings.autoReplaceMode
      : typeof overrides?.settings?.autoCopyRemoteText === "boolean"
        ? overrides.settings.autoCopyRemoteText
          ? "text_and_images"
          : "off"
        : defaults.autoReplaceMode;
    this.settings = {
      ...defaults,
      ...overrides?.settings,
      autoReplaceMode: resolvedAutoReplaceMode,
      autoCopyRemoteText: resolvedAutoReplaceMode !== "off",
      autoReplaceMaxImageMb: clampAutoReplaceMaxImageMb(
        overrides?.settings?.autoReplaceMaxImageMb ?? defaults.autoReplaceMaxImageMb,
      ),
      autoReplaceCatchup:
        overrides?.settings?.autoReplaceCatchup ?? defaults.autoReplaceCatchup,
      denylistApps: overrides?.settings?.denylistApps
        ? [...overrides.settings.denylistApps]
        : [...defaults.denylistApps],
      lanPeers: overrides?.settings?.lanPeers
        ? [...overrides.settings.lanPeers]
        : [...defaults.lanPeers],
      lanPort: clampLanPort(overrides?.settings?.lanPort ?? defaults.lanPort),
      hasSyncToken: this.syncToken !== null,
      hasLanSecret: this.lanSecret !== null,
      fileTransfer: normalizeFileTransferSettings(
        overrides?.settings?.fileTransfer ?? defaults.fileTransfer,
      ),
      extensions: normalizedExt,
    };
    this.transfers = createInitialMockTransfers(Date.now());
    this.pendingSendFiles = [];
    this.autoReplacePaused = overrides?.syncStatus
      ? Boolean(overrides.syncStatus.autoReplacePaused)
      : resolveInitialPreviewAutoReplacePaused();
    this.syncStatus = overrides?.syncStatus
      ? {
          ...overrides.syncStatus,
          peers: overrides.syncStatus.peers.map((p) => ({ ...p })),
          autoReplacePaused: this.autoReplacePaused,
        }
      : resolveInitialPreviewSyncStatus(this.settings);
    this.updateStatus = overrides?.updateStatus
      ? { ...overrides.updateStatus }
      : resolveInitialPreviewUpdateStatus();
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

  onSearchPatch(listener: SearchPatchListener): () => void {
    this.searchPatchListeners.add(listener);
    return () => {
      this.searchPatchListeners.delete(listener);
    };
  }

  onTaskStream(listener: TaskStreamListener): () => void {
    this.taskStreamListeners.add(listener);
    return () => {
      this.taskStreamListeners.delete(listener);
    };
  }

  onTransferUpdated(listener: TransferUpdatedListener): () => void {
    this.transferListeners.add(listener);
    return () => {
      this.transferListeners.delete(listener);
    };
  }

  onPendingSendFiles(listener: PendingSendFilesListener): () => void {
    this.pendingSendListeners.add(listener);
    return () => {
      this.pendingSendListeners.delete(listener);
    };
  }

  private emitTransferUpdated(dto: FileTransferDto): void {
    const cloned = { ...dto, files: dto.files.map((f) => ({ ...f })) };
    for (const listener of this.transferListeners) {
      listener(cloned);
    }
  }

  queueMockSendFiles(paths: string[]): void {
    const cleaned = paths.map((p) => p.trim()).filter(Boolean);
    if (cleaned.length === 0) return;
    this.pendingSendFiles = Array.from(new Set([...this.pendingSendFiles, ...cleaned]));
    for (const listener of this.pendingSendListeners) {
      listener([...this.pendingSendFiles]);
    }
  }

  onUpdateStatus(listener: UpdateStatusListener): () => void {
    this.updateStatusListeners.add(listener);
    return () => {
      this.updateStatusListeners.delete(listener);
    };
  }

  setUpdateStatusForTest(next: UpdateStatusDto): void {
    this.updateStatus = { ...next };
    this.emitUpdateStatus();
  }

  private emitUpdateStatus(): void {
    const snapshot = { ...this.updateStatus };
    for (const listener of this.updateStatusListeners) {
      listener(snapshot);
    }
  }

  emitSearchPatchForTest(patch: SearchPatchEvent): void {
    for (const listener of this.searchPatchListeners) {
      listener(patch);
    }
  }

  emitTaskStreamForTest(event: TaskStreamEvent): void {
    for (const listener of this.taskStreamListeners) {
      listener(event);
    }
  }

  setSyncStatusForTest(next: SyncStatusDto): void {
    this.autoReplacePaused = Boolean(next.autoReplacePaused);
    this.syncStatus = {
      ...next,
      peers: next.peers.map((p) => ({ ...p })),
      autoReplacePaused: this.autoReplacePaused,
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

  private emitTaskStream(event: TaskStreamEvent): void {
    for (const listener of this.taskStreamListeners) {
      listener(event);
    }
  }

  private getExtensions(): ExtensionsSettings {
    return normalizeExtensionsSettings(this.settings.extensions, {
      hasOpenaiKey: this.providerSecrets.has("translator:openai_api_key"),
      hasDeeplKey: this.providerSecrets.has("translator:deepl_api_key"),
    });
  }

  private cloneSettings(): AppSettings {
    return {
      ...this.settings,
      hasSyncToken: this.syncToken !== null,
      hasLanSecret: this.lanSecret !== null,
      denylistApps: [...this.settings.denylistApps],
      lanPeers: [...this.settings.lanPeers],
      extensions: this.getExtensions(),
    };
  }

  private cloneSyncStatus(): SyncStatusDto {
    return {
      ...this.syncStatus,
      peers: this.syncStatus.peers.map((p) => ({ ...p })),
      autoReplacePaused: this.autoReplacePaused,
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

  private buildFileResultItem(file: MockFileEntry, score: number, matchIndices: number[]): PaletteResultItem {
    const extUpper = file.extension ? file.extension.toUpperCase() : file.isDir ? "DIR" : "FILE";
    return {
      id: file.id,
      providerId: "file_search",
      title: file.name,
      subtitle: file.path,
      category: "file",
      score,
      matchIndices,
      badge: {
        label: file.isDir ? "Folder" : extUpper,
        tone: file.isDir ? "sand" : "teal",
      },
      icon: file.isDir
        ? { kind: "builtin", name: "folder", tone: "sand" }
        : { kind: "ext_badge", ext: extUpper, tone: "teal" },
      actions: [
        { id: "open", label: "Open", shortcutHint: "Enter", isDefault: true },
        { id: "reveal", label: "Reveal in Finder", shortcutHint: "Shift+Enter" },
        { id: "copy_path", label: "Copy Path", shortcutHint: "Cmd+C" },
        { id: "open_terminal", label: "Open in Terminal", shortcutHint: "Alt+Enter" },
      ],
      preview: {
        kind: "file_meta",
        path: file.path,
        isDir: file.isDir,
        sizeBytes: file.sizeBytes,
        modifiedMs: Date.now() - file.modifiedOffsetMs,
        extension: file.extension,
      },
      payload: { path: file.path, isDir: file.isDir },
    };
  }

  private resolveScopeAndQuery(
    rawQuery: string,
    explicitScope: string | null | undefined,
    ext: ExtensionsSettings,
  ): { scope: ScopeBadgeDto | null; scopedQuery: string; quicklink?: QuicklinkConfig } {
    const trimmedStart = rawQuery.trimStart();
    const fileTrigger = ext.fileSearch.trigger || "f";
    const trTrigger = ext.translator.trigger || "tr";
    const shellTrigger = ext.shell.trigger || ">";

    if (explicitScope) {
      const stripIfPrefixed = (triggers: string[], input: string): string => {
        for (const trig of triggers) {
          if (input.toLowerCase().startsWith(`${trig.toLowerCase()} `)) {
            return input.slice(trig.length + 1).trim();
          }
        }
        return input.trim();
      };

      if (explicitScope === "file_search" && ext.fileSearch.enabled) {
        return {
          scope: { id: "file_search", trigger: fileTrigger, label: "Files", tone: "teal" },
          scopedQuery: stripIfPrefixed([fileTrigger, "file"], trimmedStart),
        };
      }
      if (explicitScope === "translator" && ext.translator.enabled) {
        return {
          scope: { id: "translator", trigger: trTrigger, label: "Translate", tone: "lilac" },
          scopedQuery: stripIfPrefixed([trTrigger, "fy"], trimmedStart),
        };
      }
      if (explicitScope === "shell" && ext.shell.enabled) {
        return {
          scope: { id: "shell", trigger: shellTrigger, label: "Shell", tone: "peach" },
          scopedQuery: stripIfPrefixed([shellTrigger, "$"], trimmedStart),
        };
      }
      if (explicitScope === "ssh" && ext.shell.sshEnabled) {
        return {
          scope: { id: "ssh", trigger: "ssh", label: "SSH", tone: "sky" },
          scopedQuery: stripIfPrefixed(["ssh"], trimmedStart),
        };
      }
      if (explicitScope === "dev_utils" && ext.devUtilsEnabled) {
        return {
          scope: { id: "dev_utils", trigger: "dev", label: "Dev", tone: "sand" },
          scopedQuery: trimmedStart.trim(),
        };
      }
      if (explicitScope.startsWith("quicklink:") && ext.quicklinks.enabled) {
        const kw = explicitScope.slice("quicklink:".length);
        const ql = ext.quicklinks.items.find((item) => item.keyword === kw);
        if (ql) {
          return {
            scope: { id: explicitScope, trigger: ql.keyword, label: ql.title, tone: "sky" },
            scopedQuery: stripIfPrefixed([ql.keyword], trimmedStart),
            quicklink: ql,
          };
        }
      }
    }

    const prefixMatch = /^([^\s]+)\s+(.*)$/.exec(trimmedStart);
    const singleToken = trimmedStart.trim();
    const token = (prefixMatch ? prefixMatch[1] : singleToken).toLowerCase();
    const rest = prefixMatch ? prefixMatch[2].trim() : "";

    if (prefixMatch) {
      if (
        ext.fileSearch.enabled &&
        (token === fileTrigger.toLowerCase() || token === "file")
      ) {
        return {
          scope: { id: "file_search", trigger: fileTrigger, label: "Files", tone: "teal" },
          scopedQuery: rest,
        };
      }
      if (
        ext.translator.enabled &&
        (token === trTrigger.toLowerCase() || token === "fy")
      ) {
        return {
          scope: { id: "translator", trigger: trTrigger, label: "Translate", tone: "lilac" },
          scopedQuery: rest,
        };
      }
      if (
        ext.shell.enabled &&
        (token === shellTrigger.toLowerCase() || token === "$")
      ) {
        return {
          scope: { id: "shell", trigger: shellTrigger, label: "Shell", tone: "peach" },
          scopedQuery: rest,
        };
      }
      if (ext.shell.sshEnabled && token === "ssh") {
        return {
          scope: { id: "ssh", trigger: "ssh", label: "SSH", tone: "sky" },
          scopedQuery: rest,
        };
      }
      if (ext.quicklinks.enabled) {
        const ql = ext.quicklinks.items.find((item) => item.keyword.toLowerCase() === token);
        if (ql) {
          return {
            scope: {
              id: `quicklink:${ql.keyword}`,
              trigger: ql.keyword,
              label: ql.title,
              tone: "sky",
            },
            scopedQuery: rest,
            quicklink: ql,
          };
        }
      }
    }

    if (ext.devUtilsEnabled) {
      const devTriggers = ["uuid", "b64", "url", "jwt", "sha256", "json", "pw"];
      if (devTriggers.includes(token)) {
        return {
          scope: { id: "dev_utils", trigger: token, label: "Dev", tone: "sand" },
          scopedQuery: trimmedStart.trim(),
        };
      }
    }

    return { scope: null, scopedQuery: trimmedStart.trim() };
  }

  private buildDevUtilsItems(input: string): PaletteResultItem[] {
    const parts = input.trim().split(/\s+/);
    const cmd = (parts[0] ?? "").toLowerCase();
    const arg = input.trim().slice(cmd.length).trim();
    const fallbackClipText =
      this.clips.find((c) => c.kind === "text")?.inlineText ??
      this.clips[0]?.previewText ??
      "palex-warm-paper";

    if (cmd === "uuid") {
      const uuid = generateMockUuid();
      return [
        {
          id: `dev:uuid:${uuid}`,
          providerId: "dev_utils",
          title: uuid,
          subtitle: "UUID v4 - Press Enter to copy",
          category: "plugin",
          score: 9800,
          matchIndices: [],
          calculatorValue: uuid,
          highlightCard: true,
          badge: { label: "UUID", tone: "sand" },
          icon: { kind: "builtin", name: "code", tone: "sand" },
          actions: [{ id: "copy", label: "Copy UUID", shortcutHint: "Enter", isDefault: true }],
          payload: { text: uuid, recordHistory: true },
        },
      ];
    }

    if (cmd === "pw") {
      const len = arg ? Number(arg) : 20;
      const pw = generateMockPassword(Number.isFinite(len) ? len : 20);
      return [
        {
          id: `dev:pw:${pw.length}`,
          providerId: "dev_utils",
          title: pw,
          subtitle: `${pw.length}-char CSPRNG password (concealed copy, never stored in history)`,
          category: "plugin",
          score: 9800,
          matchIndices: [],
          calculatorValue: pw,
          highlightCard: true,
          badge: { label: "Concealed", tone: "rose" },
          icon: { kind: "builtin", name: "code", tone: "rose" },
          actions: [
            { id: "copy_concealed", label: "Copy Concealed", shortcutHint: "Enter", isDefault: true },
          ],
          payload: { text: pw, recordHistory: false },
        },
      ];
    }

    if (cmd === "jwt") {
      const demoJwt =
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJwYWxleC1zdHVkaW8iLCJyb2xlIjoiZGV2ZWxvcGVyIiwiZXhwIjoxOTAwMDAwMDAwfQ.signature";
      const token = arg.includes(".") ? arg : demoJwt;
      const segments = token.split(".");
      const headerJson = decodeBase64UrlJson(segments[0] ?? "");
      const payloadJson = decodeBase64UrlJson(segments[1] ?? "");
      const body = `// Header\n${headerJson}\n\n// Payload\n${payloadJson}`;
      return [
        {
          id: "dev:jwt",
          providerId: "dev_utils",
          title: "Decode JWT Token",
          subtitle: arg ? "Decoded inline JWT claims offline" : "Decoded sample JWT claims offline",
          category: "plugin",
          score: 9700,
          matchIndices: [],
          badge: { label: "JWT", tone: "sand" },
          icon: { kind: "builtin", name: "code", tone: "sand" },
          actions: [{ id: "copy", label: "Copy Payload", shortcutHint: "Enter", isDefault: true }],
          preview: {
            kind: "rich_text",
            title: "JWT Inspector (Offline)",
            subtitle: "HS256 - Valid signature structure",
            body,
            mono: true,
            badges: [
              { label: "Offline", tone: "sage" },
              { label: "Valid exp", tone: "sky" },
            ],
          },
          payload: { text: payloadJson, recordHistory: true },
        },
      ];
    }

    if (cmd === "b64") {
      const source = arg || fallbackClipText;
      const encoded = btoa(unescape(encodeURIComponent(source)));
      return [
        {
          id: "dev:b64:encode",
          providerId: "dev_utils",
          title: encoded,
          subtitle: `Base64 encode of "${source.slice(0, 32)}"`,
          category: "plugin",
          score: 9700,
          matchIndices: [],
          badge: { label: "Base64", tone: "sand" },
          icon: { kind: "builtin", name: "code", tone: "sand" },
          actions: [{ id: "copy", label: "Copy Base64", shortcutHint: "Enter", isDefault: true }],
          preview: {
            kind: "rich_text",
            title: "Base64 Encoded",
            subtitle: `${source.length} chars -> ${encoded.length} chars`,
            body: encoded,
            mono: true,
            badges: [{ label: "Base64", tone: "sand" }],
          },
          payload: { text: encoded, recordHistory: true },
        },
      ];
    }

    if (cmd === "url") {
      const source = arg || fallbackClipText;
      const encoded = encodeURIComponent(source);
      return [
        {
          id: "dev:url:encode",
          providerId: "dev_utils",
          title: encoded,
          subtitle: "URL-encoded text - Enter to copy",
          category: "plugin",
          score: 9700,
          matchIndices: [],
          badge: { label: "URL", tone: "sky" },
          icon: { kind: "builtin", name: "code", tone: "sky" },
          actions: [{ id: "copy", label: "Copy Encoded", shortcutHint: "Enter", isDefault: true }],
          payload: { text: encoded, recordHistory: true },
        },
      ];
    }

    if (cmd === "json") {
      const rawJson = arg || '{"name":"Palex","preset":"04-notion-arc-warm","offline":true}';
      let formatted = rawJson;
      let valid = true;
      try {
        formatted = JSON.stringify(JSON.parse(rawJson), null, 2);
      } catch {
        valid = false;
      }
      return [
        {
          id: "dev:json:format",
          providerId: "dev_utils",
          title: valid ? "Format JSON (2-space indent)" : "Invalid JSON syntax",
          subtitle: valid ? "Press Enter to copy pretty JSON" : "Check quotes or trailing commas",
          category: "plugin",
          score: 9700,
          matchIndices: [],
          badge: { label: "JSON", tone: valid ? "sage" : "rose" },
          icon: { kind: "builtin", name: "code", tone: valid ? "sage" : "rose" },
          actions: [{ id: "copy", label: "Copy JSON", shortcutHint: "Enter", isDefault: true }],
          preview: {
            kind: "rich_text",
            title: "JSON Formatter",
            subtitle: valid ? "Valid JSON document" : "Parse error",
            body: formatted,
            mono: true,
            badges: [{ label: valid ? "Valid" : "Invalid", tone: valid ? "sage" : "rose" }],
          },
          payload: { text: formatted, recordHistory: true },
        },
      ];
    }

    if (cmd === "sha256") {
      const source = arg || fallbackClipText;
      let hash = 2166136261;
      for (let i = 0; i < source.length; i += 1) {
        hash ^= source.charCodeAt(i);
        hash = Math.imul(hash, 16777619);
      }
      const hexChunk = (hash >>> 0).toString(16).padStart(8, "0");
      const digest = `${hexChunk}e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b`;
      return [
        {
          id: "dev:sha256",
          providerId: "dev_utils",
          title: digest,
          subtitle: `SHA-256 digest of "${source.slice(0, 28)}"`,
          category: "plugin",
          score: 9700,
          matchIndices: [],
          badge: { label: "SHA-256", tone: "sand" },
          icon: { kind: "builtin", name: "code", tone: "sand" },
          actions: [{ id: "copy", label: "Copy Digest", shortcutHint: "Enter", isDefault: true }],
          preview: {
            kind: "rich_text",
            title: "SHA-256 Digest",
            subtitle: `${source.length} bytes`,
            body: digest,
            mono: true,
            badges: [{ label: "SHA-256", tone: "sand" }],
          },
          payload: { text: digest, recordHistory: true },
        },
      ];
    }

    return [];
  }

  private buildShortcutCatalogItems(ext: ExtensionsSettings, query: string): {
    items: PaletteResultItem[];
    totalAvailable: number;
  } {
    type ShortcutSpec = {
      id: string;
      shortcutKey: string | null;
      title: string;
      subtitle: string;
      trigger: string;
      aliases: string[];
      replaceQuery: string | null;
      sourceLabel: string;
      sourceKind: "builtin" | "dev" | "system" | "quicklink" | "plugin";
      iconName: string;
      tone: "sand" | "sage" | "sky" | "lilac" | "butter" | "rose" | "teal" | "peach" | "gray";
      examples: string[];
      detailNote: string;
      keywords: string[];
      baseScore: number;
    };

    const specs: ShortcutSpec[] = [];

    if (ext.fileSearch.enabled) {
      const trig = ext.fileSearch.trigger.trim() || "f";
      const aliases = trig.toLowerCase() === "file" ? [] : ["file"];
      specs.push({
        id: "shortcut:file_search",
        shortcutKey: "fileSearch",
        title: "File Search",
        subtitle: `Type \`${trig} <name>\` or \`file <name>\` to search local files`,
        trigger: `${trig} `,
        aliases,
        replaceQuery: `${trig} `,
        sourceLabel: "Built-in",
        sourceKind: "builtin",
        iconName: "folder",
        tone: "teal",
        examples: [`${trig} report`, `${trig} DESIGN.md`, "file Cargo.toml"],
        detailNote:
          "Searches local files via Everything IPC (Windows) or Spotlight (macOS) with zero RAM index.",
        keywords: [
          trig,
          "file",
          "files",
          "folder",
          "everything",
          "spotlight",
          "\u6587\u4EF6",
          "\u6587\u4EF6\u641C\u7D22",
        ],
        baseScore: 980,
      });
    }

    if (ext.translator.enabled) {
      const trig = ext.translator.trigger.trim() || "tr";
      const aliases = trig.toLowerCase() === "fy" ? [] : ["fy"];
      specs.push({
        id: "shortcut:translator",
        shortcutKey: "translator",
        title: "Translator",
        subtitle: `Type \`${trig} <text>\` or \`fy <text>\` (supports \`->ja\`, \`en:fr\`)`,
        trigger: `${trig} `,
        aliases,
        replaceQuery: `${trig} `,
        sourceLabel: "Built-in",
        sourceKind: "builtin",
        iconName: "languages",
        tone: "lilac",
        examples: [`${trig} hello world`, `${trig} ->ja good morning`, "fy en:zh-CN warm paper"],
        detailNote: "Privacy-first prefix-only translation with 7-day local SQLite cache.",
        keywords: [trig, "fy", "translate", "translator", "language", "\u7FFB\u8BD1"],
        baseScore: 970,
      });
    }

    if (ext.shell.enabled) {
      const trig = ext.shell.trigger.trim() || ">";
      const aliases = trig === "$" ? [] : ["$"];
      specs.push({
        id: "shortcut:shell",
        shortcutKey: "shell",
        title: "Quick Shell",
        subtitle: `Type \`${trig} <command>\` or \`$ <command>\` and press Enter to run`,
        trigger: `${trig} `,
        aliases,
        replaceQuery: `${trig} `,
        sourceLabel: "Built-in",
        sourceKind: "builtin",
        iconName: "terminal",
        tone: "peach",
        examples: [`${trig} git status`, "$ uname -a", `${trig} cargo test`],
        detailNote:
          "Runs on submit only with bounded inline streaming output and destructive command guards.",
        keywords: [trig, "$", "shell", "terminal", "cmd", "\u7EC8\u7AEF", "\u547D\u4EE4\u884C"],
        baseScore: 960,
      });
    }

    if (ext.shell.sshEnabled) {
      specs.push({
        id: "shortcut:ssh",
        shortcutKey: "ssh",
        title: "SSH Hosts",
        subtitle: "Type `ssh <host>` to connect saved ~/.ssh/config hosts",
        trigger: "ssh ",
        aliases: [],
        replaceQuery: "ssh ",
        sourceLabel: "Built-in",
        sourceKind: "builtin",
        iconName: "server",
        tone: "sky",
        examples: ["ssh ", "ssh prod"],
        detailNote: "Lazily parses ~/.ssh/config and opens the selected host in your external terminal.",
        keywords: ["ssh", "host", "server", "remote", "\u4E3B\u673A", "\u670D\u52A1\u5668"],
        baseScore: 950,
      });
    }

    if (ext.smartEval.enabled) {
      const target = ext.smartEval.defaultCurrency || "CNY";
      specs.push({
        id: "shortcut:smart_eval:currency",
        shortcutKey: "smartEvalCurrency",
        title: "Currency Converter",
        subtitle: "Try 3600 TRY, 100 AUD, $49.99, or 500 jpy for live FX rates",
        trigger: "100 USD",
        aliases: ["TRY / AUD / EUR", "$ / JPY / CNY"],
        replaceQuery: target.toUpperCase() === "USD" ? "100 USD to CNY" : `100 USD to ${target}`,
        sourceLabel: "Smart Eval",
        sourceKind: "builtin",
        iconName: "currency",
        tone: "butter",
        examples: ["3600 TRY", "100 AUD", "$49.99 to cny", "500 jpy"],
        detailNote: `Converts 36+ currencies offline-first with 12h live rate cache. Default target: ${target}.`,
        keywords: [
          "currency",
          "fx",
          "usd",
          "cny",
          "try",
          "aud",
          "\u6C47\u7387",
          "\u91CC\u62C9",
          "\u571F\u8033\u5176\u91CC\u62C9",
          "\u6FB3\u5143",
          "\u6FB3\u5E01",
        ],
        baseScore: 940,
      });

      specs.push({
        id: "shortcut:smart_eval:tools",
        shortcutKey: "smartEvalTools",
        title: "Units, Color, Radix & Time",
        subtitle: "Try `512 mb to gib`, `#cf4529`, `0xff`, `now`, or `48 * 12`",
        trigger: "#hex / now",
        aliases: ["10 gb to mib", "0xff"],
        replaceQuery: "512 MB to GiB",
        sourceLabel: "Smart Eval",
        sourceKind: "builtin",
        iconName: "calculator",
        tone: "butter",
        examples: ["512 MB to GiB", "24px to rem", "#cf4529", "0xff", "now"],
        detailNote:
          "Instant offline unit conversions (data, length, weight, temp, CSS), color swatch previews, radix bases, and timestamps.",
        keywords: [
          "unit",
          "units",
          "calc",
          "color",
          "hex",
          "radix",
          "now",
          "\u5355\u4F4D",
          "\u989C\u8272",
          "\u8FDB\u5236",
        ],
        baseScore: 930,
      });
    }

    if (ext.devUtilsEnabled) {
      const devList: Array<[string, string, string, string, string, ShortcutSpec["tone"], string[]]> = [
        ["uuid", "devUuid", "UUID Generator", "Type `uuid` to generate UUID v4 and v7", "uuid", "teal", ["uuid", "guid"]],
        ["pw", "devPassword", "Password Generator", "Type `pw [length]` for a concealed CSPRNG password", "pw", "rose", ["pw", "password", "\u5BC6\u7801"]],
        ["b64", "devBase64", "Base64 Encode / Decode", "Type `b64 [text]` (defaults to clipboard)", "b64 ", "teal", ["b64", "base64", "\u7F16\u7801"]],
        ["url", "devUrl", "URL Encode / Decode", "Type `url [text]` (defaults to clipboard)", "url ", "sky", ["url", "uri"]],
        ["jwt", "devJwt", "JWT Inspector (Offline)", "Type `jwt [token]` to inspect header & claims", "jwt", "lilac", ["jwt", "token"]],
        ["sha256", "devSha256", "SHA-256 Hash", "Type `sha256 [text]` to compute SHA-256 digest", "sha256 ", "lilac", ["sha256", "hash", "\u54C8\u5E0C"]],
        ["json", "devJson", "JSON Format & Minify", "Type `json [payload]` to format or minify JSON", "json", "sage", ["json", "format", "\u683C\u5F0F\u5316"]],
      ];
      devList.forEach(([kw, skey, title, subtitle, replaceQuery, tone, kws], idx) => {
        specs.push({
          id: `shortcut:dev:${kw}`,
          shortcutKey: skey,
          title,
          subtitle,
          trigger: kw,
          aliases: [],
          replaceQuery,
          sourceLabel: "Dev Utils",
          sourceKind: "dev",
          iconName: "code",
          tone,
          examples: [replaceQuery.trim()],
          detailNote: "100% offline developer utility.",
          keywords: [...kws, "dev", "utils", "\u5F00\u53D1\u8005"],
          baseScore: 880 - idx * 5,
        });
      });
    }

    if (ext.systemActionsEnabled) {
      specs.push({
        id: "shortcut:system_actions",
        shortcutKey: "systemActions",
        title: "System Actions",
        subtitle: "Type `lock`, `sleep`, `trash`, `dark`, `lan ip`, or `restart`",
        trigger: "lock / ip",
        aliases: ["sleep", "trash", "lan ip", "restart"],
        replaceQuery: "lock",
        sourceLabel: "System",
        sourceKind: "system",
        iconName: "power",
        tone: "gray",
        examples: ["lock", "sleep", "empty trash", "copy lan ip", "restart"],
        detailNote: "Built-in OS actions triggered by ambient keywords in the All tab.",
        keywords: ["system", "lock", "sleep", "trash", "ip", "restart", "\u7CFB\u7EDF", "\u9501\u5C4F"],
        baseScore: 840,
      });
    }

    if (ext.quicklinks.enabled) {
      ext.quicklinks.items.forEach((ql, idx) => {
        specs.push({
          id: `shortcut:quicklink:${ql.keyword}`,
          shortcutKey: null,
          title: ql.title,
          subtitle: `Type \`${ql.keyword} <query>\` -> ${ql.urlTemplate}`,
          trigger: `${ql.keyword} `,
          aliases: [],
          replaceQuery: `${ql.keyword} `,
          sourceLabel: "Quicklink",
          sourceKind: "quicklink",
          iconName: "globe",
          tone: "sky",
          examples: [`${ql.keyword} rust`, `${ql.keyword} tauri`],
          detailNote: `Web Quicklink template:\n${ql.urlTemplate}`,
          keywords: [
            ql.keyword,
            ql.title,
            ql.urlTemplate,
            "quicklink",
            "web",
            "\u7F51\u9875",
            "\u5FEB\u6377\u641C\u7D22",
          ],
          baseScore: 790 - idx * 4,
        });
      });
    }

    const externalPlugins = this.listExtensions().filter(
      (item) => item.tier === "external" && item.enabled,
    );
    externalPlugins.forEach((plugin, idx) => {
      const primary = plugin.triggers[0] || "auto";
      const hasPrefix = Boolean(plugin.triggers[0]);
      specs.push({
        id: `shortcut:plugin:${plugin.id}`,
        shortcutKey: null,
        title: plugin.name,
        subtitle: plugin.description,
        trigger: hasPrefix ? `${primary} ` : primary,
        aliases: plugin.triggers.slice(1),
        replaceQuery: hasPrefix ? `${primary} ` : null,
        sourceLabel: "Plugin",
        sourceKind: "plugin",
        iconName: "puzzle",
        tone: "lilac",
        examples: hasPrefix ? [`${primary} <query>`] : [],
        detailNote: `External Tier 2 plugin (${plugin.id} v${plugin.version}).`,
        keywords: [
          plugin.name,
          plugin.id,
          plugin.description,
          ...plugin.triggers,
          "plugin",
          "\u63D2\u4EF6",
          "\u6269\u5C55",
        ],
        baseScore: 740 - idx * 4,
      });
    });

    const totalAvailable = specs.length;
    const trimmed = query.trim();
    const mapped: PaletteResultItem[] = [];

    for (const spec of specs) {
      let score = spec.baseScore;
      let matchIndices: number[] = [];
      if (trimmed) {
        const titleMatch = fuzzyScoreText(trimmed, spec.title);
        const trigMatch = fuzzyScoreText(trimmed, spec.trigger.trim());
        const subMatch = fuzzyScoreText(trimmed, spec.subtitle);
        const kwScores = spec.keywords
          .map((kw) => fuzzyScoreText(trimmed, kw)?.score ?? 0)
          .filter((s) => s > 0);
        const exactTrigger =
          spec.trigger.trim().toLowerCase() === trimmed.toLowerCase() ||
          spec.aliases.some((a) => a.toLowerCase() === trimmed.toLowerCase());
        const best = Math.max(
          exactTrigger ? 1200 : 0,
          trigMatch ? trigMatch.score + 160 : 0,
          titleMatch ? titleMatch.score + 120 : 0,
          kwScores.length > 0 ? Math.max(...kwScores) + 80 : 0,
          subMatch ? subMatch.score + 20 : 0,
        );
        if (best <= 0) continue;
        score = best;
        matchIndices = titleMatch ? titleMatch.matchIndices : [];
      }

      const detailLines = [`Trigger: ${spec.trigger.trim()}`];
      if (spec.aliases.length > 0) {
        detailLines.push(`Aliases: ${spec.aliases.join(", ")}`);
      }
      if (spec.examples.length > 0) {
        detailLines.push("", "Examples:", ...spec.examples.map((ex) => `  ${ex}`));
      }
      if (spec.detailNote) {
        detailLines.push("", spec.detailNote);
      }

      const triggerCopy = (spec.replaceQuery ?? spec.trigger).trim();
      mapped.push({
        id: spec.id,
        providerId: "builtin.shortcuts",
        title: spec.title,
        subtitle: spec.subtitle,
        category: "command",
        score,
        matchIndices,
        badge: { label: spec.sourceLabel, tone: spec.tone },
        icon: { kind: "builtin", name: spec.iconName, tone: spec.tone },
        actions: [
          {
            id: "apply",
            label: spec.replaceQuery ? "Use Command" : "Configure Extension",
            shortcutHint: "Enter",
            isDefault: true,
          },
          {
            id: "open_settings",
            label: "Configure",
            shortcutHint: "Shift+Enter",
          },
          {
            id: "copy",
            label: "Copy Trigger",
            shortcutHint: "Cmd+C",
          },
        ],
        preview: {
          kind: "rich_text",
          title: spec.title,
          subtitle: spec.subtitle,
          body: detailLines.join("\n"),
          mono: true,
          badges: [
            { label: spec.trigger.trim(), tone: spec.tone },
            { label: spec.sourceLabel, tone: "sand" },
            ...spec.aliases.slice(0, 2).map((alias) => ({ label: alias, tone: "gray" as const })),
          ],
        },
        payload: {
          shortcutKey: spec.shortcutKey,
          trigger: spec.trigger.trim(),
          aliases: spec.aliases,
          examples: spec.examples,
          replaceQuery: spec.replaceQuery,
          triggerCopy,
          sourceKind: spec.sourceKind,
        },
      });
    }

    mapped.sort((a, b) => b.score - a.score || a.title.localeCompare(b.title));
    return { items: mapped, totalAvailable };
  }

  searchPalette(params: SearchPaletteParams): PaletteSearchResponse {
    const rawQuery = params.query;
    const query = rawQuery.trim();
    const tab = params.tab;
    const limit = Math.max(1, params.limit || 40);
    const offset = Math.max(0, Math.floor(params.offset ?? 0));
    const ext = this.getExtensions();
    const results: PaletteResultItem[] = [];
    const shortcutCatalog = this.buildShortcutCatalogItems(ext, tab === "commands" ? query : "");
    const commandCount = shortcutCatalog.totalAvailable;
    const pinnedCount = this.clips.reduce((acc, clip) => (clip.pinned ? acc + 1 : acc), 0);

    if (tab === "commands") {
      const pageItems = shortcutCatalog.items.slice(offset, offset + limit);
      return {
        items: pageItems,
        totalCount: shortcutCatalog.items.length,
        indexedAppCount: MOCK_APPS.length,
        clipboardCount: this.clips.length,
        pinnedCount,
        hasMore: offset + pageItems.length < shortcutCatalog.items.length,
        commandCount,
        queryId: params.queryId,
        activeScope: null,
        pendingProviders: [],
      };
    }

    const resolved =
      tab === "all"
        ? this.resolveScopeAndQuery(rawQuery, params.scope, ext)
        : { scope: null, scopedQuery: query };

    if (resolved.scope) {
      const scoped = resolved.scopedQuery;
      if (resolved.scope.id === "file_search") {
        for (let i = 0; i < MOCK_FILES.length; i += 1) {
          const file = MOCK_FILES[i];
          if (!scoped) {
            results.push(this.buildFileResultItem(file, 900 - i * 15, []));
          } else {
            const nameMatch = fuzzyScoreText(scoped, file.name);
            const pathMatch = fuzzyScoreText(scoped, file.path);
            if (nameMatch || pathMatch) {
              const score = Math.max(
                nameMatch ? nameMatch.score + 120 : 0,
                pathMatch ? pathMatch.score + 40 : 0,
              );
              results.push(
                this.buildFileResultItem(file, score, nameMatch ? nameMatch.matchIndices : []),
              );
            }
          }
        }
      } else if (resolved.scope.id === "translator") {
        if (scoped.length > 0) {
          const tr = mockTranslateText(scoped, ext.translator.defaultTargetLang);
          const providerLabel =
            ext.translator.backend === "openai_compatible"
              ? `OpenAI (${ext.translator.openaiModel})`
              : ext.translator.backend === "deepl"
                ? ext.translator.deeplPro
                  ? "DeepL Pro"
                  : "DeepL Free"
                : "MyMemory Free";
          const needsKey =
            (ext.translator.backend === "openai_compatible" &&
              !ext.translator.hasOpenaiKey &&
              !ext.translator.openaiBaseUrl.includes("127.0.0.1") &&
              !ext.translator.openaiBaseUrl.includes("localhost")) ||
            (ext.translator.backend === "deepl" && !ext.translator.hasDeeplKey);
          results.push({
            id: `tr:${tr.sourceLang}:${tr.targetLang}:${scoped}`,
            providerId: "translator",
            title: tr.translatedText,
            subtitle: `${tr.sourceLang.toUpperCase()} -> ${tr.targetLang.toUpperCase()} via ${providerLabel}`,
            category: "plugin",
            score: 9900,
            matchIndices: [],
            badge: {
              label: `${tr.sourceLang.toUpperCase()} -> ${tr.targetLang.toUpperCase()}`,
              tone: "lilac",
            },
            icon: { kind: "builtin", name: "translate", tone: "lilac" },
            actions: [
              { id: "copy", label: "Copy Translation", shortcutHint: "Enter", isDefault: true },
              ...(needsKey
                ? [{ id: "open_settings", label: "Configure API Key", shortcutHint: "Shift+Enter" }]
                : []),
            ],
            preview: {
              kind: "translation",
              sourceLang: tr.sourceLang,
              targetLang: tr.targetLang,
              sourceText: scoped,
              translatedText: tr.translatedText,
              providerLabel,
              cached: false,
              note: needsKey
                ? "Configure an API key in Settings -> Extensions to enable live calls."
                : null,
            },
            payload: { translatedText: tr.translatedText },
          });
        }
      } else if (resolved.scope.id === "shell") {
        const cmd = scoped;
        if (cmd.length > 0) {
          const risk = classifyShellRisk(cmd);
          results.push({
            id: `shell:run:${cmd}`,
            providerId: "shell",
            title: cmd,
            subtitle:
              risk === "destructive"
                ? "Destructive command detected - two-step confirmation required"
                : "Press Enter to run inline or Shift+Enter for External Terminal",
            category: "command",
            score: 9900,
            matchIndices: [],
            risk,
            badge:
              risk === "destructive"
                ? { label: "Destructive", tone: "rose" }
                : risk === "caution"
                  ? { label: "Caution", tone: "butter" }
                  : { label: "Shell", tone: "peach" },
            icon: {
              kind: "builtin",
              name: "terminal",
              tone: risk === "destructive" ? "rose" : "peach",
            },
            actions: [
              { id: "run", label: "Run in Palex", shortcutHint: "Enter", isDefault: true, risk },
              { id: "open_terminal", label: "Open in Terminal", shortcutHint: "Shift+Enter" },
              { id: "copy", label: "Copy Command", shortcutHint: "Cmd+C" },
            ],
            payload: { command: cmd, cwd: "~/Workspace/palex" },
          });
        }
        const recentHistory = ["git status -sb", "uname -a", "cargo test --workspace"];
        for (let i = 0; i < recentHistory.length; i += 1) {
          const hist = recentHistory[i];
          if (!cmd || hist.toLowerCase().includes(cmd.toLowerCase())) {
            results.push({
              id: `shell:hist:${i}`,
              providerId: "shell",
              title: hist,
              subtitle: "Recent command - Enter to fill or run",
              category: "command",
              score: 600 - i * 10,
              matchIndices: [],
              badge: { label: "History", tone: "gray" },
              icon: { kind: "builtin", name: "terminal", tone: "gray" },
              actions: [
                { id: "replace_query", label: "Edit Command", shortcutHint: "Enter", isDefault: true },
                { id: "run", label: "Run Now", shortcutHint: "Shift+Enter" },
              ],
              payload: { command: hist, cwd: "~/Workspace/palex" },
            });
          }
        }
      } else if (resolved.scope.id === "ssh") {
        for (let i = 0; i < MOCK_SSH_HOSTS.length; i += 1) {
          const host = MOCK_SSH_HOSTS[i];
          const match = scoped ? fuzzyScoreText(scoped, `${host.alias} ${host.hostName}`) : null;
          if (!scoped || match) {
            const sshCmd = `ssh ${host.alias}`;
            results.push({
              id: `ssh:${host.alias}`,
              providerId: "ssh",
              title: host.alias,
              subtitle: `${host.user}@${host.hostName}:${host.port} - ${host.note}`,
              category: "plugin",
              score: match ? match.score + 100 : 880 - i * 15,
              matchIndices: match ? match.matchIndices.filter((idx) => idx < host.alias.length) : [],
              badge: { label: "SSH", tone: "sky" },
              icon: { kind: "builtin", name: "server", tone: "sky" },
              actions: [
                {
                  id: "open_terminal",
                  label: "Connect in Terminal",
                  shortcutHint: "Enter",
                  isDefault: true,
                },
                { id: "copy", label: "Copy Command", shortcutHint: "Cmd+C" },
              ],
              preview: {
                kind: "rich_text",
                title: `SSH Host: ${host.alias}`,
                subtitle: host.note,
                body: `Host ${host.alias}\n  HostName ${host.hostName}\n  User ${host.user}\n  Port ${host.port}`,
                mono: true,
                badges: [
                  { label: "SSH", tone: "sky" },
                  { label: `Port ${host.port}`, tone: "gray" },
                ],
              },
              payload: { alias: host.alias, command: sshCmd },
            });
          }
        }
      } else if (resolved.scope.id === "dev_utils") {
        results.push(...this.buildDevUtilsItems(scoped));
      } else if (resolved.quicklink) {
        const ql = resolved.quicklink;
        const encoded = encodeURIComponent(scoped);
        const url = ql.urlTemplate.replace("{query}", encoded);
        results.push({
          id: `${ql.id}:${scoped}`,
          providerId: "quicklinks",
          title: scoped ? `Search ${ql.title} for "${scoped}"` : `Open ${ql.title}`,
          subtitle: url,
          category: "plugin",
          score: 9850,
          matchIndices: [],
          badge: { label: "Quicklink", tone: "sky" },
          icon: { kind: "builtin", name: "globe", tone: "sky" },
          actions: [
            { id: "open_url", label: "Open in Browser", shortcutHint: "Enter", isDefault: true },
            { id: "copy", label: "Copy URL", shortcutHint: "Cmd+C" },
          ],
          payload: { url },
        });
      }

      results.sort((a, b) => b.score - a.score);
      const pageItems = results.slice(offset, offset + limit);
      return {
        items: pageItems,
        totalCount: results.length,
        indexedAppCount: MOCK_APPS.length,
        clipboardCount: this.clips.length,
        pinnedCount,
        hasMore: offset + pageItems.length < results.length,
        commandCount,
        queryId: params.queryId,
        activeScope: resolved.scope,
        pendingProviders: [],
      };
    }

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
          highlightCard: true,
        });
      } else if (ext.smartEval.enabled) {
        const colorHit = evaluateColorSwatch(query);
        const currencyHit = evaluateCurrency(query, ext.smartEval.defaultCurrency);
        const unitHit = evaluateUnits(query);
        const miscHit = evaluateRadixOrTimestamp(query);
        const evalHit = colorHit ?? currencyHit ?? unitHit ?? miscHit;
        if (evalHit) {
          results.push(evalHit);
        }
      }
    }

    const homeMode: HomeScreenMode = isHomeScreenMode(this.settings.homeScreenMode)
      ? this.settings.homeScreenMode
      : "frequent_first";
    const isEmptyAllHome = !query && tab === "all";
    const skipClipsForAppsOnly = isEmptyAllHome && homeMode === "apps_only";

    if (tab === "all" || tab === "apps") {
      if (!query) {
        const rankedApps = MOCK_APPS.map((app, idx) => {
          const usage = this.appUsageCounts.get(app.id);
          return {
            app,
            idx,
            count: usage?.count ?? 0,
            lastUsedMs: usage?.lastUsedMs ?? 0,
          };
        }).sort((a, b) => {
          if (b.count !== a.count) return b.count - a.count;
          if (b.lastUsedMs !== a.lastUsedMs) return b.lastUsedMs - a.lastUsedMs;
          return a.app.title.localeCompare(b.app.title);
        });

        let freqRank = 0;
        let unusedRank = 0;
        for (let rank = 0; rank < rankedApps.length; rank += 1) {
          const { app, count } = rankedApps[rank];
          let score: number;
          if (tab === "apps" || homeMode === "apps_only") {
            score = 1_000_000 - rank;
          } else if (homeMode === "frequent_first") {
            if (count > 0) {
              score =
                freqRank < 5
                  ? 900_000 - freqRank * 1_000
                  : 480_000 - (freqRank - 5) * 100;
              freqRank += 1;
            } else {
              score = 400_000 - unusedRank;
              unusedRank += 1;
            }
          } else {
            if (count > 0) {
              score = 500_000 - freqRank * 100;
              freqRank += 1;
            } else {
              score = 420_000 - unusedRank;
              unusedRank += 1;
            }
          }
          results.push({
            id: app.id,
            title: app.title,
            subtitle: app.subtitle,
            category: "app",
            score,
            matchIndices: [],
            appPath: app.appPath,
          });
        }
      } else {
        for (let idx = 0; idx < MOCK_APPS.length; idx += 1) {
          const app = MOCK_APPS[idx];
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

    if (tab === "all" && !skipClipsForAppsOnly) {
      for (let idx = 0; idx < MOCK_COMMANDS.length; idx += 1) {
        const cmd = MOCK_COMMANDS[idx];
        if (!query) {
          const score =
            homeMode === "clipboard_first" ? 400_000 - idx * 100 : 420_000 - idx * 100;
          results.push({
            id: cmd.id,
            title: cmd.title,
            subtitle: cmd.subtitle,
            category: "command",
            score,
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

      if (query.length >= 2 && ext.systemActionsEnabled) {
        for (const action of MOCK_SYSTEM_ACTIONS) {
          const titleMatch = fuzzyScoreText(query, action.title);
          const kwMatch = action.keywords
            .map((k) => fuzzyScoreText(query, k))
            .find((m) => m !== null);
          if (titleMatch || kwMatch) {
            results.push({
              id: action.id,
              providerId: "system_actions",
              title: action.title,
              subtitle: action.subtitle,
              category: "command",
              score: Math.max(titleMatch ? titleMatch.score + 60 : 0, kwMatch ? kwMatch.score + 35 : 0),
              matchIndices: titleMatch ? titleMatch.matchIndices : [],
              risk: action.risk,
              badge:
                action.risk === "destructive"
                  ? { label: "System", tone: "rose" }
                  : { label: "System", tone: "gray" },
              icon: {
                kind: "builtin",
                name: "power",
                tone: action.risk === "destructive" ? "rose" : "gray",
              },
              payload: { actionId: action.id },
            });
          }
        }
      }

      if (query.length >= 3 && ext.fileSearch.enabled && ext.fileSearch.ambientEnabled) {
        for (const file of MOCK_FILES) {
          const nameMatch = fuzzyScoreText(query, file.name);
          if (nameMatch) {
            results.push(this.buildFileResultItem(file, nameMatch.score + 20, nameMatch.matchIndices));
          }
        }
      }
    }

    if (!skipClipsForAppsOnly && (tab === "all" || tab === "clipboard" || tab === "pinned")) {
      const sortedClips = [...this.clips].sort((a, b) => {
        if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
        return b.createdAtMs - a.createdAtMs;
      });

      let pinnedSeen = 0;
      let unpinnedSeen = 0;
      for (let idx = 0; idx < sortedClips.length; idx += 1) {
        const clip = sortedClips[idx];
        if (tab === "pinned" && !clip.pinned) {
          continue;
        }
        const subtitle = clip.sourceApp
          ? `${clip.sourceApp} - ${clip.originDeviceId}`
          : clip.originDeviceId;

        if (!query) {
          let score: number;
          if (tab === "all") {
            const pinnedCap = homeMode === "clipboard_first" ? 6 : 3;
            const unpinnedCap = homeMode === "clipboard_first" ? 8 : 6;
            if (clip.pinned) {
              score =
                pinnedSeen < pinnedCap
                  ? 700_000 - pinnedSeen * 1_000
                  : 320_000 - pinnedSeen * 10;
              pinnedSeen += 1;
            } else {
              score =
                unpinnedSeen < unpinnedCap
                  ? 600_000 - unpinnedSeen * 1_000
                  : 300_000 - unpinnedSeen * 10;
              unpinnedSeen += 1;
            }
          } else {
            score = 1_000_000 - idx;
          }
          results.push({
            id: clip.id,
            title: clip.previewText,
            subtitle,
            category: "clipboard",
            score,
            matchIndices: [],
            clip: { ...clip, isTextComplete: this.isClipTextComplete(clip) },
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
              clip: { ...clip, isTextComplete: this.isClipTextComplete(clip) },
            });
          }
        }
      }
    }

    results.sort((a, b) => b.score - a.score);
    const totalCount = results.length;
    const pageItems = results.slice(offset, offset + limit);

    return {
      items: pageItems,
      totalCount,
      indexedAppCount: MOCK_APPS.length,
      clipboardCount: this.clips.length,
      pinnedCount,
      hasMore: offset + pageItems.length < totalCount,
      commandCount,
      queryId: params.queryId,
      activeScope: null,
      pendingProviders: [],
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

  private startMockStreamTask(command: string, cwd: string): ExecutePaletteItemResponse {
    this.taskCounter += 1;
    const taskId = `task-${this.taskCounter}`;
    const detail: DetailView = {
      kind: "terminal_stream",
      taskId,
      command,
      cwd,
      stdout: "",
      stderr: "",
      running: true,
      exitCode: null,
      durationMs: null,
    };

    const chunks: Array<{ delay: number; stream: "stdout" | "stderr"; chunk: string; done: boolean; exitCode?: number }> =
      command.toLowerCase().includes("git status")
        ? [
            { delay: 40, stream: "stdout", chunk: "## main...origin/main\n", done: false },
            {
              delay: 90,
              stream: "stdout",
              chunk: " M src/components/CommandPalette.tsx\n M src/components/PaletteDetailPane.tsx\n",
              done: true,
              exitCode: 0,
            },
          ]
        : command.toLowerCase().includes("uname")
          ? [
              {
                delay: 40,
                stream: "stdout",
                chunk: "Darwin palex-studio 24.1.0 arm64\n",
                done: true,
                exitCode: 0,
              },
            ]
          : [
              { delay: 40, stream: "stdout", chunk: `$ ${command}\n`, done: false },
              {
                delay: 90,
                stream: "stdout",
                chunk: "Command completed in sandbox preview.\n",
                done: true,
                exitCode: 0,
              },
            ];

    const timers: number[] = [];
    for (const step of chunks) {
      const timerId = Number(
        setTimeout(() => {
          this.emitTaskStream({
            taskId,
            command,
            cwd,
            chunk: step.chunk,
            stream: step.stream,
            done: step.done,
            exitCode: step.done ? (step.exitCode ?? 0) : null,
            durationMs: step.done ? step.delay : null,
          });
          if (step.done) {
            this.activeTaskTimers.delete(taskId);
          }
        }, step.delay),
      );
      timers.push(timerId);
    }
    this.activeTaskTimers.set(taskId, timers);

    return {
      action: "stream_started",
      message: `Running ${command}`,
      keepOpen: true,
      taskId,
      detail,
    };
  }

  cancelStreamTask(params: CancelStreamTaskParams): CancelStreamTaskResponse {
    const timers = this.activeTaskTimers.get(params.taskId);
    if (!timers) {
      return { cancelled: false };
    }
    for (const timer of timers) {
      clearTimeout(timer);
    }
    this.activeTaskTimers.delete(params.taskId);
    this.emitTaskStream({
      taskId: params.taskId,
      command: "",
      cwd: null,
      chunk: "\n[terminated by user]\n",
      stream: "stderr",
      done: true,
      exitCode: 130,
      durationMs: 0,
    });
    return { cancelled: true };
  }

  async executePaletteItem(
    params: ExecutePaletteItemParams,
  ): Promise<ExecutePaletteItemResponse> {
    const ext = this.getExtensions();
    const payload = (params.payload ?? {}) as Record<string, unknown>;

    if (
      params.providerId === "builtin.shortcuts" ||
      params.providerId === "shortcuts" ||
      params.id.startsWith("shortcut:")
    ) {
      if (params.actionId === "copy" || params.mode === "copy_plain") {
        const text =
          typeof payload.triggerCopy === "string"
            ? payload.triggerCopy
            : typeof payload.trigger === "string"
              ? payload.trigger
              : "";
        await this.tryWriteBrowserClipboard(text);
        return { action: "copied_text", message: text };
      }
      if (params.actionId === "open_settings") {
        return { action: "open_settings", message: "extensions" };
      }
      if (typeof payload.replaceQuery === "string" && payload.replaceQuery.length > 0) {
        return {
          action: "replace_input",
          message: "",
          keepOpen: true,
          replaceQuery: payload.replaceQuery,
        };
      }
      return { action: "open_settings", message: "extensions" };
    }

    if (params.providerId === "file_search" || params.category === "file") {
      const path =
        typeof payload.path === "string"
          ? payload.path
          : MOCK_FILES.find((f) => f.id === params.id)?.path ?? params.id;
      if (params.actionId === "copy_path" || params.mode === "copy_plain") {
        await this.tryWriteBrowserClipboard(path);
        return { action: "copied_path", message: path };
      }
      if (params.actionId === "reveal") {
        return { action: "revealed_file", message: `Revealed ${path}` };
      }
      if (params.actionId === "send_to_device") {
        this.queueMockSendFiles([path]);
        return { action: "open_file_transfer", message: path, keepOpen: true };
      }
      if (params.actionId === "open_terminal") {
        return { action: "launched_terminal", message: `Opened terminal at ${path}` };
      }
      return { action: "opened_file", message: `Opened ${path}` };
    }

    if (params.providerId === "translator") {
      if (params.actionId === "open_settings") {
        return { action: "open_settings", message: "extensions" };
      }
      const text =
        typeof payload.translatedText === "string" ? payload.translatedText : params.id;
      await this.tryWriteBrowserClipboard(text);
      return { action: "copied_text", message: text };
    }

    if (params.providerId === "shell") {
      const cmd =
        typeof payload.command === "string"
          ? payload.command
          : params.id.startsWith("shell:run:")
            ? params.id.slice("shell:run:".length)
            : "";
      const cwd = typeof payload.cwd === "string" ? payload.cwd : "~/Workspace/palex";

      if (params.actionId === "replace_query" || params.id.startsWith("shell:hist:")) {
        if (params.actionId !== "run") {
          return {
            action: "replace_input",
            message: "Loaded command into prompt",
            keepOpen: true,
            replaceQuery: `${ext.shell.trigger} ${cmd}`,
          };
        }
      }
      if (params.actionId === "copy" || params.mode === "copy_plain") {
        await this.tryWriteBrowserClipboard(cmd);
        return { action: "copied_text", message: cmd };
      }
      if (params.actionId === "open_terminal") {
        return { action: "launched_terminal", message: `Launched external terminal: ${cmd}` };
      }
      const risk = classifyShellRisk(cmd);
      if (risk === "destructive" && ext.shell.confirmDestructive && !params.confirmed) {
        return {
          action: "needs_confirmation",
          message: "Confirmation required",
          keepOpen: true,
          needsConfirmation: {
            prompt:
              "Destructive shell command detected. Confirm before executing in your workspace.",
            commandPreview: cmd,
          },
        };
      }
      return this.startMockStreamTask(cmd, cwd);
    }

    if (params.providerId === "ssh") {
      const sshCmd = typeof payload.command === "string" ? payload.command : `ssh ${params.id}`;
      if (params.actionId === "copy" || params.mode === "copy_plain") {
        await this.tryWriteBrowserClipboard(sshCmd);
        return { action: "copied_text", message: sshCmd };
      }
      return { action: "launched_terminal", message: `Connecting via ${sshCmd}` };
    }

    if (params.providerId === "quicklinks") {
      const url = typeof payload.url === "string" ? payload.url : "";
      if (params.actionId === "copy" || params.mode === "copy_plain") {
        await this.tryWriteBrowserClipboard(url);
        return { action: "copied_text", message: url };
      }
      return { action: "opened_url", message: `Opened ${url}` };
    }

    if (params.providerId === "dev_utils") {
      const text = typeof payload.text === "string" ? payload.text : "";
      await this.tryWriteBrowserClipboard(text);
      return {
        action: params.actionId === "copy_concealed" ? "copied_concealed" : "copied_text",
        message:
          params.actionId === "copy_concealed"
            ? "Copied password (concealed, excluded from history)"
            : text,
      };
    }

    if (params.providerId === "system_actions") {
      const actionDef = MOCK_SYSTEM_ACTIONS.find((a) => a.id === params.id);
      if (actionDef?.risk === "destructive" && !params.confirmed) {
        return {
          action: "needs_confirmation",
          message: "Confirmation required",
          keepOpen: true,
          needsConfirmation: {
            prompt:
              actionDef.confirmPrompt ??
              `Confirm destructive action: ${actionDef.title}?`,
            commandPreview: actionDef.title,
          },
        };
      }
      if (params.id === "sys:copy_lan_ip") {
        await this.tryWriteBrowserClipboard("192.168.1.18");
        return { action: "copied_text", message: "192.168.1.18" };
      }
      return {
        action: "system_action",
        message: actionDef ? `Executed ${actionDef.title}` : "Executed system action",
      };
    }

    if (params.providerId === "smart_eval") {
      if (params.actionId === "copy_rgb" && typeof payload.rgb === "string") {
        await this.tryWriteBrowserClipboard(payload.rgb);
        return { action: "copied_calculator", message: payload.rgb };
      }
      const val =
        typeof payload.hex === "string"
          ? payload.hex
          : typeof payload.value === "string"
            ? payload.value
            : params.id;
      await this.tryWriteBrowserClipboard(val);
      return { action: "copied_calculator", message: val };
    }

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
      const copyPayload =
        this.fullTextBlobs.get(clip.id) ?? clip.inlineText ?? clip.previewText;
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
      if (app) {
        const prev = this.appUsageCounts.get(app.id);
        this.appUsageCounts.set(app.id, {
          count: (prev?.count ?? 0) + 1,
          lastUsedMs: Date.now(),
        });
        this.emitClipboardUpdated();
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
        case "cmd:send_files":
          return { action: "open_file_transfer", message: "send_files", keepOpen: true };
        case "cmd:check_updates":
          return { action: "check_updates", message: "general" };
        case "cmd:quit":
          return { action: "quit", message: "quit" };
        default:
          return { action: "command_executed", message: params.id };
      }
    }

    return { action: "noop", message: "" };
  }

  listExtensions(): ExtensionSummaryDto[] {
    const ext = this.getExtensions();
    const disabled = new Set(ext.disabledPlugins);
    const mac = isMacPlatform();

    return [
      {
        id: "file_search",
        name: "File Search",
        description: mac
          ? "Native macOS Spotlight (mdfind) file search with cancellation"
          : "Windows Everything 1.4/1.5 IPC file search with shallow fallback",
        version: "1.0.0",
        tier: "builtin",
        enabled: ext.fileSearch.enabled,
        triggers: [ext.fileSearch.trigger, "file"],
        health: ext.fileSearch.enabled ? "ready" : "disabled",
        healthMessage: mac ? "Spotlight (mdfind) ready" : "Everything IPC ready",
        permissions: ["filesystem.read"],
        settingsSchema: [],
      },
      {
        id: "smart_eval",
        name: "Smart Eval",
        description: "Arithmetic, currency conversion, unit conversion, timestamps, radix, and color swatches",
        version: "1.0.0",
        tier: "builtin",
        enabled: ext.smartEval.enabled,
        triggers: ["=", "$", "#"],
        health: ext.smartEval.enabled ? "ready" : "disabled",
        healthMessage: "36 currency rates cached",
        permissions: ["network.rates"],
        settingsSchema: [],
      },
      {
        id: "translator",
        name: "Translator",
        description: "Explicit-prefix translation via Free MyMemory, OpenAI-compatible, or DeepL",
        version: "1.0.0",
        tier: "builtin",
        enabled: ext.translator.enabled,
        triggers: [ext.translator.trigger, "fy"],
        health: ext.translator.enabled ? "ready" : "disabled",
        healthMessage: `Backend: ${ext.translator.backend}`,
        permissions: ["network.translate", "secrets.read"],
        settingsSchema: [],
      },
      {
        id: "shell",
        name: "Quick Shell & SSH",
        description: "On-submit command execution with destructive guard and ~/.ssh/config discovery",
        version: "1.0.0",
        tier: "builtin",
        enabled: ext.shell.enabled,
        triggers: [ext.shell.trigger, "$", "ssh"],
        health: ext.shell.enabled ? "ready" : "disabled",
        healthMessage: "OnSubmitOnly safe mode",
        permissions: ["process.spawn"],
        settingsSchema: [],
      },
      {
        id: "ext.snippets-vault",
        name: "Snippets Vault",
        description: "Search and expand team markdown snippets over lazy NDJSON JSON-RPC stdio",
        version: "0.4.2",
        tier: "external",
        enabled: !disabled.has("ext.snippets-vault"),
        triggers: ["snip"],
        health: disabled.has("ext.snippets-vault") ? "disabled" : "ready",
        healthMessage: disabled.has("ext.snippets-vault")
          ? "Disabled by user"
          : "Idle (0 MB RAM, lazy spawn)",
        permissions: ["filesystem.read", "clipboard.write"],
        settingsSchema: [
          {
            key: "vaultPath",
            label: "Snippets Directory",
            description: "Folder scanned lazily for .md snippet templates.",
            kind: "string",
            defaultValue: "~/Documents/Snippets",
            placeholder: "~/Documents/Snippets",
          },
          {
            key: "autoExpandVars",
            label: "Expand Date Variables",
            description: "Replace {{date}} placeholders automatically on paste.",
            kind: "boolean",
            defaultValue: true,
          },
          {
            key: "maxMatches",
            label: "Max Matches",
            description: "Maximum snippet results returned per query.",
            kind: "number",
            defaultValue: 15,
            min: 5,
            max: 50,
          },
        ],
      },
      {
        id: "ext.issue-tracker",
        name: "Issue Tracker Bridge",
        description: "Look up sprint issues and pull requests with zero idle background processes",
        version: "0.2.0",
        tier: "external",
        enabled: !disabled.has("ext.issue-tracker"),
        triggers: ["iss"],
        health: disabled.has("ext.issue-tracker")
          ? "disabled"
          : this.providerSecrets.has("ext.issue-tracker:apiToken")
            ? "ready"
            : "degraded",
        healthMessage: disabled.has("ext.issue-tracker")
          ? "Disabled by user"
          : this.providerSecrets.has("ext.issue-tracker:apiToken")
            ? "Ready (Keychain token configured)"
            : "Missing API token in Keychain",
        permissions: ["network.http", "secrets.read"],
        settingsSchema: [
          {
            key: "region",
            label: "Workspace Region",
            description: "API region for workspace queries.",
            kind: "select",
            defaultValue: "us",
            options: [
              { value: "us", label: "US Cloud" },
              { value: "eu", label: "EU Cloud" },
              { value: "self_hosted", label: "Self-Hosted" },
            ],
          },
          {
            key: "apiToken",
            label: "Workspace API Token",
            description: "Stored strictly in OS Keychain / Credential Manager.",
            kind: "secret",
            placeholder: "Enter workspace token...",
          },
        ],
      },
    ];
  }

  refreshExtensions(): ExtensionSummaryDto[] {
    return this.listExtensions();
  }

  saveProviderSecret(params: SaveProviderSecretParams): SaveProviderSecretResponse {
    const providerId = params.providerId.trim();
    const key = params.key.trim();
    const value = params.value.trim();
    if (!providerId || !key || !value) {
      throw new Error("provider secret fields must not be empty");
    }
    if (/[\x00-\x1f\x7f]/.test(value)) {
      throw new Error("provider secret must not contain control characters");
    }
    this.providerSecrets.set(`${providerId}:${key}`, value);
    this.settings = {
      ...this.settings,
      extensions: this.getExtensions(),
    };
    this.emitSettingsUpdated();
    return { saved: true };
  }

  clearProviderSecret(params: ClearProviderSecretParams): ClearProviderSecretResponse {
    const providerId = params.providerId.trim();
    const key = params.key.trim();
    this.providerSecrets.delete(`${providerId}:${key}`);
    this.settings = {
      ...this.settings,
      extensions: this.getExtensions(),
    };
    this.emitSettingsUpdated();
    return { saved: false };
  }

  testFileSearchBackend(): FileSearchTestDto {
    const ext = this.getExtensions();
    const mac = isMacPlatform();
    if (!ext.fileSearch.enabled) {
      return {
        ok: false,
        backendName: mac ? "macOS Spotlight" : "Windows Everything IPC",
        version: null,
        message: "File search provider is currently disabled.",
        latencyMs: null,
      };
    }
    if (mac) {
      return {
        ok: true,
        backendName: "macOS Spotlight (mdfind)",
        version: "Spotlight",
        message: "Spotlight index responded cleanly in 11 ms.",
        latencyMs: 11,
      };
    }
    const inst = ext.fileSearch.everythingInstance || "1.5a";
    return {
      ok: true,
      backendName: "Everything IPC",
      version: `v1.5 pipe (${inst})`,
      message: `Connected to Everything IPC instance "${inst}" in 4 ms.`,
      latencyMs: 4,
    };
  }

  refreshCurrencyRates(): CurrencyRatesRefreshDto {
    return {
      ok: true,
      source: "open.er-api.com",
      currencyCount: Object.keys(BASELINE_USD_RATES).length - 1,
      updatedAtMs: Date.now(),
      message: "Refreshed 12 reference currencies (12h local SQLite TTL).",
    };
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
    this.fullTextBlobs.delete(params.id);
    const deleted = this.clips.length < before;
    if (deleted) {
      this.emitClipboardUpdated();
    }
    return { deleted };
  }

  clearUnpinnedClips(): ClearUnpinnedClipsResponse {
    const before = this.clips.length;
    const removedIds = this.clips.filter((c) => !c.pinned).map((c) => c.id);
    this.clips = this.clips.filter((c) => c.pinned);
    for (const id of removedIds) {
      this.fullTextBlobs.delete(id);
    }
    const removedCount = before - this.clips.length;
    if (removedCount > 0) {
      this.emitClipboardUpdated();
    }
    return { removedCount };
  }

  private findClipById(rawOrPrefixedId: string): ClipboardEntryDto | undefined {
    const stripped = rawOrPrefixedId.startsWith("clip:")
      ? rawOrPrefixedId.slice(5)
      : rawOrPrefixedId;
    return this.clips.find(
      (c) =>
        c.id === rawOrPrefixedId ||
        c.id === stripped ||
        c.id === `clip:${stripped}`,
    );
  }

  private getFullTextBlobFor(clip: ClipboardEntryDto): string | undefined {
    const stripped = clip.id.startsWith("clip:") ? clip.id.slice(5) : clip.id;
    return (
      this.fullTextBlobs.get(clip.id) ??
      this.fullTextBlobs.get(stripped) ??
      this.fullTextBlobs.get(`clip:${stripped}`)
    );
  }

  private isClipTextComplete(clip: ClipboardEntryDto): boolean {
    if (clip.kind !== "text") {
      return true;
    }
    const blob = this.getFullTextBlobFor(clip);
    if (typeof blob === "string") {
      return utf8ByteLength(blob) === clip.byteSize;
    }
    if (clip.blobPath) {
      return false;
    }
    if (typeof clip.inlineText !== "string") {
      return false;
    }
    return utf8ByteLength(clip.inlineText) === clip.byteSize;
  }

  previewMergedClips(params: MergeClipsParams): MergeClipsPreviewDto {
    const separator = params.separator ?? "\n";
    if (!params.ids || params.ids.length === 0) {
      return {
        entries: [],
        separator,
        mergedText: "",
        totalBytes: 0,
        totalChars: 0,
        complete: true,
        issues: [],
      };
    }

    const entries: MergedClipEntrySummaryDto[] = [];
    const issues: MergeClipIssueDto[] = [];
    const resolvedParts: string[] = [];

    for (const reqId of params.ids) {
      const clip = this.findClipById(reqId);
      if (!clip) {
        issues.push({
          id: reqId,
          previewText: null,
          kind: "not_found",
          storedBytes: null,
          expectedBytes: null,
          sourceApp: null,
          message: `Clipboard item "${reqId}" was not found in local history.`,
        });
        continue;
      }

      if (clip.kind !== "text") {
        issues.push({
          id: clip.id,
          previewText: clip.previewText,
          kind: "unsupported_kind",
          storedBytes: null,
          expectedBytes: clip.byteSize,
          sourceApp: clip.sourceApp ?? null,
          message: `Entry "${clip.previewText}" is not a plain text item and cannot be merged.`,
        });
        entries.push({
          id: clip.id,
          previewText: clip.previewText,
          byteSize: clip.byteSize,
          complete: false,
          sourceApp: clip.sourceApp ?? null,
        });
        continue;
      }

      if (isSourceAppDenied(clip.sourceApp, this.settings.denylistApps)) {
        issues.push({
          id: clip.id,
          previewText: clip.previewText,
          kind: "privacy_blocked",
          storedBytes: null,
          expectedBytes: clip.byteSize,
          sourceApp: clip.sourceApp ?? null,
          message: `Entry from "${clip.sourceApp}" is blocked by the active privacy exclusion list.`,
        });
        entries.push({
          id: clip.id,
          previewText: clip.previewText,
          byteSize: clip.byteSize,
          complete: false,
          sourceApp: clip.sourceApp ?? null,
        });
        continue;
      }

      const fullBlob = this.getFullTextBlobFor(clip);
      if (clip.blobPath || typeof fullBlob === "string") {
        if (typeof fullBlob !== "string") {
          const inlineLen =
            typeof clip.inlineText === "string" ? utf8ByteLength(clip.inlineText) : 0;
          issues.push({
            id: clip.id,
            previewText: clip.previewText,
            kind: "missing_blob",
            storedBytes: inlineLen,
            expectedBytes: clip.byteSize,
            sourceApp: clip.sourceApp ?? null,
            message: `Full local text file for "${clip.previewText}" is missing or unreadable (${clip.byteSize} bytes expected).`,
          });
          entries.push({
            id: clip.id,
            previewText: clip.previewText,
            byteSize: clip.byteSize,
            complete: false,
            sourceApp: clip.sourceApp ?? null,
          });
          continue;
        }
        const blobBytes = utf8ByteLength(fullBlob);
        if (blobBytes !== clip.byteSize) {
          issues.push({
            id: clip.id,
            previewText: clip.previewText,
            kind: "integrity_mismatch",
            storedBytes: blobBytes,
            expectedBytes: clip.byteSize,
            sourceApp: clip.sourceApp ?? null,
            message: `Full local text for "${clip.previewText}" failed byte-length verification (${blobBytes} stored vs ${clip.byteSize} expected).`,
          });
          entries.push({
            id: clip.id,
            previewText: clip.previewText,
            byteSize: clip.byteSize,
            complete: false,
            sourceApp: clip.sourceApp ?? null,
          });
          continue;
        }
        entries.push({
          id: clip.id,
          previewText: clip.previewText,
          byteSize: clip.byteSize,
          complete: true,
          sourceApp: clip.sourceApp ?? null,
        });
        resolvedParts.push(fullBlob);
        continue;
      }

      if (typeof clip.inlineText !== "string") {
        issues.push({
          id: clip.id,
          previewText: clip.previewText,
          kind: "truncated_legacy",
          storedBytes: 0,
          expectedBytes: clip.byteSize,
          sourceApp: clip.sourceApp ?? null,
          message: `Entry "${clip.previewText}" has no complete local text payload (${clip.byteSize} bytes expected).`,
        });
        entries.push({
          id: clip.id,
          previewText: clip.previewText,
          byteSize: clip.byteSize,
          complete: false,
          sourceApp: clip.sourceApp ?? null,
        });
        continue;
      }

      const inlineBytes = utf8ByteLength(clip.inlineText);
      if (inlineBytes < clip.byteSize) {
        issues.push({
          id: clip.id,
          previewText: clip.previewText,
          kind: "truncated_legacy",
          storedBytes: inlineBytes,
          expectedBytes: clip.byteSize,
          sourceApp: clip.sourceApp ?? null,
          message: `Entry "${clip.previewText}" is truncated (${inlineBytes} of ${clip.byteSize} bytes stored locally without full text blob).`,
        });
        entries.push({
          id: clip.id,
          previewText: clip.previewText,
          byteSize: clip.byteSize,
          complete: false,
          sourceApp: clip.sourceApp ?? null,
        });
        continue;
      }

      if (inlineBytes !== clip.byteSize) {
        issues.push({
          id: clip.id,
          previewText: clip.previewText,
          kind: "integrity_mismatch",
          storedBytes: inlineBytes,
          expectedBytes: clip.byteSize,
          sourceApp: clip.sourceApp ?? null,
          message: `Entry "${clip.previewText}" failed byte-length verification.`,
        });
        entries.push({
          id: clip.id,
          previewText: clip.previewText,
          byteSize: clip.byteSize,
          complete: false,
          sourceApp: clip.sourceApp ?? null,
        });
        continue;
      }

      entries.push({
        id: clip.id,
        previewText: clip.previewText,
        byteSize: clip.byteSize,
        complete: true,
        sourceApp: clip.sourceApp ?? null,
      });
      resolvedParts.push(clip.inlineText);
    }

    const mergedText = resolvedParts.join(separator);
    const totalBytes = utf8ByteLength(mergedText);
    const totalChars = Array.from(mergedText).length;

    return {
      entries,
      separator,
      mergedText,
      totalBytes,
      totalChars,
      complete: issues.length === 0,
      issues,
    };
  }

  async copyMergedClips(params: MergeClipsParams): Promise<CopyMergedClipsResponse> {
    if (!params.ids || params.ids.length === 0) {
      throw new Error("at least one text clipboard item must be selected to merge");
    }
    const plan = this.previewMergedClips(params);
    if (!plan.complete) {
      const firstIssue = plan.issues[0];
      throw new Error(
        firstIssue?.message ?? "selected clipboard entries are incomplete and cannot be merged",
      );
    }
    await this.tryWriteBrowserClipboard(plan.mergedText);
    return {
      itemCount: plan.entries.length,
      byteSize: plan.totalBytes,
      charCount: plan.totalChars,
      sha256: mockSha256Hex(plan.mergedText),
    };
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
    const nextAutoReplaceMode: AutoReplaceClipboardMode = isAutoReplaceClipboardMode(
      params.settings.autoReplaceMode,
    )
      ? params.settings.autoReplaceMode
      : params.settings.autoCopyRemoteText
        ? "text_only"
        : "off";
    const normalizedExt = normalizeExtensionsSettings(
      params.settings.extensions ?? this.settings.extensions,
      {
        hasOpenaiKey: this.providerSecrets.has("translator:openai_api_key"),
        hasDeeplKey: this.providerSecrets.has("translator:deepl_api_key"),
      },
    );
    this.settings = {
      ...params.settings,
      homeScreenMode: isHomeScreenMode(params.settings.homeScreenMode)
        ? params.settings.homeScreenMode
        : "frequent_first",
      autoClearSearch: isAutoClearSearchMode(params.settings.autoClearSearch)
        ? params.settings.autoClearSearch
        : "immediately",
      idleMemoryReclaim: isIdleMemoryReclaimMode(params.settings.idleMemoryReclaim)
        ? params.settings.idleMemoryReclaim
        : "after_15m",
      syncMode: nextMode,
      maxClipboardItems: Math.max(50, Math.min(5000, Math.round(params.settings.maxClipboardItems))),
      clipboardRetentionDays: Math.max(
        1,
        Math.min(365, Math.round(params.settings.clipboardRetentionDays)),
      ),
      denylistApps: cleanedDenylist,
      autoCheckUpdates: Boolean(params.settings.autoCheckUpdates),
      relayUrl: params.settings.relayUrl.trim(),
      deviceId: cleanedDeviceId,
      autoReplaceMode: nextAutoReplaceMode,
      autoCopyRemoteText: nextAutoReplaceMode !== "off",
      autoReplaceMaxImageMb: clampAutoReplaceMaxImageMb(params.settings.autoReplaceMaxImageMb),
      autoReplaceCatchup: Boolean(params.settings.autoReplaceCatchup),
      hasSyncToken: this.syncToken !== null,
      lanPort: clampLanPort(params.settings.lanPort),
      lanDiscoveryEnabled: Boolean(params.settings.lanDiscoveryEnabled),
      lanPeers: cleanedLanPeers,
      hasLanSecret: this.lanSecret !== null,
      fileTransfer: normalizeFileTransferSettings(
        params.settings.fileTransfer ?? this.settings.fileTransfer,
      ),
      extensions: normalizedExt,
    };
    persistSettings(this.settings);
    this.emitSettingsUpdated();
    this.reconcileMockSync();
    return this.cloneSettings();
  }

  getSyncStatus(): SyncStatusDto {
    return this.cloneSyncStatus();
  }

  setAutoReplacePaused(paused: boolean): SyncStatusDto {
    this.autoReplacePaused = Boolean(paused);
    this.syncStatus = {
      ...this.syncStatus,
      autoReplacePaused: this.autoReplacePaused,
    };
    this.emitSyncStatus();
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

  async pickFilesToSend(): Promise<string[]> {
    return ["~/Documents/Finance/quarterly-report-2026.pdf"];
  }

  takePendingSendFiles(): string[] {
    const drained = [...this.pendingSendFiles];
    this.pendingSendFiles = [];
    return drained;
  }

  listFileTransfers(): FileTransferDto[] {
    return this.transfers.map((item) => ({
      ...item,
      files: item.files.map((f) => ({ ...f })),
    }));
  }

  clearFinishedTransfers(): FileTransferDto[] {
    this.transfers = this.transfers.filter(
      (t) => t.status !== "completed" && t.status !== "failed" && t.status !== "cancelled",
    );
    return this.listFileTransfers();
  }

  async sendFiles(paths: string[], targetDeviceId?: string | null): Promise<FileTransferDto> {
    const cleaned = paths.map((p) => p.trim()).filter(Boolean);
    if (cleaned.length === 0) {
      throw new Error("No readable files were selected.");
    }
    const now = Date.now();
    const tid = `xfer-mock-${now}-${Math.floor(Math.random() * 1000)}`;
    const channel = this.settings.syncMode === "lan_p2p" ? "lan_p2p" : "relay";
    const peerId =
      targetDeviceId?.trim() ||
      this.syncStatus.peers.find((p) => p.connected)?.deviceId ||
      (channel === "relay" ? "relay" : "macbook-air-m3");
    const files = cleaned.map((rawPath, idx) => {
      const parts = rawPath.replace(/[\\/]+$/, "").split(/[\\/]/);
      const name = parts[parts.length - 1] || `file-${idx + 1}`;
      const size = 2_450_000 + idx * 640_000;
      return {
        fileIndex: idx,
        fileName: name,
        byteSize: size,
        transferredBytes: Math.round(size * 0.45),
        sha256: "",
        mime: "application/octet-stream",
        localPath: rawPath,
        status: "transferring" as const,
      };
    });
    const totalBytes = files.reduce((acc, f) => acc + f.byteSize, 0);
    const dto: FileTransferDto = {
      transferId: tid,
      direction: "send",
      channel,
      sourceMode: "explicit_send",
      peerDeviceId: peerId,
      status: "transferring",
      files,
      totalBytes,
      transferredBytes: Math.round(totalBytes * 0.45),
      speedBytesPerSec: 38_400_000,
      createdAtMs: now,
      updatedAtMs: now,
      skippedDirectories: 0,
    };
    this.transfers = [dto, ...this.transfers];
    this.emitTransferUpdated(dto);

    const timer = Number(
      setTimeout(() => {
        const target = this.transfers.find((t) => t.transferId === tid);
        if (!target || target.status === "cancelled") return;
        target.status = "completed";
        target.transferredBytes = target.totalBytes;
        target.speedBytesPerSec = 0;
        target.updatedAtMs = Date.now();
        target.files = target.files.map((f) => ({
          ...f,
          status: "completed",
          transferredBytes: f.byteSize,
          sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        }));
        this.emitTransferUpdated(target);
      }, 320),
    );
    this.activeUpdateTimers.push(timer);
    return { ...dto, files: dto.files.map((f) => ({ ...f })) };
  }

  async pullTransferFile(transferId: string): Promise<FileTransferDto> {
    const record = this.transfers.find((t) => t.transferId === transferId);
    if (!record) {
      throw new Error(`transfer '${transferId}' not found`);
    }
    record.status = "completed";
    record.transferredBytes = record.totalBytes;
    record.speedBytesPerSec = 0;
    record.updatedAtMs = Date.now();
    record.files = record.files.map((f) => ({
      ...f,
      status: "completed",
      transferredBytes: f.byteSize,
      localPath: f.localPath || `~/Downloads/Palex/${f.fileName}`,
    }));
    this.emitTransferUpdated(record);
    return { ...record, files: record.files.map((f) => ({ ...f })) };
  }

  async cancelFileTransfer(transferId: string): Promise<FileTransferDto> {
    const record = this.transfers.find((t) => t.transferId === transferId);
    if (!record) {
      throw new Error(`transfer '${transferId}' not found`);
    }
    record.status = "cancelled";
    record.speedBytesPerSec = 0;
    record.error = "Cancelled by user.";
    record.updatedAtMs = Date.now();
    record.files = record.files.map((f) =>
      f.status === "completed" ? f : { ...f, status: "cancelled" },
    );
    this.emitTransferUpdated(record);
    return { ...record, files: record.files.map((f) => ({ ...f })) };
  }

  copyTransferFilesToClipboard(transferId: string): number {
    const record = this.transfers.find((t) => t.transferId === transferId);
    if (!record) {
      throw new Error("No local files available to copy for this transfer.");
    }
    return record.files.length;
  }

  openTransferFile(_transferId: string, _fileIndex?: number | null): void {}

  revealTransferFile(_transferId: string, _fileIndex?: number | null): void {}

  openTransferReceiveDir(): string {
    return this.settings.fileTransfer?.receiveDir || "~/Downloads/Palex";
  }

  getUpdateStatus(): UpdateStatusDto {
    return { ...this.updateStatus };
  }

  async checkForUpdates(): Promise<UpdateStatusDto> {
    this.updateStatus = {
      ...this.updateStatus,
      phase: "checking",
      message: null,
    };
    this.emitUpdateStatus();
    this.updateStatus = createAvailableUpdateStatus(Date.now());
    this.emitUpdateStatus();
    return { ...this.updateStatus };
  }

  async installUpdate(): Promise<UpdateStatusDto> {
    const base =
      this.updateStatus.phase === "available"
        ? { ...this.updateStatus }
        : createAvailableUpdateStatus(Date.now());
    const total = base.assetSize ?? 5_000_000;
    const wait = (ms: number) =>
      new Promise<void>((resolve) => {
        const timer = Number(
          setTimeout(() => {
            resolve();
          }, ms),
        );
        this.activeUpdateTimers.push(timer);
      });

    this.updateStatus = {
      ...base,
      phase: "downloading",
      downloadedBytes: Math.round(total * 0.42),
      totalBytes: total,
      message: null,
    };
    this.emitUpdateStatus();
    await wait(90);

    this.updateStatus = {
      ...base,
      phase: "downloading",
      downloadedBytes: Math.round(total * 0.94),
      totalBytes: total,
      message: null,
    };
    this.emitUpdateStatus();
    await wait(90);

    this.updateStatus = {
      ...base,
      phase: "verifying",
      downloadedBytes: total,
      totalBytes: total,
      message: null,
    };
    this.emitUpdateStatus();
    await wait(80);

    this.updateStatus = {
      ...base,
      phase: "installing",
      downloadedBytes: total,
      totalBytes: total,
      message: null,
    };
    this.emitUpdateStatus();
    return { ...this.updateStatus };
  }

  cancelUpdateDownload(): boolean {
    if (this.updateStatus.phase !== "downloading") {
      return false;
    }
    for (const timer of this.activeUpdateTimers.splice(0)) {
      clearTimeout(timer);
    }
    this.updateStatus = {
      ...this.updateStatus,
      phase: "available",
      downloadedBytes: 0,
      message: null,
    };
    this.emitUpdateStatus();
    return true;
  }

  takeUpdateApplyResult(): null {
    return null;
  }

  openReleasePage(): void {
    const url = this.updateStatus.releaseUrl || MOCK_RELEASE_URL;
    if (typeof window !== "undefined" && typeof window.open === "function") {
      try {
        window.open(url, "_blank", "noopener,noreferrer");
      } catch {
        // Ignore popup restrictions in headless preview tests.
      }
    }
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
