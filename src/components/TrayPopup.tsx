import { useCallback, useEffect, useState } from "react";
import { useI18n } from "../lib/i18n";
import {
  executePaletteItem,
  hideTrayPopup,
  isTauriRuntime,
  quitApp,
  refreshAppIndex,
  searchPalette,
  showPaletteWindow,
  subscribeClipboardUpdated,
  subscribeTrayOpened,
} from "../lib/ipc";
import { formatDisplayHotkey } from "../lib/platform";
import type {
  AppSettings,
  LocaleCode,
  PaletteResultItem,
  ResolvedTheme,
  SettingsSectionId,
  SyncMode,
  SyncStatusDto,
  ThemeMode,
  UpdateStatusDto,
} from "../types/ipc";
import { BrandLogo } from "./BrandLogo";
import {
  AlertTriangleIcon,
  AppWindowIcon,
  CheckIcon,
  ChevronRightIcon,
  ClipboardIcon,
  CopyIcon,
  ExternalLinkIcon,
  PowerIcon,
  PuzzleIcon,
  RefreshIcon,
  SettingsIcon,
} from "./Icons";
import { SegmentedControl } from "./SegmentedControl";

interface TrayPopupProps {
  settings: AppSettings;
  syncStatus: SyncStatusDto;
  updateStatus?: UpdateStatusDto;
  resolvedTheme: ResolvedTheme;
  onUpdateSettings: (next: AppSettings, toastMessage?: string) => Promise<void>;
  onSetAutoReplacePaused: (paused: boolean) => Promise<void>;
  onOpenPalette: () => void;
  onOpenSettings: (section?: SettingsSectionId) => void;
  onRefreshState: () => Promise<void>;
  onNotify: (message: string) => void;
}

export function TrayPopup({
  settings,
  syncStatus,
  updateStatus,
  resolvedTheme,
  onUpdateSettings,
  onSetAutoReplacePaused,
  onOpenPalette,
  onOpenSettings,
  onRefreshState,
  onNotify,
}: TrayPopupProps) {
  const { t } = useI18n();
  const [indexedApps, setIndexedApps] = useState(0);
  const [clipboardCount, setClipboardCount] = useState(0);
  const [latestClip, setLatestClip] = useState<PaletteResultItem | null>(null);
  const [refreshingApps, setRefreshingApps] = useState(false);
  const [copiedLatest, setCopiedLatest] = useState(false);

  const loadSnapshot = useCallback(async () => {
    try {
      const res = await searchPalette({ query: "", tab: "clipboard", limit: 1 });
      setIndexedApps(res.indexedAppCount);
      setClipboardCount(res.clipboardCount);
      setLatestClip(res.items[0] ?? null);
    } catch {
      // Keep last known snapshot if local store is busy.
    }
  }, []);

  useEffect(() => {
    void loadSnapshot();

    let active = true;
    let unlistenClip: (() => void) | null = null;
    let unlistenTray: (() => void) | null = null;

    void subscribeClipboardUpdated(() => {
      if (active) {
        void loadSnapshot();
      }
    }).then((fn) => {
      if (active) unlistenClip = fn;
      else fn();
    });

    void subscribeTrayOpened(() => {
      if (active) {
        void loadSnapshot();
        void onRefreshState();
      }
    }).then((fn) => {
      if (active) unlistenTray = fn;
      else fn();
    });

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        void hideTrayPopup();
      }
    };
    window.addEventListener("keydown", onKeyDown);

    return () => {
      active = false;
      if (unlistenClip) unlistenClip();
      if (unlistenTray) unlistenTray();
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [loadSnapshot, onRefreshState]);

  const activeSyncMode: SyncMode = syncStatus.mode ?? settings.syncMode;
  const isLanListening =
    activeSyncMode === "lan_p2p" && syncStatus.state === "connecting";
  const hasSyncFault =
    syncStatus.state === "auth_error" || syncStatus.state === "reconnecting";

  const syncDotClass = (() => {
    switch (syncStatus.state) {
      case "connected":
        return "palex-status-dot palex-status-dot--connected";
      case "connecting":
        return isLanListening
          ? "palex-status-dot palex-status-dot--listening"
          : "palex-status-dot palex-status-dot--warn";
      case "reconnecting":
        return "palex-status-dot palex-status-dot--warn";
      case "auth_error":
        return "palex-status-dot palex-status-dot--danger";
      case "disabled":
      default:
        return "palex-status-dot palex-status-dot--muted";
    }
  })();

  const syncBadge = (() => {
    switch (syncStatus.state) {
      case "connected":
        return {
          label:
            activeSyncMode === "lan_p2p"
              ? syncStatus.connectedPeers === 1
                ? t("sync.footerLanPeerOne")
                : t("sync.footerLanPeers", { count: syncStatus.connectedPeers })
              : t("sync.connected"),
          tagClass: "palex-tag--sage",
        };
      case "connecting":
        return {
          label: isLanListening ? t("sync.listening") : t("sync.connecting"),
          tagClass: isLanListening ? "palex-tag--sky" : "palex-tag--butter",
        };
      case "reconnecting":
        return {
          label: t("sync.reconnecting"),
          tagClass: "palex-tag--butter",
        };
      case "auth_error":
        return {
          label: t("sync.authError"),
          tagClass: "palex-tag--rose",
        };
      case "disabled":
      default:
        return {
          label: t("sync.localOnly"),
          tagClass: "palex-tag--gray",
        };
    }
  })();

  const headerSummary = (() => {
    if (syncStatus.state === "connected") {
      return activeSyncMode === "lan_p2p"
        ? syncStatus.connectedPeers === 1
          ? t("sync.footerLanPeerOne")
          : t("sync.footerLanPeers", { count: syncStatus.connectedPeers })
        : t("sync.footerRelaySynced");
    }
    if (syncStatus.state === "auth_error") {
      return t("sync.footerAuthError");
    }
    if (syncStatus.state === "reconnecting") {
      return t("sync.reconnecting");
    }
    if (isLanListening) {
      return t("sync.footerLanListening");
    }
    return t("palette.status.counts", { apps: indexedApps, clips: clipboardCount });
  })();

  const handleOpenPalette = () => {
    if (isTauriRuntime()) {
      void showPaletteWindow();
    } else {
      onOpenPalette();
    }
  };

  const handleToggleSync = () => {
    const nextEnabled = !settings.syncEnabled;
    void onUpdateSettings(
      { ...settings, syncEnabled: nextEnabled },
      nextEnabled ? t("toast.syncEnabled") : t("toast.syncDisabled"),
    );
  };

  const handleSyncModeChange = (nextMode: SyncMode) => {
    if (nextMode === settings.syncMode) return;
    void onUpdateSettings(
      { ...settings, syncMode: nextMode },
      nextMode === "lan_p2p" ? t("toast.syncModeLan") : t("toast.syncModeRelay"),
    );
  };

  const handleToggleAutoReplacePause = () => {
    void onSetAutoReplacePaused(!Boolean(syncStatus.autoReplacePaused));
  };

  const handleThemeChange = (nextTheme: ThemeMode) => {
    if (nextTheme === settings.theme) return;
    void onUpdateSettings({ ...settings, theme: nextTheme });
  };

  const handleToggleLocale = () => {
    const nextLocale: LocaleCode = settings.locale === "zh-CN" ? "en" : "zh-CN";
    void onUpdateSettings({ ...settings, locale: nextLocale });
  };

  const handleRefreshApps = async () => {
    if (refreshingApps) return;
    setRefreshingApps(true);
    try {
      const res = await refreshAppIndex();
      setIndexedApps(res.indexedAppCount);
      onNotify(t("toast.refreshedApps", { count: res.indexedAppCount }));
    } finally {
      setRefreshingApps(false);
    }
  };

  const handleCopyLatestClip = async () => {
    if (!latestClip) return;
    try {
      const mode = latestClip.clip?.kind === "image" ? "default" : "copy_plain";
      await executePaletteItem({
        id: latestClip.id,
        category: latestClip.category,
        mode,
      });
      setCopiedLatest(true);
      onNotify(t("toast.copied"));
      window.setTimeout(() => setCopiedLatest(false), 1500);
    } catch {
      // Ignore transient clipboard write failure in tray quick copy.
    }
  };

  const handleQuit = () => {
    if (isTauriRuntime()) {
      void quitApp();
    } else {
      onNotify(t("toast.quitRequested"));
    }
  };

  const hotkeyLabel = formatDisplayHotkey(settings.hotkey);
  const latestClipText =
    latestClip?.clip?.previewText ?? latestClip?.title ?? "";

  return (
    <main
      className="palex-viewport palex-viewport--tray"
      data-theme={resolvedTheme}
      aria-label={t("tray.ariaLabel")}
    >
      <section className="palex-tray-shell">
        <div className="palex-tray-content">
          {/* 1. Header: Brand tile, Palex + status dot, concise summary, primary Open CTA */}
          <header className="palex-tray-header">
            <div className="palex-tray-brand">
              <span className="palex-tray-logo-tile" aria-hidden="true">
                <BrandLogo variant="tile" size={28} />
              </span>
              <div className="palex-tray-brand-copy">
                <div className="palex-tray-title-row">
                  <span className="palex-tray-title">{t("app.name")}</span>
                  <span className={syncDotClass} aria-hidden="true" />
                </div>
                <span className="palex-tray-subtitle ui-tabular" title={headerSummary}>
                  {headerSummary}
                </span>
              </div>
            </div>

            <button
              type="button"
              className="palex-btn palex-btn--sm palex-btn--primary palex-tray-open-btn"
              onClick={handleOpenPalette}
              title={hotkeyLabel}
            >
              <ExternalLinkIcon size={13} />
              <span>{t("tray.openPalette")}</span>
            </button>
          </header>

          {/* 2. Sync & Transport Card */}
          <div className="palex-tray-card">
            <div className="palex-tray-card-row">
              <div className="palex-tray-card-label">
                <span className="palex-tray-section-title">{t("tray.syncTitle")}</span>
                <span className={`palex-tag ${syncBadge.tagClass}`}>
                  {syncBadge.label}
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={settings.syncEnabled}
                aria-label={t("tray.syncToggleAria")}
                className="palex-switch-pill"
                onClick={handleToggleSync}
              >
                <span className="palex-switch-track">
                  <span className="palex-switch-knob" />
                </span>
              </button>
            </div>

            <SegmentedControl<SyncMode>
              ariaLabel={t("settings.syncFields.modeTitle")}
              compact
              value={settings.syncMode}
              onChange={handleSyncModeChange}
              options={[
                { value: "relay", label: t("settings.syncFields.modeRelayLabel") },
                { value: "lan_p2p", label: t("settings.syncFields.modeLanLabel") },
              ]}
            />

            {settings.syncEnabled && settings.autoReplaceMode !== "off" && (
              <div className="palex-tray-subrow">
                <div className="palex-tray-card-label">
                  <span className="palex-tray-sub-title">{t("tray.autoReplaceTitle")}</span>
                  <span
                    className={`palex-tag ${
                      syncStatus.autoReplacePaused ? "palex-tag--butter" : "palex-tag--sage"
                    }`}
                  >
                    {syncStatus.autoReplacePaused
                      ? t("tray.autoReplacePaused")
                      : t("tray.autoReplaceActive")}
                  </span>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={!syncStatus.autoReplacePaused}
                  aria-label={t("tray.autoReplaceToggleAria")}
                  className="palex-switch-pill"
                  onClick={handleToggleAutoReplacePause}
                >
                  <span className="palex-switch-track">
                    <span className="palex-switch-knob" />
                  </span>
                </button>
              </div>
            )}

            {hasSyncFault && (
              <button
                type="button"
                className="palex-tray-warn-banner"
                onClick={() => onOpenSettings("sync")}
              >
                <span className="palex-tray-warn-left">
                  <AlertTriangleIcon size={13} />
                  <span className="palex-tray-warn-text">
                    {syncStatus.state === "auth_error"
                      ? t("tray.warnAuth")
                      : t("tray.warnReconnecting")}
                  </span>
                </span>
                <ChevronRightIcon size={13} />
              </button>
            )}
          </div>

          {/* 3. Workspace Stats & Appearance Card */}
          <div className="palex-tray-card">
            <div className="palex-tray-stats-row">
              <div className="palex-tray-stat-chip">
                <span className="palex-tray-stat-icon palex-tile--sky">
                  <AppWindowIcon size={13} />
                </span>
                <span className="palex-tray-stat-value ui-tabular">
                  {t("tray.appsCount", { count: indexedApps })}
                </span>
                <button
                  type="button"
                  className="palex-icon-btn palex-tray-mini-btn"
                  aria-label={t("tray.refreshApps")}
                  title={t("tray.refreshApps")}
                  disabled={refreshingApps}
                  onClick={() => void handleRefreshApps()}
                >
                  <RefreshIcon size={12} />
                </button>
              </div>

              <div className="palex-tray-stat-chip">
                <span className="palex-tray-stat-icon palex-tile--teal">
                  <ClipboardIcon size={13} />
                </span>
                <span className="palex-tray-stat-value ui-tabular">
                  {t("tray.clipsCount", { count: clipboardCount })}
                </span>
              </div>
            </div>

            <div className="palex-tray-appearance-row">
              <SegmentedControl<ThemeMode>
                ariaLabel={t("settings.appearanceFields.themeTitle")}
                compact
                value={settings.theme}
                onChange={handleThemeChange}
                options={[
                  { value: "light", label: t("settings.theme.light") },
                  { value: "dark", label: t("settings.theme.dark") },
                  { value: "system", label: t("settings.theme.system") },
                ]}
              />
              <button
                type="button"
                className="palex-btn palex-btn--sm palex-tray-locale-btn"
                aria-label={t("settings.language")}
                title={t("settings.language")}
                onClick={handleToggleLocale}
              >
                {settings.locale === "zh-CN" ? "EN" : "\u4e2d"}
              </button>
            </div>
          </div>

          {/* 4. Latest Clipboard Quick-Copy Row */}
          {latestClip && (
            <button
              type="button"
              className="palex-tray-clip-btn"
              onClick={() => void handleCopyLatestClip()}
              title={latestClipText}
            >
              <span className="palex-tray-clip-left">
                {copiedLatest ? (
                  <CheckIcon size={14} className="palex-tray-clip-ok" />
                ) : (
                  <CopyIcon size={14} />
                )}
                <span className="palex-tray-clip-text">
                  {copiedLatest ? t("tray.copiedLatest") : latestClipText}
                </span>
              </span>
              <span className="palex-tag palex-tag--sand">{t("tray.latestClipBadge")}</span>
            </button>
          )}
        </div>

        {/* 5. Footer Action Menu */}
        <footer className="palex-tray-footer">
          <button
            type="button"
            className="palex-tray-menu-item"
            onClick={() => onOpenSettings("general")}
          >
            <span className="palex-tray-menu-left">
              <SettingsIcon size={14} />
              <span>{t("tray.openSettings")}</span>
            </span>
            <span className="palex-tray-menu-right">
              {updateStatus?.phase === "available" && updateStatus.latestVersion && (
                <span className="palex-tag palex-tag--peach ui-tabular">
                  {t("tray.updateBadge", { version: updateStatus.latestVersion })}
                </span>
              )}
              <ChevronRightIcon size={13} />
            </span>
          </button>

          <button
            type="button"
            className="palex-tray-menu-item"
            onClick={() => onOpenSettings("extensions")}
          >
            <span className="palex-tray-menu-left">
              <PuzzleIcon size={14} />
              <span>{t("tray.openExtensions")}</span>
            </span>
            <ChevronRightIcon size={13} />
          </button>

          <button
            type="button"
            className="palex-tray-menu-item palex-tray-menu-item--danger"
            onClick={handleQuit}
          >
            <span className="palex-tray-menu-left">
              <PowerIcon size={14} />
              <span>{t("tray.quit")}</span>
            </span>
          </button>
        </footer>
      </section>
    </main>
  );
}
