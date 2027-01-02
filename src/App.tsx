import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { CommandPalette } from "./components/CommandPalette";
import { CheckIcon } from "./components/Icons";
import { SettingsView } from "./components/SettingsView";
import { TrayPopup } from "./components/TrayPopup";
import { I18nProvider, translate } from "./lib/i18n";
import {
  cancelUpdateDownload,
  checkForUpdates,
  closeCurrentWindow,
  getSettings,
  getSyncStatus,
  getUpdateStatus,
  installUpdate,
  isTauriRuntime,
  openReleasePage,
  openSettingsWindow,
  setAutoReplacePaused,
  subscribeSettingsSection,
  subscribeSettingsUpdated,
  subscribeSyncStatus,
  subscribeUpdateStatus,
  takeUpdateApplyResult,
  updateSettings,
} from "./lib/ipc";
import {
  createDefaultExtensionsSettings,
  createDefaultFileTransferSettings,
  DEFAULT_DENYLIST_APPS,
  detectInitialLocale,
} from "./lib/settingsDefaults";
import {
  applyDocumentLocale,
  applyDocumentTheme,
  resolveTheme,
  subscribeSystemThemeChange,
} from "./lib/theme";
import type {
  AppSettings,
  LocaleCode,
  ResolvedTheme,
  SettingsSectionId,
  SyncStatusDto,
  ThemeMode,
  UpdateStatusDto,
} from "./types/ipc";

export type AppViewMode = "palette" | "settings" | "tray";

const VALID_SETTINGS_SECTIONS: readonly SettingsSectionId[] = [
  "general",
  "clipboard",
  "privacy",
  "sync",
  "extensions",
  "appearance",
];

function isValidSection(raw: string | null): raw is SettingsSectionId {
  return raw !== null && (VALID_SETTINGS_SECTIONS as readonly string[]).includes(raw);
}

function resolveInitialView(): AppViewMode {
  if (typeof window === "undefined") return "palette";
  const params = new URLSearchParams(window.location.search);
  const queryView = params.get("view");
  const hash = window.location.hash.replace(/^#\/?/, "").toLowerCase();
  if (queryView === "tray" || hash === "tray") {
    return "tray";
  }
  if (queryView === "settings" || hash === "settings") {
    return "settings";
  }
  return "palette";
}

function resolveInitialSettingsSection(): SettingsSectionId {
  if (typeof window !== "undefined") {
    const querySection = new URLSearchParams(window.location.search).get("section");
    if (isValidSection(querySection)) {
      return querySection;
    }
  }
  return "general";
}

function resolveInitialThemeHint(): ThemeMode {
  if (typeof window !== "undefined") {
    const queryTheme = new URLSearchParams(window.location.search).get("theme");
    if (queryTheme === "light" || queryTheme === "dark" || queryTheme === "system") {
      return queryTheme;
    }
  }
  return "light";
}

function resolveInitialLocaleHint(): LocaleCode {
  if (typeof window !== "undefined") {
    const queryLocale = new URLSearchParams(window.location.search).get("locale");
    if (queryLocale === "en" || queryLocale === "zh-CN") {
      return queryLocale;
    }
  }
  return detectInitialLocale();
}

function createFallbackSettings(): AppSettings {
  return {
    theme: resolveInitialThemeHint(),
    locale: resolveInitialLocaleHint(),
    hotkey: "Alt+Space",
    homeScreenMode: "frequent_first",
    autoClearSearch: "immediately",
    idleMemoryReclaim: "after_15m",
    maxClipboardItems: 500,
    clipboardRetentionDays: 30,
    denylistApps: [...DEFAULT_DENYLIST_APPS],
    launchAtLogin: false,
    autoCheckUpdates: true,
    syncEnabled: false,
    syncMode: "relay",
    relayUrl: "",
    deviceId: "mac-local",
    autoCopyRemoteText: true,
    autoReplaceMode: "text_and_images",
    autoReplaceMaxImageMb: 4,
    autoReplaceCatchup: false,
    hasSyncToken: false,
    lanPort: 48787,
    lanDiscoveryEnabled: true,
    lanPeers: [],
    hasLanSecret: false,
    fileTransfer: createDefaultFileTransferSettings(),
    extensions: createDefaultExtensionsSettings(),
  };
}

const DEFAULT_SYNC_STATUS: SyncStatusDto = {
  mode: "relay",
  state: "disabled",
  latestSeq: 0,
  latencyMs: null,
  pendingCount: 0,
  connectedPeers: 0,
  listenPort: null,
  peers: [],
  message: null,
  autoReplacePaused: false,
};

const DEFAULT_UPDATE_STATUS: UpdateStatusDto = {
  phase: "idle",
  currentVersion: "0.2.0",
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

function formatIpcError(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message.trim();
  }
  if (typeof err === "string" && err.trim().length > 0) {
    return err.trim();
  }
  if (
    err &&
    typeof err === "object" &&
    "message" in err &&
    typeof (err as { message?: unknown }).message === "string" &&
    (err as { message: string }).message.trim().length > 0
  ) {
    return (err as { message: string }).message.trim();
  }
  return fallback;
}

export function App({ initialView }: { initialView?: AppViewMode }) {
  const [view, setView] = useState<AppViewMode>(
    () => initialView ?? resolveInitialView(),
  );
  const [settingsSection, setSettingsSection] = useState<SettingsSectionId>(
    resolveInitialSettingsSection,
  );
  const [settings, setSettings] = useState<AppSettings>(createFallbackSettings);
  const [syncStatus, setSyncStatus] = useState<SyncStatusDto>(DEFAULT_SYNC_STATUS);
  const [updateStatus, setUpdateStatus] = useState<UpdateStatusDto>(DEFAULT_UPDATE_STATUS);
  const [resolvedTheme, setResolvedTheme] = useState<ResolvedTheme>(() =>
    resolveTheme(resolveInitialThemeHint()),
  );
  const [toast, setToast] = useState<string | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  const notify = useCallback((message: string) => {
    setToast(message);
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, 2400);
  }, []);

  const refreshSyncStatus = useCallback(() => {
    void getSyncStatus()
      .then((loadedSync) => {
        if (loadedSync) {
          setSyncStatus(loadedSync);
        }
      })
      .catch(() => {
        // Keep current sync status if backend is unavailable.
      });
  }, []);

  const refreshSettingsAndSync = useCallback(async () => {
    try {
      const [loadedSettings, loadedSync, loadedUpdate] = await Promise.all([
        getSettings(),
        getSyncStatus(),
        getUpdateStatus().catch(() => null),
      ]);
      setSettings(loadedSettings);
      if (loadedSync) {
        setSyncStatus(loadedSync);
      }
      if (loadedUpdate) {
        setUpdateStatus(loadedUpdate);
      }
    } catch {
      // Keep current state if backend is unavailable.
    }
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    let active = true;
    void getSettings()
      .then((loaded) => {
        if (!active || !loaded) return;
        setSettings(loaded);
      })
      .catch(() => {
        // Keep fallback settings if backend is unavailable.
      });

    void getSyncStatus()
      .then((status) => {
        if (!active || !status) return;
        setSyncStatus(status);
      })
      .catch(() => {
        // Keep default disabled status if backend is unavailable.
      });

    void getUpdateStatus()
      .then((status) => {
        if (!active || !status) return;
        setUpdateStatus(status);
      })
      .catch(() => {
        // Keep default idle status if backend is unavailable.
      });

    void takeUpdateApplyResult()
      .then((applyRes) => {
        if (!active || !applyRes) return;
        const msg = applyRes.success
          ? translate(settings.locale, "toast.updateAppliedSuccess", {
              version: applyRes.toVersion,
            })
          : translate(settings.locale, "toast.updateAppliedFailed", {
              version: applyRes.toVersion,
              error: applyRes.error || translate(settings.locale, "toast.updateError"),
            });
        notify(msg);
      })
      .catch(() => {
        // Ignore if unavailable in older mock harnesses.
      });

    let unlistenSettings: (() => void) | null = null;
    void subscribeSettingsUpdated((next) => {
      if (active) {
        setSettings(next);
      }
    }).then((fn) => {
      if (active) {
        unlistenSettings = fn;
      } else {
        fn();
      }
    });

    let unlistenSync: (() => void) | null = null;
    void subscribeSyncStatus((next) => {
      if (active) {
        setSyncStatus(next);
      }
    }).then((fn) => {
      if (active) {
        unlistenSync = fn;
      } else {
        fn();
      }
    });

    let unlistenSection: (() => void) | null = null;
    void subscribeSettingsSection((targetSection) => {
      if (active && isValidSection(targetSection)) {
        setSettingsSection(targetSection);
      }
    }).then((fn) => {
      if (active) {
        unlistenSection = fn;
      } else {
        fn();
      }
    });

    let unlistenUpdate: (() => void) | null = null;
    void subscribeUpdateStatus((next) => {
      if (active) {
        setUpdateStatus(next);
      }
    }).then((fn) => {
      if (active) {
        unlistenUpdate = fn;
      } else {
        fn();
      }
    });

    return () => {
      active = false;
      if (unlistenSettings) unlistenSettings();
      if (unlistenSync) unlistenSync();
      if (unlistenSection) unlistenSection();
      if (unlistenUpdate) unlistenUpdate();
    };
  }, []);

  useLayoutEffect(() => {
    const resolved = applyDocumentTheme(settings.theme);
    setResolvedTheme(resolved);
    if (settings.theme !== "system") return;
    return subscribeSystemThemeChange((nextResolved) => {
      applyDocumentTheme("system");
      setResolvedTheme(nextResolved);
    });
  }, [settings.theme]);

  useEffect(() => {
    applyDocumentLocale(settings.locale);
  }, [settings.locale]);

  useLayoutEffect(() => {
    if (typeof document !== "undefined") {
      const tauri = isTauriRuntime();
      document.documentElement.classList.toggle("palex-runtime-tauri", tauri);
      document.documentElement.dataset.runtime = tauri ? "tauri" : "web";
      document.documentElement.dataset.view = view;
    }
  }, [view]);

  const handleUpdateSettings = useCallback(
    async (next: AppSettings, toastMessage?: string) => {
      setSettings(next);
      const saved = await updateSettings({ settings: next });
      setSettings(saved);
      if (toastMessage) {
        notify(toastMessage);
      }
    },
    [notify],
  );

  const handleToggleTheme = useCallback(() => {
    const nextTheme: ResolvedTheme = resolvedTheme === "dark" ? "light" : "dark";
    const msg = translate(
      settings.locale,
      nextTheme === "dark" ? "toast.themeSwitchedDark" : "toast.themeSwitchedLight",
    );
    void handleUpdateSettings({ ...settings, theme: nextTheme }, msg);
  }, [handleUpdateSettings, resolvedTheme, settings]);

  const syncBrowserUrlView = useCallback(
    (nextView: AppViewMode, section?: SettingsSectionId) => {
      if (typeof window === "undefined" || isTauriRuntime()) return;
      try {
        const url = new URL(window.location.href);
        if (nextView === "settings") {
          url.searchParams.set("view", "settings");
          if (section) {
            url.searchParams.set("section", section);
          }
        } else {
          url.searchParams.delete("view");
          url.searchParams.delete("section");
        }
        window.history.replaceState(null, "", url.toString());
      } catch {
        // Ignore history restrictions in non-standard test origins.
      }
    },
    [],
  );

  const handleOpenSettings = useCallback(
    (section?: SettingsSectionId) => {
      if (isTauriRuntime()) {
        void openSettingsWindow(section);
      } else {
        if (section) {
          setSettingsSection(section);
        }
        setView("settings");
        syncBrowserUrlView("settings", section);
      }
    },
    [syncBrowserUrlView],
  );

  const handleSectionChange = useCallback(
    (next: SettingsSectionId) => {
      setSettingsSection(next);
      syncBrowserUrlView("settings", next);
    },
    [syncBrowserUrlView],
  );

  const handleBackToPalette = useCallback(() => {
    if (isTauriRuntime()) {
      void closeCurrentWindow();
      return;
    }
    setView("palette");
    syncBrowserUrlView("palette");
  }, [syncBrowserUrlView]);

  const handleCheckForUpdates = useCallback(async () => {
    try {
      const next = await checkForUpdates();
      setUpdateStatus(next);
      if (next.phase === "available" && next.latestVersion) {
        notify(
          translate(settings.locale, "toast.updateAvailable", {
            version: next.latestVersion,
          }),
        );
      } else if (next.phase === "up_to_date") {
        notify(
          next.noReleaseYet
            ? translate(settings.locale, "toast.updateNoReleaseYet")
            : translate(settings.locale, "toast.updateUpToDate", {
                version: next.currentVersion,
              }),
        );
      } else if (next.phase === "error") {
        notify(next.message || translate(settings.locale, "toast.updateError"));
      }
    } catch (err) {
      const detail = formatIpcError(err, translate(settings.locale, "toast.updateError"));
      setUpdateStatus((prev) => ({
        ...prev,
        phase: "error",
        message: detail,
      }));
      notify(detail);
    }
  }, [notify, settings.locale]);

  const handleInstallUpdate = useCallback(async () => {
    try {
      const next = await installUpdate();
      if (next && typeof next === "object") {
        setUpdateStatus(next);
        if (next.phase === "installing") {
          notify(
            translate(settings.locale, "toast.updateInstalling", {
              version: next.latestVersion || next.currentVersion,
            }),
          );
        } else if (next.phase === "error") {
          notify(next.message || translate(settings.locale, "toast.updateError"));
        }
      }
    } catch (err) {
      const detail = formatIpcError(err, translate(settings.locale, "toast.updateError"));
      setUpdateStatus((prev) => ({
        ...prev,
        phase: "error",
        message: detail,
      }));
      notify(detail);
    }
  }, [notify, settings.locale]);

  const handleCancelUpdateDownload = useCallback(async () => {
    try {
      const cancelled = await cancelUpdateDownload();
      if (cancelled) {
        setUpdateStatus((prev) => ({
          ...prev,
          phase: prev.latestVersion ? "available" : "idle",
          downloadedBytes: 0,
          message: null,
        }));
        notify(translate(settings.locale, "toast.updateDownloadCancelled"));
      }
    } catch {
      // Ignore cancellation errors if download already finished.
    }
  }, [notify, settings.locale]);

  const handleOpenReleasePage = useCallback(async () => {
    try {
      await openReleasePage();
    } catch (err) {
      const detail = formatIpcError(err, translate(settings.locale, "toast.updateError"));
      notify(detail);
    }
  }, [notify, settings.locale]);

  const handleSetAutoReplacePaused = useCallback(
    async (paused: boolean) => {
      try {
        const next = await setAutoReplacePaused(paused);
        setSyncStatus(next);
        notify(
          translate(
            settings.locale,
            next.autoReplacePaused ? "toast.autoReplacePaused" : "toast.autoReplaceResumed",
          ),
        );
      } catch (err) {
        const detail = formatIpcError(err, translate(settings.locale, "palette.errorFallback"));
        notify(detail);
      }
    },
    [notify, settings.locale],
  );

  return (
    <I18nProvider locale={settings.locale}>
      {view === "settings" ? (
        <SettingsView
          settings={settings}
          syncStatus={syncStatus}
          updateStatus={updateStatus}
          section={settingsSection}
          resolvedTheme={resolvedTheme}
          onSectionChange={handleSectionChange}
          onUpdateSettings={handleUpdateSettings}
          onSetAutoReplacePaused={handleSetAutoReplacePaused}
          onRefreshState={refreshSettingsAndSync}
          onCheckForUpdates={handleCheckForUpdates}
          onInstallUpdate={handleInstallUpdate}
          onCancelUpdateDownload={handleCancelUpdateDownload}
          onOpenReleasePage={handleOpenReleasePage}
          onBackToPalette={handleBackToPalette}
          onNotify={notify}
        />
      ) : view === "tray" ? (
        <TrayPopup
          settings={settings}
          syncStatus={syncStatus}
          updateStatus={updateStatus}
          resolvedTheme={resolvedTheme}
          onUpdateSettings={handleUpdateSettings}
          onSetAutoReplacePaused={handleSetAutoReplacePaused}
          onOpenPalette={handleBackToPalette}
          onOpenSettings={handleOpenSettings}
          onRefreshState={refreshSettingsAndSync}
          onNotify={notify}
        />
      ) : (
        <CommandPalette
          resolvedTheme={resolvedTheme}
          syncStatus={syncStatus}
          extensions={settings.extensions}
          homeScreenMode={settings.homeScreenMode}
          autoClearSearch={settings.autoClearSearch}
          onSyncRefreshNeeded={refreshSyncStatus}
          onToggleTheme={handleToggleTheme}
          onOpenSettings={handleOpenSettings}
          onCheckUpdates={handleCheckForUpdates}
          onNotify={notify}
        />
      )}

      {toast && (
        <div className="palex-toast" role="status" aria-live="polite">
          <CheckIcon size={15} />
          <span>{toast}</span>
        </div>
      )}
    </I18nProvider>
  );
}

export default App;
