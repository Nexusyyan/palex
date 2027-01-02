import type {
  ExtensionsSettings,
  FileTransferSettings,
  LocaleCode,
  QuicklinkConfig,
  TranslatorBackend,
} from "../types/ipc";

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
    receiveDir:
      typeof raw.receiveDir === "string" ? raw.receiveDir.trim() : defaults.receiveDir,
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

export function detectInitialLocale(): LocaleCode {
  if (typeof navigator !== "undefined" && typeof navigator.language === "string") {
    if (navigator.language.toLowerCase().startsWith("zh")) {
      return "zh-CN";
    }
  }
  return "en";
}
