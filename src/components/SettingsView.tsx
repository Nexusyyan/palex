import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { NATIVE_LOCALE_LABELS, translate, useI18n } from "../lib/i18n";
import { formatDisplayHotkey, isMacPlatform } from "../lib/platform";
import {
  clearLanSecret,
  clearSyncToken,
  clearUnpinnedClips,
  getLanPeers,
  isTauriRuntime,
  refreshAppIndex,
  saveLanSecret,
  saveSyncToken,
  testSyncConnection,
} from "../lib/ipc";
import { DEFAULT_DENYLIST_APPS } from "../lib/settingsDefaults";
import type {
  AppSettings,
  AutoClearSearchMode,
  AutoReplaceClipboardMode,
  HomeScreenMode,
  IdleMemoryReclaimMode,
  LocaleCode,
  OriginPlatform,
  ResolvedTheme,
  SettingsSectionId,
  SyncConnectionTestDto,
  SyncMode,
  SyncStatusDto,
  ThemeMode,
  UpdateStatusDto,
} from "../types/ipc";
import {
  AlertCircleIcon,
  ArrowLeftIcon,
  CheckIcon,
  ClipboardIcon,
  CloseIcon,
  CloudSyncIcon,
  CopyIcon,
  DownloadIcon,
  ExternalLinkIcon,
  EyeIcon,
  EyeOffIcon,
  KeyIcon,
  LanMeshIcon,
  MonitorIcon,
  MoonIcon,
  PuzzleIcon,
  RefreshIcon,
  ShieldIcon,
  SlidersIcon,
  SparkleIcon,
  SunIcon,
  SwatchIcon,
} from "./Icons";
import { BrandLogo } from "./BrandLogo";
import { ExtensionsSettingsSection } from "./ExtensionsSettingsSection";
import { FileTransferSettingsSection } from "./FileTransferSettingsSection";
import { ReleaseNotesContent } from "./ReleaseNotesContent";
import { SegmentedControl } from "./SegmentedControl";

const PAIRING_KEY_ALPHABET = "abcdefghjkmnpqrstuvwxyz23456789";

function generateLanPairingKey(): string {
  const chars: string[] = [];
  const totalChars = 12;
  const maxValidByte = Math.floor(256 / PAIRING_KEY_ALPHABET.length) * PAIRING_KEY_ALPHABET.length;

  if (typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function") {
    const buf = new Uint8Array(24);
    while (chars.length < totalChars) {
      crypto.getRandomValues(buf);
      for (let i = 0; i < buf.length && chars.length < totalChars; i += 1) {
        if (buf[i] < maxValidByte) {
          chars.push(PAIRING_KEY_ALPHABET[buf[i] % PAIRING_KEY_ALPHABET.length]);
        }
      }
    }
  } else {
    for (let i = 0; i < totalChars; i += 1) {
      const idx = Math.floor(Math.random() * PAIRING_KEY_ALPHABET.length);
      chars.push(PAIRING_KEY_ALPHABET[idx]);
    }
  }

  return `palex-${chars.slice(0, 4).join("")}-${chars.slice(4, 8).join("")}-${chars.slice(8, 12).join("")}`;
}

function isValidManualPeerAddress(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed || /\s/.test(trimmed)) return false;

  let portText = "";
  if (trimmed.startsWith("[")) {
    const match = /^\[([0-9a-fA-F:.%]+)\]:(\d{1,5})$/.exec(trimmed);
    if (!match) return false;
    portText = match[2];
  } else {
    const match = /^([a-zA-Z0-9._-]+):(\d{1,5})$/.exec(trimmed);
    if (!match) return false;
    portText = match[2];
  }

  const port = Number(portText);
  return Number.isInteger(port) && port >= 1 && port <= 65535;
}

function peerPlatformTagClass(platform: OriginPlatform): string {
  switch (platform) {
    case "macos":
      return "palex-tag--sky";
    case "windows":
      return "palex-tag--lilac";
    case "ios":
      return "palex-tag--peach";
    case "linux":
      return "palex-tag--sand";
  }
}

function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(kb >= 100 ? 0 : 1)} KB`;
  const mb = kb / 1024;
  return `${mb.toFixed(1)} MB`;
}

interface SettingsViewProps {
  settings: AppSettings;
  syncStatus: SyncStatusDto;
  updateStatus: UpdateStatusDto;
  section: SettingsSectionId;
  resolvedTheme: ResolvedTheme;
  onSectionChange: (next: SettingsSectionId) => void;
  onUpdateSettings: (next: AppSettings, toastMessage?: string) => Promise<void>;
  onSetAutoReplacePaused: (paused: boolean) => Promise<void>;
  onRefreshState: () => Promise<void>;
  onCheckForUpdates: () => Promise<void>;
  onInstallUpdate: () => Promise<void>;
  onCancelUpdateDownload?: () => Promise<void>;
  onOpenReleasePage: () => Promise<void>;
  onBackToPalette: () => void;
  onNotify: (message: string) => void;
}

const PASTEL_PREVIEW_TAGS: Array<{ key: string; className: string }> = [
  { key: "palette.categories.text", className: "palex-tag--sand" },
  { key: "sync.connected", className: "palex-tag--sage" },
  { key: "palette.platforms.macos", className: "palex-tag--sky" },
  { key: "palette.platforms.windows", className: "palex-tag--lilac" },
  { key: "palette.categories.calculator", className: "palex-tag--butter" },
  { key: "palette.actions.delete", className: "palex-tag--rose" },
  { key: "palette.categories.image", className: "palex-tag--teal" },
  { key: "palette.platforms.ios", className: "palex-tag--peach" },
  { key: "palette.categories.command", className: "palex-tag--gray" },
];

export function SettingsView({
  settings,
  syncStatus,
  updateStatus,
  section,
  resolvedTheme,
  onSectionChange,
  onUpdateSettings,
  onSetAutoReplacePaused,
  onRefreshState,
  onCheckForUpdates,
  onInstallUpdate,
  onCancelUpdateDownload,
  onOpenReleasePage,
  onBackToPalette,
  onNotify,
}: SettingsViewProps) {
  const { t } = useI18n();
  const [denylistInput, setDenylistInput] = useState("");
  const [indexedApps, setIndexedApps] = useState<number | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  const [relayUrlDraft, setRelayUrlDraft] = useState(settings.relayUrl);
  const [deviceIdDraft, setDeviceIdDraft] = useState(settings.deviceId);
  const [tokenInput, setTokenInput] = useState("");
  const [tokenBusy, setTokenBusy] = useState(false);
  const [tokenError, setTokenError] = useState<string | null>(null);
  const [testingConnection, setTestingConnection] = useState(false);
  const [connectionResult, setConnectionResult] = useState<SyncConnectionTestDto | null>(null);

  const [lanSecretInput, setLanSecretInput] = useState("");
  const [showLanSecretDraft, setShowLanSecretDraft] = useState(false);
  const [lanSecretGeneratedHint, setLanSecretGeneratedHint] = useState(false);
  const [lanSecretBusy, setLanSecretBusy] = useState(false);
  const [lanSecretError, setLanSecretError] = useState<string | null>(null);
  const [lanPortDraft, setLanPortDraft] = useState(String(settings.lanPort));
  const [lanPortError, setLanPortError] = useState<string | null>(null);
  const [manualPeerInput, setManualPeerInput] = useState("");
  const [manualPeerError, setManualPeerError] = useState<string | null>(null);
  const [refreshingPeers, setRefreshingPeers] = useState(false);

  useEffect(() => {
    setRelayUrlDraft(settings.relayUrl);
  }, [settings.relayUrl]);

  useEffect(() => {
    setDeviceIdDraft(settings.deviceId);
  }, [settings.deviceId]);

  useEffect(() => {
    setLanPortDraft(String(settings.lanPort));
    setLanPortError(null);
  }, [settings.lanPort]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        onBackToPalette();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onBackToPalette]);

  const navItems: Array<{
    id: SettingsSectionId;
    label: string;
    tileClass: string;
    icon: ReactNode;
  }> = [
    {
      id: "general",
      label: t("settings.general"),
      tileClass: "palex-tile--sand",
      icon: <SlidersIcon size={15} />,
    },
    {
      id: "clipboard",
      label: t("settings.clipboard"),
      tileClass: "palex-tile--teal",
      icon: <ClipboardIcon size={15} />,
    },
    {
      id: "privacy",
      label: t("settings.privacy"),
      tileClass: "palex-tile--lilac",
      icon: <ShieldIcon size={15} />,
    },
    {
      id: "sync",
      label: t("settings.sync"),
      tileClass: "palex-tile--sage",
      icon: <CloudSyncIcon size={15} />,
    },
    {
      id: "extensions",
      label: t("settings.extensions"),
      tileClass: "palex-tile--sky",
      icon: <PuzzleIcon size={15} />,
    },
    {
      id: "appearance",
      label: t("settings.appearance"),
      tileClass: "palex-tile--peach",
      icon: <SwatchIcon size={15} />,
    },
  ];

  const activeSyncMode: SyncMode = syncStatus.mode ?? settings.syncMode;
  const lanPeersList = syncStatus.peers ?? [];

  const syncVisual = (() => {
    switch (syncStatus.state) {
      case "connected":
        return {
          label: t("sync.connected"),
          titlebarLabel:
            activeSyncMode === "lan_p2p"
              ? syncStatus.connectedPeers === 1
                ? t("sync.footerLanPeerOne")
                : t("sync.footerLanPeers", { count: syncStatus.connectedPeers })
              : t("sync.connected"),
          tagClass: "palex-tag--sage",
          tileClass: "palex-tile--sage",
          dotClass: "palex-status-dot palex-status-dot--connected",
        };
      case "connecting":
        if (activeSyncMode === "lan_p2p") {
          return {
            label: t("sync.listening"),
            titlebarLabel: t("sync.footerLanListening"),
            tagClass: "palex-tag--sky",
            tileClass: "palex-tile--sky",
            dotClass: "palex-status-dot palex-status-dot--listening",
          };
        }
        return {
          label: t("sync.connecting"),
          titlebarLabel: t("sync.connecting"),
          tagClass: "palex-tag--butter",
          tileClass: "palex-tile--butter",
          dotClass: "palex-status-dot palex-status-dot--warn",
        };
      case "reconnecting":
        return {
          label: t("sync.reconnecting"),
          titlebarLabel: t("sync.reconnecting"),
          tagClass: "palex-tag--butter",
          tileClass: "palex-tile--butter",
          dotClass: "palex-status-dot palex-status-dot--warn",
        };
      case "auth_error":
        return {
          label: t("sync.authError"),
          titlebarLabel: t("sync.authError"),
          tagClass: "palex-tag--rose",
          tileClass: "palex-tile--rose",
          dotClass: "palex-status-dot palex-status-dot--danger",
        };
      case "disabled":
      default:
        return {
          label: t("sync.localOnly"),
          titlebarLabel: t("sync.localOnly"),
          tagClass: "palex-tag--gray",
          tileClass: "palex-tile--gray",
          dotClass: "palex-status-dot palex-status-dot--muted",
        };
    }
  })();

  const handleQuickThemeChange = (next: ResolvedTheme) => {
    void onUpdateSettings(
      { ...settings, theme: next },
      next === "dark" ? t("toast.themeSwitchedDark") : t("toast.themeSwitchedLight"),
    );
  };

  const handleThemeModeChange = (next: ThemeMode) => {
    void onUpdateSettings({ ...settings, theme: next }, t("toast.settingsSaved"));
  };

  const handleLocaleChange = (next: LocaleCode) => {
    void onUpdateSettings(
      { ...settings, locale: next },
      translate(next, "toast.settingsSaved"),
    );
  };

  const handleRefreshIndex = async () => {
    setRefreshing(true);
    try {
      const res = await refreshAppIndex();
      setIndexedApps(res.indexedAppCount);
      onNotify(t("toast.refreshedApps", { count: res.indexedAppCount }));
    } finally {
      setRefreshing(false);
    }
  };

  const handleClearUnpinned = async () => {
    const res = await clearUnpinnedClips();
    onNotify(
      res.removedCount > 0
        ? t("toast.clearedUnpinned", { count: res.removedCount })
        : t("toast.nothingToClear"),
    );
  };

  const handleAddDenylistApp = (event: FormEvent) => {
    event.preventDefault();
    const cleaned = denylistInput.trim();
    if (!cleaned) return;
    if (
      settings.denylistApps.some(
        (existing) => existing.toLowerCase() === cleaned.toLowerCase(),
      )
    ) {
      setDenylistInput("");
      return;
    }
    const nextApps = [...settings.denylistApps, cleaned];
    setDenylistInput("");
    void onUpdateSettings(
      { ...settings, denylistApps: nextApps },
      t("toast.denylistAdded", { app: cleaned }),
    );
  };

  const handleRemoveDenylistApp = (appName: string) => {
    const nextApps = settings.denylistApps.filter((item) => item !== appName);
    void onUpdateSettings(
      { ...settings, denylistApps: nextApps },
      t("toast.denylistRemoved", { app: appName }),
    );
  };

  const handleRestoreDenylist = () => {
    void onUpdateSettings(
      { ...settings, denylistApps: [...DEFAULT_DENYLIST_APPS] },
      t("toast.denylistRestored"),
    );
  };

  const commitSyncEndpoints = async (showToast: boolean) => {
    const nextRelay = relayUrlDraft.trim();
    const nextDevice = deviceIdDraft.trim() || settings.deviceId;
    if (nextRelay === settings.relayUrl && nextDevice === settings.deviceId) {
      return;
    }
    await onUpdateSettings(
      {
        ...settings,
        relayUrl: nextRelay,
        deviceId: nextDevice,
      },
      showToast ? t("toast.settingsSaved") : undefined,
    );
  };

  const handleToggleSyncEnabled = () => {
    const nextEnabled = !settings.syncEnabled;
    void onUpdateSettings(
      {
        ...settings,
        relayUrl: relayUrlDraft.trim(),
        deviceId: deviceIdDraft.trim() || settings.deviceId,
        syncEnabled: nextEnabled,
      },
      nextEnabled ? t("toast.syncEnabled") : t("toast.syncDisabled"),
    );
  };

  const handleAutoReplaceModeChange = (nextMode: AutoReplaceClipboardMode) => {
    if (nextMode === settings.autoReplaceMode) return;
    void onUpdateSettings(
      {
        ...settings,
        relayUrl: relayUrlDraft.trim(),
        deviceId: deviceIdDraft.trim() || settings.deviceId,
        autoReplaceMode: nextMode,
        autoCopyRemoteText: nextMode !== "off",
      },
      t("toast.settingsSaved"),
    );
  };

  const handleAutoReplaceMaxImageChange = (nextRaw: string) => {
    const nextMb = Number(nextRaw);
    if (!Number.isFinite(nextMb) || nextMb === settings.autoReplaceMaxImageMb) return;
    void onUpdateSettings(
      {
        ...settings,
        relayUrl: relayUrlDraft.trim(),
        deviceId: deviceIdDraft.trim() || settings.deviceId,
        autoReplaceMaxImageMb: nextMb,
      },
      t("toast.settingsSaved"),
    );
  };

  const handleToggleAutoReplaceCatchup = () => {
    void onUpdateSettings(
      {
        ...settings,
        relayUrl: relayUrlDraft.trim(),
        deviceId: deviceIdDraft.trim() || settings.deviceId,
        autoReplaceCatchup: !settings.autoReplaceCatchup,
      },
      t("toast.settingsSaved"),
    );
  };

  const handleEndpointSubmit = (event: FormEvent) => {
    event.preventDefault();
    void commitSyncEndpoints(true);
  };

  const handleSaveToken = async (event: FormEvent) => {
    event.preventDefault();
    const candidate = tokenInput.trim();
    if (!candidate) return;
    setTokenBusy(true);
    setTokenError(null);
    try {
      await saveSyncToken({ token: candidate });
      setTokenInput("");
      await onRefreshState();
      onNotify(t("toast.tokenSaved"));
    } catch (err) {
      const msg = err instanceof Error && err.message ? err.message : t("toast.tokenError");
      setTokenError(msg);
      onNotify(t("toast.tokenError"));
    } finally {
      setTokenBusy(false);
    }
  };

  const handleClearToken = async () => {
    setTokenBusy(true);
    setTokenError(null);
    try {
      await clearSyncToken();
      setTokenInput("");
      await onRefreshState();
      onNotify(t("toast.tokenCleared"));
    } catch (err) {
      const msg = err instanceof Error && err.message ? err.message : t("toast.tokenError");
      setTokenError(msg);
      onNotify(t("toast.tokenError"));
    } finally {
      setTokenBusy(false);
    }
  };

  const handleSyncModeChange = (nextMode: SyncMode) => {
    if (nextMode === settings.syncMode) return;
    setShowLanSecretDraft(false);
    setLanSecretGeneratedHint(false);
    void onUpdateSettings(
      {
        ...settings,
        relayUrl: relayUrlDraft.trim(),
        deviceId: deviceIdDraft.trim() || settings.deviceId,
        syncMode: nextMode,
      },
      nextMode === "lan_p2p" ? t("toast.syncModeLan") : t("toast.syncModeRelay"),
    );
  };

  const handleToggleLanDiscovery = () => {
    void onUpdateSettings(
      {
        ...settings,
        deviceId: deviceIdDraft.trim() || settings.deviceId,
        lanDiscoveryEnabled: !settings.lanDiscoveryEnabled,
      },
      t("toast.settingsSaved"),
    );
  };

  const handleLanPortSubmit = (event: FormEvent) => {
    event.preventDefault();
    const parsed = Number(lanPortDraft.trim());
    if (!Number.isInteger(parsed) || parsed < 1024 || parsed > 65535) {
      setLanPortError(t("settings.syncFields.lanPortInvalid"));
      return;
    }
    setLanPortError(null);
    if (parsed === settings.lanPort) return;
    void onUpdateSettings(
      {
        ...settings,
        deviceId: deviceIdDraft.trim() || settings.deviceId,
        lanPort: parsed,
      },
      t("toast.settingsSaved"),
    );
  };

  const handleAddManualPeer = (event: FormEvent) => {
    event.preventDefault();
    const cleaned = manualPeerInput.trim();
    if (!isValidManualPeerAddress(cleaned)) {
      setManualPeerError(t("settings.syncFields.lanManualPeersInvalid"));
      return;
    }
    setManualPeerError(null);
    if (
      settings.lanPeers.some(
        (existing) => existing.toLowerCase() === cleaned.toLowerCase(),
      )
    ) {
      setManualPeerInput("");
      return;
    }
    const nextPeers = [...settings.lanPeers, cleaned];
    setManualPeerInput("");
    void onUpdateSettings(
      {
        ...settings,
        lanPeers: nextPeers,
      },
      t("toast.lanPeerAdded", { peer: cleaned }),
    );
  };

  const handleRemoveManualPeer = (peerAddress: string) => {
    const nextPeers = settings.lanPeers.filter((item) => item !== peerAddress);
    void onUpdateSettings(
      {
        ...settings,
        lanPeers: nextPeers,
      },
      t("toast.lanPeerRemoved", { peer: peerAddress }),
    );
  };

  const handleGenerateLanSecret = () => {
    const generated = generateLanPairingKey();
    setLanSecretInput(generated);
    setShowLanSecretDraft(true);
    setLanSecretGeneratedHint(true);
    setLanSecretError(null);
    onNotify(t("toast.lanSecretGenerated"));
  };

  const handleCopyLanSecretDraft = async () => {
    const candidate = lanSecretInput.trim();
    if (!candidate) return;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(candidate);
      } catch {
        // Ignore clipboard permission errors in restricted contexts.
      }
    }
    onNotify(t("toast.lanSecretCopied"));
  };

  const handleSaveLanSecret = async (event: FormEvent) => {
    event.preventDefault();
    const candidate = lanSecretInput.trim();
    if (candidate.length < 8) {
      setLanSecretError(t("settings.syncFields.lanSecretMinLengthError"));
      return;
    }
    setLanSecretBusy(true);
    setLanSecretError(null);
    try {
      await saveLanSecret({ secret: candidate });
      setLanSecretInput("");
      setShowLanSecretDraft(false);
      setLanSecretGeneratedHint(false);
      await onRefreshState();
      onNotify(t("toast.lanSecretSaved"));
    } catch (err) {
      const msg =
        err instanceof Error && err.message ? err.message : t("toast.lanSecretError");
      setLanSecretError(msg);
      onNotify(t("toast.lanSecretError"));
    } finally {
      setLanSecretBusy(false);
    }
  };

  const handleClearLanSecret = async () => {
    setLanSecretBusy(true);
    setLanSecretError(null);
    try {
      await clearLanSecret();
      setLanSecretInput("");
      setShowLanSecretDraft(false);
      setLanSecretGeneratedHint(false);
      await onRefreshState();
      onNotify(t("toast.lanSecretCleared"));
    } catch (err) {
      const msg =
        err instanceof Error && err.message ? err.message : t("toast.lanSecretError");
      setLanSecretError(msg);
      onNotify(t("toast.lanSecretError"));
    } finally {
      setLanSecretBusy(false);
    }
  };

  const handleRefreshLanPeers = async () => {
    setRefreshingPeers(true);
    try {
      await getLanPeers();
      await onRefreshState();
    } finally {
      setRefreshingPeers(false);
    }
  };

  const handleTestConnection = async () => {
    setTestingConnection(true);
    setConnectionResult(null);
    try {
      const urlToTest = relayUrlDraft.trim() || settings.relayUrl;
      const inlineToken = tokenInput.trim() || null;
      const res = await testSyncConnection({
        relayUrl: urlToTest,
        token: inlineToken,
      });
      setConnectionResult(res);
    } catch (err) {
      setConnectionResult({
        ok: false,
        version: null,
        latestSeq: null,
        connectedDevices: null,
        latencyMs: null,
        errorCode: "network_error",
        message: err instanceof Error && err.message ? err.message : t("palette.errorFallback"),
      });
    } finally {
      setTestingConnection(false);
    }
  };

  const sectionHeading = {
    general: {
      title: t("settings.general"),
      desc: t("settings.sections.generalDesc"),
    },
    clipboard: {
      title: t("settings.clipboard"),
      desc: t("settings.sections.clipboardDesc"),
    },
    privacy: {
      title: t("settings.privacy"),
      desc: t("settings.sections.privacyDesc"),
    },
    sync: {
      title: t("settings.sync"),
      desc: t("settings.sections.syncDesc"),
    },
    extensions: {
      title: t("settings.extensions"),
      desc: t("settings.sections.extensionsDesc"),
    },
    appearance: {
      title: t("settings.appearance"),
      desc: t("settings.sections.appearanceDesc"),
    },
  }[section];

  const updateBusy =
    updateStatus.phase === "checking" ||
    updateStatus.phase === "downloading" ||
    updateStatus.phase === "verifying" ||
    updateStatus.phase === "installing";

  const updateTotalBytes =
    updateStatus.totalBytes ?? updateStatus.assetSize ?? null;
  const updatePercent =
    updateStatus.phase === "verifying" || updateStatus.phase === "installing"
      ? 100
      : updateTotalBytes && updateTotalBytes > 0
        ? Math.min(
            100,
            Math.max(0, Math.round((updateStatus.downloadedBytes / updateTotalBytes) * 100)),
          )
        : null;

  const updateBadge: { label: string; tagClass: string } | null = (() => {
    switch (updateStatus.phase) {
      case "checking":
        return {
          label: t("settings.generalFields.updatesChecking"),
          tagClass: "palex-tag--sky",
        };
      case "up_to_date":
        return {
          label: updateStatus.noReleaseYet
            ? t("settings.generalFields.updatesNoReleaseYet")
            : t("settings.generalFields.updatesUpToDate"),
          tagClass: "palex-tag--sage",
        };
      case "available":
        return {
          label: t("settings.generalFields.updatesAvailableBadge", {
            version: updateStatus.latestVersion ?? "",
          }),
          tagClass: "palex-tag--peach",
        };
      case "downloading":
        return {
          label:
            updatePercent !== null
              ? t("settings.generalFields.updatesDownloadingBadge", {
                  percent: updatePercent,
                })
              : t("settings.generalFields.updatesDownloadingIndeterminate"),
          tagClass: "palex-tag--sky",
        };
      case "verifying":
        return {
          label: t("settings.generalFields.updatesVerifyingBadge"),
          tagClass: "palex-tag--sky",
        };
      case "installing":
        return {
          label: t("settings.generalFields.updatesInstallingBadge"),
          tagClass: "palex-tag--sage",
        };
      case "error":
        return {
          label: t("settings.generalFields.updatesErrorBadge"),
          tagClass: "palex-tag--rose",
        };
      case "idle":
      default:
        return null;
    }
  })();

  const showUpdateDetailPanel =
    updateStatus.phase === "available" ||
    updateStatus.phase === "downloading" ||
    updateStatus.phase === "verifying" ||
    updateStatus.phase === "installing" ||
    updateStatus.phase === "error";

  const publishedDate =
    typeof updateStatus.publishedAt === "string" && updateStatus.publishedAt.length >= 10
      ? updateStatus.publishedAt.slice(0, 10)
      : null;

  return (
    <div className="palex-settings-shell">
      <header className="palex-titlebar" data-tauri-drag-region>
        <div className="palex-titlebar-left">
          <span className="palex-brand-tile">
            <BrandLogo size={20} />
          </span>
          <span className="palex-titlebar-title">{t("app.name")}</span>
          <span className="palex-titlebar-divider" aria-hidden="true" />
          <span className="palex-titlebar-section">{t("settings.title")}</span>
          <span className={`palex-tag ${syncVisual.tagClass} palex-titlebar-status ui-tabular`}>
            <span className={syncVisual.dotClass} aria-hidden="true" />
            <span>{syncVisual.titlebarLabel}</span>
          </span>
        </div>

        <div className="palex-titlebar-right">
          <SegmentedControl<ResolvedTheme>
            ariaLabel={t("settings.appearanceFields.themeTitle")}
            compact
            value={resolvedTheme}
            onChange={handleQuickThemeChange}
            options={[
              {
                value: "light",
                label: t("settings.theme.light"),
                icon: <SunIcon size={12} />,
              },
              {
                value: "dark",
                label: t("settings.theme.dark"),
                icon: <MoonIcon size={12} />,
              },
            ]}
          />
          <button
            type="button"
            className="palex-btn palex-btn--sm"
            onClick={onBackToPalette}
          >
            {isTauriRuntime() ? <CloseIcon size={14} /> : <ArrowLeftIcon size={14} />}
            <span>
              {isTauriRuntime()
                ? t("settings.closeWindow")
                : t("settings.backToPalette")}
            </span>
          </button>
        </div>
      </header>

      <div className="palex-settings-layout">
        <nav className="palex-sidebar" aria-label={t("settings.sidebarLabel")}>
          {navItems.map((item) => {
            const active = section === item.id;
            return (
              <button
                key={item.id}
                type="button"
                className={`palex-nav-item${active ? " palex-nav-item--active" : ""}`}
                aria-current={active ? "page" : undefined}
                onClick={() => onSectionChange(item.id)}
              >
                <span className={`palex-nav-tile ${item.tileClass}`}>
                  {item.icon}
                </span>
                <span>{item.label}</span>
                {item.id === "general" && updateStatus.phase === "available" && (
                  <span className="palex-nav-dot" aria-hidden="true" />
                )}
              </button>
            );
          })}
        </nav>

        <main className="palex-settings-main">
          <div className="palex-settings-inner">
            <header className="palex-page-header">
              <h1 className="palex-page-title">{sectionHeading.title}</h1>
              <p className="palex-page-desc">{sectionHeading.desc}</p>
            </header>

            {section === "general" && (
              <>
                <div className="palex-card">
                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.generalFields.hotkeyTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {t("settings.generalFields.hotkeyDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <span className="palex-hotkey-badge">
                        {formatDisplayHotkey(settings.hotkey, isMacPlatform())}
                      </span>
                    </div>
                  </div>

                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.generalFields.homeScreenTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {t("settings.generalFields.homeScreenDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <SegmentedControl<HomeScreenMode>
                        ariaLabel={t("settings.generalFields.homeScreenTitle")}
                        compact
                        value={settings.homeScreenMode ?? "frequent_first"}
                        onChange={(nextMode) => {
                          if (nextMode === (settings.homeScreenMode ?? "frequent_first")) return;
                          void onUpdateSettings(
                            {
                              ...settings,
                              homeScreenMode: nextMode,
                            },
                            t("toast.settingsSaved"),
                          );
                        }}
                        options={[
                          {
                            value: "frequent_first",
                            label: t("settings.generalFields.homeScreenOptions.frequentFirst"),
                          },
                          {
                            value: "apps_only",
                            label: t("settings.generalFields.homeScreenOptions.appsOnly"),
                          },
                          {
                            value: "clipboard_first",
                            label: t("settings.generalFields.homeScreenOptions.clipboardFirst"),
                          },
                        ]}
                      />
                    </div>
                  </div>

                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.generalFields.autoClearTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {t("settings.generalFields.autoClearDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <SegmentedControl<AutoClearSearchMode>
                        ariaLabel={t("settings.generalFields.autoClearTitle")}
                        compact
                        value={settings.autoClearSearch}
                        onChange={(nextMode) => {
                          if (nextMode === settings.autoClearSearch) return;
                          void onUpdateSettings(
                            {
                              ...settings,
                              autoClearSearch: nextMode,
                            },
                            t("toast.settingsSaved"),
                          );
                        }}
                        options={[
                          {
                            value: "immediately",
                            label: t("settings.generalFields.autoClearOptions.immediately"),
                          },
                          {
                            value: "after_30s",
                            label: t("settings.generalFields.autoClearOptions.after30s"),
                          },
                          {
                            value: "after_1m",
                            label: t("settings.generalFields.autoClearOptions.after1m"),
                          },
                          {
                            value: "after_5m",
                            label: t("settings.generalFields.autoClearOptions.after5m"),
                          },
                          {
                            value: "never",
                            label: t("settings.generalFields.autoClearOptions.never"),
                          },
                        ]}
                      />
                    </div>
                  </div>

                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.generalFields.idleMemoryReclaimTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {t("settings.generalFields.idleMemoryReclaimDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <SegmentedControl<IdleMemoryReclaimMode>
                        ariaLabel={t("settings.generalFields.idleMemoryReclaimTitle")}
                        compact
                        value={settings.idleMemoryReclaim ?? "after_15m"}
                        onChange={(nextMode) => {
                          if (nextMode === (settings.idleMemoryReclaim ?? "after_15m")) return;
                          void onUpdateSettings(
                            {
                              ...settings,
                              idleMemoryReclaim: nextMode,
                            },
                            t("toast.settingsSaved"),
                          );
                        }}
                        options={[
                          {
                            value: "after_5m",
                            label: t("settings.generalFields.idleMemoryReclaimOptions.after5m"),
                          },
                          {
                            value: "after_15m",
                            label: t("settings.generalFields.idleMemoryReclaimOptions.after15m"),
                          },
                          {
                            value: "after_30m",
                            label: t("settings.generalFields.idleMemoryReclaimOptions.after30m"),
                          },
                          {
                            value: "never",
                            label: t("settings.generalFields.idleMemoryReclaimOptions.never"),
                          },
                        ]}
                      />
                    </div>
                  </div>

                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.generalFields.launchTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {t("settings.generalFields.launchDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <button
                        type="button"
                        role="switch"
                        aria-checked={settings.launchAtLogin}
                        aria-label={t("settings.generalFields.launchTitle")}
                        className="palex-switch-pill"
                        onClick={() =>
                          void onUpdateSettings(
                            { ...settings, launchAtLogin: !settings.launchAtLogin },
                            t("toast.settingsSaved"),
                          )
                        }
                      >
                        <span className="palex-switch-track">
                          <span className="palex-switch-knob" />
                        </span>
                      </button>
                    </div>
                  </div>

                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.generalFields.indexTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {t("settings.generalFields.indexDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      {indexedApps !== null && (
                        <span className="palex-tag palex-tag--sky ui-tabular">
                          {t("settings.generalFields.indexedSummary", {
                            count: indexedApps,
                          })}
                        </span>
                      )}
                      <button
                        type="button"
                        className="palex-btn palex-btn--sm"
                        disabled={refreshing}
                        onClick={() => void handleRefreshIndex()}
                      >
                        <RefreshIcon size={13} />
                        <span>{t("settings.generalFields.refreshButton")}</span>
                      </button>
                    </div>
                  </div>
                </div>

                <div className="palex-card" aria-label={t("settings.generalFields.updatesTitle")}>
                  <div className="palex-card-row">
                    <div className="palex-ext-card-head">
                      <span className="palex-nav-tile palex-tile--peach" aria-hidden="true">
                        <DownloadIcon size={15} />
                      </span>
                      <div className="palex-field-info">
                        <div className="palex-callout-head">
                          <span className="palex-field-title">
                            {t("settings.generalFields.updatesTitle")}
                          </span>
                          <span className="palex-tag palex-tag--sand ui-tabular">
                            {t("settings.generalFields.updatesCurrentVersion", {
                              version: updateStatus.currentVersion,
                            })}
                          </span>
                          {updateBadge && (
                            <span className={`palex-tag ${updateBadge.tagClass} ui-tabular`}>
                              {updateBadge.label}
                            </span>
                          )}
                        </div>
                        <span className="palex-field-desc">
                          {t("settings.generalFields.updatesDesc")}
                        </span>
                      </div>
                    </div>
                    <div className="palex-field-control">
                      <button
                        type="button"
                        className="palex-btn palex-btn--sm"
                        disabled={updateBusy}
                        onClick={() => void onCheckForUpdates()}
                      >
                        <RefreshIcon size={13} />
                        <span>
                          {updateStatus.phase === "checking"
                            ? t("settings.generalFields.updatesChecking")
                            : t("settings.generalFields.updatesCheckButton")}
                        </span>
                      </button>
                    </div>
                  </div>

                  {showUpdateDetailPanel && (
                    <div className="palex-card-row palex-card-row--stacked">
                      {updateStatus.phase === "error" ? (
                        <div className="palex-update-error" role="alert">
                          <div className="palex-update-error-body">
                            <AlertCircleIcon size={16} />
                            <span>
                              {updateStatus.message || t("toast.updateError")}
                            </span>
                          </div>
                          <div className="palex-update-actions">
                            <button
                              type="button"
                              className="palex-btn palex-btn--sm"
                              onClick={() => void onCheckForUpdates()}
                            >
                              <RefreshIcon size={13} />
                              <span>{t("settings.generalFields.updatesRetryButton")}</span>
                            </button>
                            <button
                              type="button"
                              className="palex-btn palex-btn--sm"
                              onClick={() => void onOpenReleasePage()}
                            >
                              <ExternalLinkIcon size={13} />
                              <span>
                                {t("settings.generalFields.updatesOpenReleasesButton")}
                              </span>
                            </button>
                          </div>
                        </div>
                      ) : (
                        <div className="palex-update-panel">
                          <div className="palex-update-header">
                            <span className="palex-update-title">
                              {`Palex ${
                                updateStatus.releaseTag ||
                                `v${updateStatus.latestVersion ?? ""}`
                              }`}
                            </span>
                            <div className="palex-update-meta">
                              {updateStatus.assetSize ? (
                                <span className="palex-tag palex-tag--gray ui-tabular">
                                  {formatByteSize(updateStatus.assetSize)}
                                </span>
                              ) : null}
                              {publishedDate && (
                                <span className="palex-update-date ui-tabular">
                                  {publishedDate}
                                </span>
                              )}
                            </div>
                          </div>

                          <ReleaseNotesContent
                            raw={updateStatus.releaseNotes}
                            fallback={t("settings.generalFields.updatesNotesFallback")}
                          />

                          {(updateStatus.phase === "downloading" ||
                            updateStatus.phase === "verifying" ||
                            updateStatus.phase === "installing") && (
                            <div className="palex-update-progress">
                              <div
                                className="palex-update-progress-track"
                                role="progressbar"
                                aria-valuemin={0}
                                aria-valuemax={100}
                                aria-valuenow={updatePercent ?? undefined}
                                aria-label={t("settings.generalFields.updatesTitle")}
                              >
                                <div
                                  className="palex-update-progress-fill"
                                  style={{ width: `${updatePercent ?? 35}%` }}
                                />
                              </div>
                              <span className="palex-update-progress-label ui-tabular">
                                {updateStatus.phase === "downloading"
                                  ? updateTotalBytes && updatePercent !== null
                                    ? t("settings.generalFields.updatesProgressBytes", {
                                        downloaded: formatByteSize(
                                          updateStatus.downloadedBytes,
                                        ),
                                        total: formatByteSize(updateTotalBytes),
                                        percent: updatePercent,
                                      })
                                    : t(
                                        "settings.generalFields.updatesDownloadingIndeterminate",
                                      )
                                  : updateStatus.phase === "verifying"
                                    ? t("settings.generalFields.updatesVerifyingNote")
                                    : t("settings.generalFields.updatesInstallingNote")}
                              </span>
                            </div>
                          )}

                          {!updateStatus.canSelfInstall &&
                            updateStatus.phase === "available" && (
                              <span className="palex-field-desc">
                                {updateStatus.blockedReason === "app_translocation"
                                  ? t("settings.generalFields.updatesTranslocationHint")
                                  : t("settings.generalFields.updatesManualHint")}
                              </span>
                            )}

                          <div className="palex-update-actions">
                            {updateStatus.phase === "downloading" && onCancelUpdateDownload ? (
                              <button
                                type="button"
                                className="palex-btn palex-btn--sm"
                                onClick={() => void onCancelUpdateDownload()}
                              >
                                <span>
                                  {t("settings.generalFields.updatesCancelButton")}
                                </span>
                              </button>
                            ) : updateStatus.canSelfInstall ? (
                              <button
                                type="button"
                                className="palex-btn palex-btn--sm palex-btn--primary"
                                disabled={updateBusy}
                                onClick={() => void onInstallUpdate()}
                              >
                                <DownloadIcon size={13} />
                                <span>
                                  {t("settings.generalFields.updatesInstallButton")}
                                </span>
                              </button>
                            ) : (
                              <button
                                type="button"
                                className="palex-btn palex-btn--sm palex-btn--primary"
                                onClick={() => void onOpenReleasePage()}
                              >
                                <ExternalLinkIcon size={13} />
                                <span>
                                  {t("settings.generalFields.updatesManualDownloadButton")}
                                </span>
                              </button>
                            )}
                            <button
                              type="button"
                              className="palex-btn palex-btn--sm"
                              onClick={() => void onOpenReleasePage()}
                            >
                              <ExternalLinkIcon size={13} />
                              <span>
                                {t("settings.generalFields.updatesViewReleaseButton")}
                              </span>
                            </button>
                          </div>
                        </div>
                      )}
                    </div>
                  )}

                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.generalFields.updatesAutoTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {t("settings.generalFields.updatesAutoDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <button
                        type="button"
                        role="switch"
                        aria-checked={settings.autoCheckUpdates}
                        aria-label={t("settings.generalFields.updatesAutoTitle")}
                        className="palex-switch-pill"
                        onClick={() =>
                          void onUpdateSettings(
                            {
                              ...settings,
                              autoCheckUpdates: !settings.autoCheckUpdates,
                            },
                            t("toast.settingsSaved"),
                          )
                        }
                      >
                        <span className="palex-switch-track">
                          <span className="palex-switch-knob" />
                        </span>
                      </button>
                    </div>
                  </div>
                </div>
              </>
            )}

            {section === "clipboard" && (
              <div className="palex-card">
                <div className="palex-card-row">
                  <div className="palex-field-info">
                    <label
                      htmlFor="palex-max-items"
                      className="palex-field-title"
                    >
                      {t("settings.clipboardFields.maxItemsTitle")}
                    </label>
                    <span className="palex-field-desc">
                      {t("settings.clipboardFields.maxItemsDesc")}
                    </span>
                  </div>
                  <div className="palex-field-control palex-range-wrap">
                    <input
                      id="palex-max-items"
                      type="range"
                      min={50}
                      max={2000}
                      step={50}
                      className="palex-range"
                      value={settings.maxClipboardItems}
                      onChange={(e) =>
                        void onUpdateSettings({
                          ...settings,
                          maxClipboardItems: Number(e.target.value),
                        })
                      }
                    />
                    <span className="palex-range-value ui-tabular">
                      {t("settings.clipboardFields.maxItemsUnit", {
                        count: settings.maxClipboardItems,
                      })}
                    </span>
                  </div>
                </div>

                <div className="palex-card-row">
                  <div className="palex-field-info">
                    <label
                      htmlFor="palex-retention-days"
                      className="palex-field-title"
                    >
                      {t("settings.clipboardFields.retentionTitle")}
                    </label>
                    <span className="palex-field-desc">
                      {t("settings.clipboardFields.retentionDesc")}
                    </span>
                  </div>
                  <div className="palex-field-control palex-range-wrap">
                    <input
                      id="palex-retention-days"
                      type="range"
                      min={1}
                      max={90}
                      step={1}
                      className="palex-range"
                      value={settings.clipboardRetentionDays}
                      onChange={(e) =>
                        void onUpdateSettings({
                          ...settings,
                          clipboardRetentionDays: Number(e.target.value),
                        })
                      }
                    />
                    <span className="palex-range-value ui-tabular">
                      {t("settings.clipboardFields.retentionUnit", {
                        days: settings.clipboardRetentionDays,
                      })}
                    </span>
                  </div>
                </div>

                <div className="palex-card-row">
                  <div className="palex-field-info">
                    <span className="palex-field-title">
                      {t("settings.clipboardFields.cleanupTitle")}
                    </span>
                    <span className="palex-field-desc">
                      {t("settings.clipboardFields.cleanupDesc")}
                    </span>
                  </div>
                  <div className="palex-field-control">
                    <button
                      type="button"
                      className="palex-btn palex-btn--sm palex-btn--danger"
                      onClick={() => void handleClearUnpinned()}
                    >
                      {t("settings.clipboardFields.cleanupButton")}
                    </button>
                  </div>
                </div>
              </div>
            )}

            {section === "privacy" && (
              <>
                <div className="palex-callout">
                  <span className="palex-nav-tile palex-tile--sage">
                    <ShieldIcon size={15} />
                  </span>
                  <div className="palex-callout-body">
                    <div className="palex-callout-head">
                      <span className="palex-field-title">
                        {t("settings.privacyFields.osGuardTitle")}
                      </span>
                      <span className="palex-tag palex-tag--sage">
                        {t("settings.privacyFields.osGuardStatus")}
                      </span>
                    </div>
                    <span className="palex-field-desc">
                      {t("settings.privacyFields.osGuardDesc")}
                    </span>
                  </div>
                </div>

                <div className="palex-card">
                  <div className="palex-card-row palex-card-row--stacked">
                    <div className="palex-row-header-split">
                      <div className="palex-field-info">
                        <span className="palex-field-title">
                          {t("settings.privacyFields.denylistTitle")}
                        </span>
                        <span className="palex-field-desc">
                          {t("settings.privacyFields.denylistDesc")}
                        </span>
                      </div>
                      <button
                        type="button"
                        className="palex-btn palex-btn--sm"
                        onClick={handleRestoreDenylist}
                      >
                        {t("settings.privacyFields.restoreDefaults")}
                      </button>
                    </div>

                    <form
                      className="palex-denylist-form"
                      onSubmit={handleAddDenylistApp}
                    >
                      <input
                        type="text"
                        className="palex-input"
                        value={denylistInput}
                        onChange={(e) => setDenylistInput(e.target.value)}
                        placeholder={t("settings.privacyFields.denylistPlaceholder")}
                        aria-label={t("settings.privacyFields.denylistTitle")}
                      />
                      <button type="submit" className="palex-btn palex-btn--primary">
                        {t("settings.privacyFields.denylistAdd")}
                      </button>
                    </form>

                    {settings.denylistApps.length === 0 ? (
                      <span className="palex-field-desc">
                        {t("settings.privacyFields.denylistEmpty")}
                      </span>
                    ) : (
                      <div className="palex-denylist-chips">
                        {settings.denylistApps.map((appName) => (
                          <span key={appName} className="palex-denylist-chip">
                            <span>{appName}</span>
                            <button
                              type="button"
                              className="palex-chip-remove"
                              aria-label={t("settings.privacyFields.denylistRemove", {
                                app: appName,
                              })}
                              onClick={() => handleRemoveDenylistApp(appName)}
                            >
                              <CloseIcon size={12} />
                            </button>
                          </span>
                        ))}
                      </div>
                    )}
                  </div>
                </div>
              </>
            )}

            {section === "sync" && (
              <>
                <div className="palex-card palex-sync-mode-card">
                  <div className="palex-card-row palex-sync-mode-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.syncFields.modeTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {settings.syncMode === "lan_p2p"
                          ? t("settings.syncFields.modeLanDesc")
                          : t("settings.syncFields.modeRelayDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <SegmentedControl<SyncMode>
                        ariaLabel={t("settings.syncFields.modeTitle")}
                        value={settings.syncMode}
                        onChange={handleSyncModeChange}
                        options={[
                          {
                            value: "relay",
                            label: t("settings.syncFields.modeRelayLabel"),
                            icon: <CloudSyncIcon size={13} />,
                          },
                          {
                            value: "lan_p2p",
                            label: t("settings.syncFields.modeLanLabel"),
                            icon: <LanMeshIcon size={13} />,
                          },
                        ]}
                      />
                    </div>
                  </div>
                </div>

                <div className="palex-callout palex-sync-banner" role="status" aria-live="polite">
                  <span className={`palex-nav-tile ${syncVisual.tileClass}`}>
                    {activeSyncMode === "lan_p2p" ? (
                      <LanMeshIcon size={15} />
                    ) : (
                      <CloudSyncIcon size={15} />
                    )}
                  </span>
                  <div className="palex-callout-body">
                    <div className="palex-callout-head">
                      <span className="palex-field-title">
                        {activeSyncMode === "lan_p2p"
                          ? t("settings.syncFields.lanStatusTitle")
                          : t("settings.syncFields.statusTitle")}
                      </span>
                      <span className={`palex-tag ${syncVisual.tagClass}`}>
                        <span className={syncVisual.dotClass} aria-hidden="true" />
                        <span>{syncVisual.label}</span>
                      </span>
                    </div>
                    <span className="palex-field-desc">
                      {syncStatus.message ||
                        (activeSyncMode === "lan_p2p"
                          ? syncStatus.state === "connected"
                            ? t("settings.syncFields.lanStatusConnectedNote", {
                                count: syncStatus.connectedPeers,
                              })
                            : syncStatus.state === "connecting"
                              ? t("settings.syncFields.lanStatusListeningNote", {
                                  port: syncStatus.listenPort ?? settings.lanPort,
                                })
                              : t("settings.syncFields.statusIdleNote")
                          : syncStatus.state === "connected"
                            ? t("settings.syncFields.statusConnectedNote")
                            : syncStatus.state === "connecting"
                              ? t("settings.syncFields.statusConnectingNote")
                              : t("settings.syncFields.statusIdleNote"))}
                    </span>
                    {activeSyncMode === "lan_p2p" ? (
                      <div className="palex-sync-metrics">
                        <span className="palex-sync-metric">
                          <span className="palex-sync-metric-label">
                            {t("settings.syncFields.lanListenerLabel")}
                          </span>
                          <span className="palex-sync-metric-value ui-tabular">
                            {typeof syncStatus.listenPort === "number"
                              ? t("settings.syncFields.lanListeningPort", {
                                  port: syncStatus.listenPort,
                                })
                              : t("settings.syncFields.lanStopped")}
                          </span>
                        </span>
                        <span className="palex-sync-metric">
                          <span className="palex-sync-metric-label">
                            {t("settings.syncFields.lanPeersLabel")}
                          </span>
                          <span className="palex-sync-metric-value ui-tabular">
                            {syncStatus.connectedPeers}
                          </span>
                        </span>
                        <span className="palex-sync-metric">
                          <span className="palex-sync-metric-label">
                            {t("settings.syncFields.latencyLabel")}
                          </span>
                          <span className="palex-sync-metric-value ui-tabular">
                            {typeof syncStatus.latencyMs === "number"
                              ? t("sync.latency", { ms: syncStatus.latencyMs })
                              : "--"}
                          </span>
                        </span>
                      </div>
                    ) : (
                      <div className="palex-sync-metrics">
                        <span className="palex-sync-metric">
                          <span className="palex-sync-metric-label">
                            {t("settings.syncFields.cursorLabel")}
                          </span>
                          <span className="palex-sync-metric-value ui-tabular">
                            #{syncStatus.latestSeq}
                          </span>
                        </span>
                        <span className="palex-sync-metric">
                          <span className="palex-sync-metric-label">
                            {t("settings.syncFields.latencyLabel")}
                          </span>
                          <span className="palex-sync-metric-value ui-tabular">
                            {typeof syncStatus.latencyMs === "number"
                              ? t("sync.latency", { ms: syncStatus.latencyMs })
                              : "--"}
                          </span>
                        </span>
                        <span className="palex-sync-metric">
                          <span className="palex-sync-metric-label">
                            {t("settings.syncFields.pendingLabel")}
                          </span>
                          <span className="palex-sync-metric-value ui-tabular">
                            {syncStatus.pendingCount}
                          </span>
                        </span>
                      </div>
                    )}
                  </div>
                </div>

                <div className="palex-card">
                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <span className="palex-field-title">
                        {t("settings.syncFields.enableTitle")}
                      </span>
                      <span className="palex-field-desc">
                        {t("settings.syncFields.enableDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <button
                        type="button"
                        role="switch"
                        aria-checked={settings.syncEnabled}
                        aria-label={t("settings.syncFields.enableTitle")}
                        className="palex-switch-pill"
                        onClick={handleToggleSyncEnabled}
                      >
                        <span className="palex-switch-track">
                          <span className="palex-switch-knob" />
                        </span>
                      </button>
                    </div>
                  </div>

                  <div className="palex-card-row">
                    <div className="palex-field-info">
                      <div className="palex-callout-head">
                        <span className="palex-field-title">
                          {t("settings.syncFields.autoReplaceTitle")}
                        </span>
                        {syncStatus.autoReplacePaused && settings.autoReplaceMode !== "off" && (
                          <span className="palex-inline-status-action">
                            <span className="palex-tag palex-tag--butter">
                              {t("settings.syncFields.autoReplacePausedBadge")}
                            </span>
                            <button
                              type="button"
                              className="palex-btn palex-btn--xs"
                              onClick={() => void onSetAutoReplacePaused(false)}
                            >
                              {t("settings.syncFields.autoReplaceResumeButton")}
                            </button>
                          </span>
                        )}
                      </div>
                      <span className="palex-field-desc">
                        {t("settings.syncFields.autoReplaceDesc")}
                      </span>
                    </div>
                    <div className="palex-field-control">
                      <SegmentedControl<AutoReplaceClipboardMode>
                        ariaLabel={t("settings.syncFields.autoReplaceTitle")}
                        compact
                        value={settings.autoReplaceMode}
                        onChange={handleAutoReplaceModeChange}
                        options={[
                          {
                            value: "off",
                            label: t("settings.syncFields.autoReplaceModeOff"),
                          },
                          {
                            value: "text_only",
                            label: t("settings.syncFields.autoReplaceModeTextOnly"),
                          },
                          {
                            value: "text_and_images",
                            label: t("settings.syncFields.autoReplaceModeTextAndImages"),
                          },
                        ]}
                      />
                    </div>
                  </div>

                  {settings.autoReplaceMode === "text_and_images" && (
                    <div className="palex-card-row">
                      <div className="palex-field-info">
                        <span className="palex-field-title">
                          {t("settings.syncFields.autoReplaceMaxImageTitle")}
                        </span>
                        <span className="palex-field-desc">
                          {t("settings.syncFields.autoReplaceMaxImageDesc")}
                        </span>
                      </div>
                      <div className="palex-field-control">
                        <SegmentedControl<string>
                          ariaLabel={t("settings.syncFields.autoReplaceMaxImageTitle")}
                          compact
                          value={String(settings.autoReplaceMaxImageMb)}
                          onChange={handleAutoReplaceMaxImageChange}
                          options={Array.from(
                            new Set([2, 4, 10, 20, settings.autoReplaceMaxImageMb]),
                          )
                            .sort((a, b) => a - b)
                            .map((mb) => ({
                              value: String(mb),
                              label: t("settings.syncFields.autoReplaceImageSizeOption", { mb }),
                            }))}
                        />
                      </div>
                    </div>
                  )}

                  {settings.autoReplaceMode !== "off" && (
                    <div className="palex-card-row">
                      <div className="palex-field-info">
                        <span className="palex-field-title">
                          {t("settings.syncFields.autoReplaceCatchupTitle")}
                        </span>
                        <span className="palex-field-desc">
                          {t("settings.syncFields.autoReplaceCatchupDesc")}
                        </span>
                      </div>
                      <div className="palex-field-control">
                        <button
                          type="button"
                          role="switch"
                          aria-checked={settings.autoReplaceCatchup}
                          aria-label={t("settings.syncFields.autoReplaceCatchupTitle")}
                          className="palex-switch-pill"
                          onClick={handleToggleAutoReplaceCatchup}
                        >
                          <span className="palex-switch-track">
                            <span className="palex-switch-knob" />
                          </span>
                        </button>
                      </div>
                    </div>
                  )}

                  <form className="palex-card-row palex-card-row--stacked" onSubmit={handleEndpointSubmit}>
                    <div className="palex-field-info">
                      <label htmlFor="palex-device-id" className="palex-field-title">
                        {t("settings.syncFields.deviceIdTitle")}
                      </label>
                      <span className="palex-field-desc">
                        {t("settings.syncFields.deviceIdDesc")}
                      </span>
                    </div>
                    <div className="palex-sync-input-row">
                      <input
                        id="palex-device-id"
                        type="text"
                        className="palex-input palex-input--mono"
                        value={deviceIdDraft}
                        onChange={(e) => setDeviceIdDraft(e.target.value)}
                        onBlur={() => void commitSyncEndpoints(false)}
                        placeholder={t("settings.syncFields.deviceIdPlaceholder")}
                        autoComplete="off"
                        spellCheck={false}
                      />
                      <button
                        type="submit"
                        className="palex-btn palex-btn--sm"
                        disabled={
                          (deviceIdDraft.trim() || settings.deviceId) === settings.deviceId
                        }
                      >
                        {t("settings.syncFields.saveEndpointButton")}
                      </button>
                    </div>
                  </form>
                </div>

                {settings.syncMode === "relay" ? (
                  <div className="palex-card">
                    <form className="palex-card-row palex-card-row--stacked" onSubmit={handleEndpointSubmit}>
                      <div className="palex-field-info">
                        <label htmlFor="palex-relay-url" className="palex-field-title">
                          {t("settings.syncFields.relayUrlTitle")}
                        </label>
                        <span className="palex-field-desc">
                          {t("settings.syncFields.relayUrlDesc")}
                        </span>
                      </div>
                      <div className="palex-sync-input-row">
                        <input
                          id="palex-relay-url"
                          type="url"
                          className="palex-input palex-input--mono"
                          value={relayUrlDraft}
                          onChange={(e) => setRelayUrlDraft(e.target.value)}
                          onBlur={() => void commitSyncEndpoints(false)}
                          placeholder={t("settings.syncFields.relayUrlPlaceholder")}
                          autoComplete="off"
                          spellCheck={false}
                        />
                        <button
                          type="submit"
                          className="palex-btn palex-btn--sm"
                          disabled={relayUrlDraft.trim() === settings.relayUrl}
                        >
                          {t("settings.syncFields.saveEndpointButton")}
                        </button>
                      </div>
                    </form>

                    <div className="palex-card-row palex-card-row--stacked">
                      <div className="palex-row-header-split">
                        <div className="palex-field-info">
                          <div className="palex-callout-head">
                            <label htmlFor="palex-sync-token" className="palex-field-title">
                              {t("settings.syncFields.tokenTitle")}
                            </label>
                            <span
                              className={`palex-tag ${
                                settings.hasSyncToken ? "palex-tag--sage" : "palex-tag--gray"
                              }`}
                            >
                              <KeyIcon size={11} />
                              <span>
                                {settings.hasSyncToken
                                  ? t("settings.syncFields.tokenSaved")
                                  : t("settings.syncFields.tokenMissing")}
                              </span>
                            </span>
                          </div>
                          <span className="palex-field-desc">
                            {t("settings.syncFields.tokenDesc")}
                          </span>
                        </div>
                      </div>

                      <form className="palex-sync-token-form" onSubmit={(e) => void handleSaveToken(e)}>
                        <input
                          id="palex-sync-token"
                          type="password"
                          className="palex-input palex-input--mono"
                          value={tokenInput}
                          onChange={(e) => {
                            setTokenInput(e.target.value);
                            if (tokenError) setTokenError(null);
                          }}
                          placeholder={t("settings.syncFields.tokenPlaceholder")}
                          aria-label={t("settings.syncFields.tokenTitle")}
                          autoComplete="new-password"
                          spellCheck={false}
                        />
                        <div className="palex-sync-token-actions">
                          <button
                            type="submit"
                            className="palex-btn palex-btn--primary"
                            disabled={tokenBusy || tokenInput.trim().length === 0}
                          >
                            {t("settings.syncFields.saveTokenButton")}
                          </button>
                          <button
                            type="button"
                            className="palex-btn palex-btn--danger"
                            disabled={tokenBusy || !settings.hasSyncToken}
                            onClick={() => void handleClearToken()}
                          >
                            {t("settings.syncFields.clearTokenButton")}
                          </button>
                        </div>
                      </form>

                      {tokenError && (
                        <div className="palex-sync-test-banner palex-sync-test-banner--err" role="alert">
                          <AlertCircleIcon size={14} />
                          <span>{tokenError}</span>
                        </div>
                      )}
                    </div>

                    <div className="palex-card-row palex-card-row--stacked">
                      <div className="palex-row-header-split">
                        <div className="palex-field-info">
                          <span className="palex-field-title">
                            {t("settings.syncFields.diagnosticsTitle")}
                          </span>
                          <span className="palex-field-desc">
                            {t("settings.syncFields.diagnosticsDesc")}
                          </span>
                        </div>
                        <button
                          type="button"
                          className="palex-btn palex-btn--sm"
                          disabled={testingConnection}
                          onClick={() => void handleTestConnection()}
                        >
                          <RefreshIcon size={13} />
                          <span>
                            {testingConnection
                              ? t("settings.syncFields.testingButton")
                              : t("settings.syncFields.testButton")}
                          </span>
                        </button>
                      </div>

                      {connectionResult && (
                        <div
                          className={`palex-sync-test-banner ${
                            connectionResult.ok
                              ? "palex-sync-test-banner--ok"
                              : "palex-sync-test-banner--err"
                          }`}
                          role="status"
                          aria-live="polite"
                        >
                          {connectionResult.ok ? (
                            <CheckIcon size={14} />
                          ) : (
                            <AlertCircleIcon size={14} />
                          )}
                          <span className="ui-tabular">
                            {connectionResult.ok
                              ? t("settings.syncFields.testConnected", {
                                  version: connectionResult.version ?? "0.1.0",
                                  latency: connectionResult.latencyMs ?? 0,
                                  devices: connectionResult.connectedDevices ?? 0,
                                })
                              : connectionResult.message}
                          </span>
                        </div>
                      )}
                    </div>
                  </div>
                ) : (
                  <>
                    <div className="palex-card">
                      <div className="palex-card-row palex-card-row--stacked">
                        <div className="palex-row-header-split">
                          <div className="palex-field-info">
                            <div className="palex-callout-head">
                              <label htmlFor="palex-lan-secret" className="palex-field-title">
                                {t("settings.syncFields.lanSecretTitle")}
                              </label>
                              <span
                                className={`palex-tag ${
                                  settings.hasLanSecret ? "palex-tag--sage" : "palex-tag--gray"
                                }`}
                              >
                                <KeyIcon size={11} />
                                <span>
                                  {settings.hasLanSecret
                                    ? t("settings.syncFields.tokenSaved")
                                    : t("settings.syncFields.tokenMissing")}
                                </span>
                              </span>
                            </div>
                            <span className="palex-field-desc">
                              {t("settings.syncFields.lanSecretDesc")}
                            </span>
                          </div>
                        </div>

                        <form
                          className="palex-lan-secret-form"
                          onSubmit={(e) => void handleSaveLanSecret(e)}
                        >
                          <div className="palex-secret-input-wrap">
                            <input
                              id="palex-lan-secret"
                              type={showLanSecretDraft && lanSecretInput.length > 0 ? "text" : "password"}
                              className="palex-input palex-input--mono"
                              value={lanSecretInput}
                              onChange={(e) => {
                                const next = e.target.value;
                                setLanSecretInput(next);
                                if (!next) {
                                  setShowLanSecretDraft(false);
                                  setLanSecretGeneratedHint(false);
                                }
                                if (lanSecretError) setLanSecretError(null);
                              }}
                              placeholder={t("settings.syncFields.lanSecretPlaceholder")}
                              aria-label={t("settings.syncFields.lanSecretTitle")}
                              autoComplete="new-password"
                              spellCheck={false}
                            />
                            {lanSecretInput.length > 0 && (
                              <div className="palex-secret-draft-tools">
                                <button
                                  type="button"
                                  className="palex-icon-btn"
                                  aria-label={
                                    showLanSecretDraft
                                      ? t("settings.syncFields.lanSecretHideDraft")
                                      : t("settings.syncFields.lanSecretShowDraft")
                                  }
                                  title={
                                    showLanSecretDraft
                                      ? t("settings.syncFields.lanSecretHideDraft")
                                      : t("settings.syncFields.lanSecretShowDraft")
                                  }
                                  onClick={() => setShowLanSecretDraft((prev) => !prev)}
                                >
                                  {showLanSecretDraft ? (
                                    <EyeOffIcon size={14} />
                                  ) : (
                                    <EyeIcon size={14} />
                                  )}
                                </button>
                                <button
                                  type="button"
                                  className="palex-btn palex-btn--sm"
                                  onClick={() => void handleCopyLanSecretDraft()}
                                >
                                  <CopyIcon size={12} />
                                  <span>{t("settings.syncFields.lanSecretCopyDraft")}</span>
                                </button>
                              </div>
                            )}
                          </div>

                          <div className="palex-sync-secret-actions">
                            <button
                              type="button"
                              className="palex-btn"
                              disabled={lanSecretBusy}
                              onClick={handleGenerateLanSecret}
                            >
                              <SparkleIcon size={13} />
                              <span>{t("settings.syncFields.lanSecretGenerateButton")}</span>
                            </button>
                            <button
                              type="submit"
                              className="palex-btn palex-btn--primary"
                              disabled={lanSecretBusy || lanSecretInput.trim().length < 8}
                            >
                              {t("settings.syncFields.lanSecretSaveButton")}
                            </button>
                            <button
                              type="button"
                              className="palex-btn palex-btn--danger"
                              disabled={lanSecretBusy || !settings.hasLanSecret}
                              onClick={() => void handleClearLanSecret()}
                            >
                              {t("settings.syncFields.lanSecretClearButton")}
                            </button>
                          </div>
                        </form>

                        {lanSecretGeneratedHint && lanSecretInput.length > 0 && (
                          <div className="palex-sync-test-banner palex-sync-test-banner--info" role="status">
                            <KeyIcon size={14} />
                            <span>{t("settings.syncFields.lanSecretGeneratedHint")}</span>
                          </div>
                        )}

                        {lanSecretError && (
                          <div className="palex-sync-test-banner palex-sync-test-banner--err" role="alert">
                            <AlertCircleIcon size={14} />
                            <span>{lanSecretError}</span>
                          </div>
                        )}
                      </div>
                    </div>

                    <div className="palex-card">
                      <div className="palex-card-row">
                        <div className="palex-field-info">
                          <span className="palex-field-title">
                            {t("settings.syncFields.lanDiscoveryTitle")}
                          </span>
                          <span className="palex-field-desc">
                            {t("settings.syncFields.lanDiscoveryDesc")}
                          </span>
                        </div>
                        <div className="palex-field-control">
                          <button
                            type="button"
                            role="switch"
                            aria-checked={settings.lanDiscoveryEnabled}
                            aria-label={t("settings.syncFields.lanDiscoveryTitle")}
                            className="palex-switch-pill"
                            onClick={handleToggleLanDiscovery}
                          >
                            <span className="palex-switch-track">
                              <span className="palex-switch-knob" />
                            </span>
                          </button>
                        </div>
                      </div>

                      <form className="palex-card-row palex-lan-port-row" onSubmit={handleLanPortSubmit}>
                        <div className="palex-field-info">
                          <label htmlFor="palex-lan-port" className="palex-field-title">
                            {t("settings.syncFields.lanPortTitle")}
                          </label>
                          <span className="palex-field-desc">
                            {t("settings.syncFields.lanPortDesc")}
                          </span>
                          {lanPortError && (
                            <span className="palex-inline-error" role="alert">
                              {lanPortError}
                            </span>
                          )}
                        </div>
                        <div className="palex-field-control palex-port-control">
                          <input
                            id="palex-lan-port"
                            type="number"
                            min={1024}
                            max={65535}
                            step={1}
                            className="palex-input palex-input--mono palex-port-input ui-tabular"
                            value={lanPortDraft}
                            onChange={(e) => {
                              setLanPortDraft(e.target.value);
                              if (lanPortError) setLanPortError(null);
                            }}
                            aria-label={t("settings.syncFields.lanPortTitle")}
                          />
                          <button
                            type="submit"
                            className="palex-btn palex-btn--sm"
                            disabled={lanPortDraft.trim() === String(settings.lanPort)}
                          >
                            {t("settings.syncFields.saveEndpointButton")}
                          </button>
                        </div>
                      </form>

                      <div className="palex-card-row palex-card-row--stacked">
                        <div className="palex-field-info">
                          <label htmlFor="palex-manual-peer" className="palex-field-title">
                            {t("settings.syncFields.lanManualPeersTitle")}
                          </label>
                          <span className="palex-field-desc">
                            {t("settings.syncFields.lanManualPeersDesc")}
                          </span>
                        </div>

                        <form className="palex-denylist-form" onSubmit={handleAddManualPeer}>
                          <input
                            id="palex-manual-peer"
                            type="text"
                            className="palex-input palex-input--mono"
                            value={manualPeerInput}
                            onChange={(e) => {
                              setManualPeerInput(e.target.value);
                              if (manualPeerError) setManualPeerError(null);
                            }}
                            placeholder={t("settings.syncFields.lanManualPeersPlaceholder")}
                            aria-label={t("settings.syncFields.lanManualPeersTitle")}
                            autoComplete="off"
                            spellCheck={false}
                          />
                          <button type="submit" className="palex-btn palex-btn--primary">
                            {t("settings.syncFields.lanManualPeersAdd")}
                          </button>
                        </form>

                        {manualPeerError && (
                          <div className="palex-sync-test-banner palex-sync-test-banner--err" role="alert">
                            <AlertCircleIcon size={14} />
                            <span>{manualPeerError}</span>
                          </div>
                        )}

                        {settings.lanPeers.length === 0 ? (
                          <span className="palex-field-desc">
                            {t("settings.syncFields.lanManualPeersEmpty")}
                          </span>
                        ) : (
                          <div className="palex-denylist-chips">
                            {settings.lanPeers.map((peerAddr) => (
                              <span key={peerAddr} className="palex-peer-chip ui-tabular">
                                <span>{peerAddr}</span>
                                <button
                                  type="button"
                                  className="palex-chip-remove"
                                  aria-label={t("settings.syncFields.lanManualPeersRemove", {
                                    peer: peerAddr,
                                  })}
                                  onClick={() => handleRemoveManualPeer(peerAddr)}
                                >
                                  <CloseIcon size={12} />
                                </button>
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                    </div>

                    <div className="palex-card">
                      <div className="palex-card-row palex-card-row--stacked">
                        <div className="palex-row-header-split">
                          <div className="palex-field-info">
                            <div className="palex-callout-head">
                              <span className="palex-field-title">
                                {t("settings.syncFields.lanPeersSectionTitle")}
                              </span>
                              <span
                                className={`palex-tag ui-tabular ${
                                  syncStatus.connectedPeers > 0
                                    ? "palex-tag--sage"
                                    : "palex-tag--gray"
                                }`}
                              >
                                {t("settings.syncFields.lanPeersCount", {
                                  count: syncStatus.connectedPeers,
                                })}
                              </span>
                            </div>
                            <span className="palex-field-desc">
                              {t("settings.syncFields.lanPeersSectionDesc")}
                            </span>
                          </div>
                          <button
                            type="button"
                            className="palex-btn palex-btn--sm"
                            disabled={refreshingPeers}
                            onClick={() => void handleRefreshLanPeers()}
                          >
                            <RefreshIcon size={13} />
                            <span>{t("settings.syncFields.lanPeersRefresh")}</span>
                          </button>
                        </div>

                        {lanPeersList.length === 0 ? (
                          <div className="palex-lan-empty" role="status">
                            <span className="palex-nav-tile palex-tile--sky">
                              <LanMeshIcon size={15} />
                            </span>
                            <span className="palex-lan-empty-text">
                              {settings.syncEnabled && settings.hasLanSecret
                                ? t("settings.syncFields.lanPeersEmptyListening", {
                                    port: syncStatus.listenPort ?? settings.lanPort,
                                  })
                                : !settings.hasLanSecret
                                  ? t("settings.syncFields.lanPeersEmptyNeedsKey")
                                  : t("settings.syncFields.lanPeersEmptyDisabled", {
                                      port: settings.lanPort,
                                    })}
                            </span>
                          </div>
                        ) : (
                          <ul
                            className="palex-lan-peer-list"
                            aria-label={t("settings.syncFields.lanPeersSectionTitle")}
                          >
                            {lanPeersList.map((peer) => (
                              <li
                                key={`${peer.deviceId}-${peer.address}`}
                                className="palex-lan-peer-row"
                              >
                                <div className="palex-lan-peer-main">
                                  <div className="palex-lan-peer-head">
                                    <span
                                      className={`palex-status-dot ${
                                        peer.connected
                                          ? "palex-status-dot--connected"
                                          : "palex-status-dot--muted"
                                      }`}
                                      aria-hidden="true"
                                    />
                                    <span className="palex-lan-peer-id">{peer.deviceId}</span>
                                    <span
                                      className={`palex-tag ${peerPlatformTagClass(peer.platform)}`}
                                    >
                                      {t(`palette.platforms.${peer.platform}`)}
                                    </span>
                                    <span
                                      className={`palex-tag ${
                                        peer.discoveredVia === "manual"
                                          ? "palex-tag--butter"
                                          : "palex-tag--teal"
                                      }`}
                                    >
                                      {peer.discoveredVia === "manual"
                                        ? t("settings.syncFields.lanPeerDiscoveryManual")
                                        : t("settings.syncFields.lanPeerDiscoveryMulticast")}
                                    </span>
                                  </div>
                                  <span className="palex-lan-peer-addr ui-tabular">
                                    {peer.address}
                                  </span>
                                </div>
                                <div className="palex-lan-peer-trail">
                                  <span className="palex-lan-peer-rtt ui-tabular">
                                    {peer.connected && typeof peer.latencyMs === "number"
                                      ? t("sync.latency", { ms: peer.latencyMs })
                                      : peer.connected
                                        ? t("settings.syncFields.lanPeerConnected")
                                        : t("settings.syncFields.lanPeerOffline")}
                                  </span>
                                </div>
                              </li>
                            ))}
                          </ul>
                        )}
                      </div>
                    </div>
                  </>
                )}

                <FileTransferSettingsSection
                  settings={settings}
                  onUpdateSettings={onUpdateSettings}
                  onNotify={onNotify}
                />
              </>
            )}

            {section === "extensions" && (
              <ExtensionsSettingsSection
                settings={settings}
                onUpdateSettings={onUpdateSettings}
                onRefreshState={onRefreshState}
                onNotify={onNotify}
              />
            )}

            {section === "appearance" && (
              <div className="palex-card">
                <div className="palex-card-row">
                  <div className="palex-field-info">
                    <span className="palex-field-title">
                      {t("settings.appearanceFields.themeTitle")}
                    </span>
                    <span className="palex-field-desc">
                      {t("settings.appearanceFields.themeDesc")}
                    </span>
                  </div>
                  <div className="palex-field-control">
                    <SegmentedControl<ThemeMode>
                      ariaLabel={t("settings.appearanceFields.themeTitle")}
                      value={settings.theme}
                      onChange={handleThemeModeChange}
                      options={[
                        {
                          value: "light",
                          label: t("settings.theme.light"),
                          icon: <SunIcon size={13} />,
                        },
                        {
                          value: "dark",
                          label: t("settings.theme.dark"),
                          icon: <MoonIcon size={13} />,
                        },
                        {
                          value: "system",
                          label: t("settings.theme.system"),
                          icon: <MonitorIcon size={13} />,
                        },
                      ]}
                    />
                  </div>
                </div>

                <div className="palex-card-row">
                  <div className="palex-field-info">
                    <span className="palex-field-title">
                      {t("settings.appearanceFields.languageTitle")}
                    </span>
                    <span className="palex-field-desc">
                      {t("settings.appearanceFields.languageDesc")}
                    </span>
                  </div>
                  <div className="palex-field-control">
                    <SegmentedControl<LocaleCode>
                      ariaLabel={t("settings.appearanceFields.languageTitle")}
                      value={settings.locale}
                      onChange={handleLocaleChange}
                      options={[
                        { value: "en", label: NATIVE_LOCALE_LABELS.en },
                        { value: "zh-CN", label: NATIVE_LOCALE_LABELS["zh-CN"] },
                      ]}
                    />
                  </div>
                </div>

                <div className="palex-card-row palex-card-row--stacked">
                  <div className="palex-field-info">
                    <span className="palex-field-title">
                      {t("settings.appearanceFields.previewTitle")}
                    </span>
                    <span className="palex-field-desc">
                      {t("settings.appearanceFields.previewDesc")}
                    </span>
                  </div>
                  <div className="palex-swatch-row">
                    {PASTEL_PREVIEW_TAGS.map((item) => (
                      <span
                        key={item.key}
                        className={`palex-tag ${item.className}`}
                      >
                        {t(item.key)}
                      </span>
                    ))}
                  </div>
                </div>
              </div>
            )}
          </div>
        </main>
      </div>
    </div>
  );
}
