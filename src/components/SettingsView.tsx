import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { NATIVE_LOCALE_LABELS, translate, useI18n } from "../lib/i18n";
import { clearUnpinnedClips, isTauriRuntime, refreshAppIndex } from "../lib/ipc";
import { DEFAULT_DENYLIST_APPS } from "../lib/mockBackend";
import type {
  AppSettings,
  LocaleCode,
  ResolvedTheme,
  ThemeMode,
} from "../types/ipc";
import {
  ArrowLeftIcon,
  ClipboardIcon,
  CloseIcon,
  MonitorIcon,
  MoonIcon,
  PalexLogoMark,
  RefreshIcon,
  ShieldIcon,
  SlidersIcon,
  SunIcon,
  SwatchIcon,
} from "./Icons";
import { SegmentedControl } from "./SegmentedControl";

type SettingsSectionId = "general" | "clipboard" | "privacy" | "appearance";

interface SettingsViewProps {
  settings: AppSettings;
  resolvedTheme: ResolvedTheme;
  onUpdateSettings: (next: AppSettings, toastMessage?: string) => Promise<void>;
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
  resolvedTheme,
  onUpdateSettings,
  onBackToPalette,
  onNotify,
}: SettingsViewProps) {
  const { t } = useI18n();
  const [section, setSection] = useState<SettingsSectionId>("general");
  const [denylistInput, setDenylistInput] = useState("");
  const [indexedApps, setIndexedApps] = useState<number | null>(null);
  const [refreshing, setRefreshing] = useState(false);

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
      id: "appearance",
      label: t("settings.appearance"),
      tileClass: "palex-tile--peach",
      icon: <SwatchIcon size={15} />,
    },
  ];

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
    appearance: {
      title: t("settings.appearance"),
      desc: t("settings.sections.appearanceDesc"),
    },
  }[section];

  return (
    <div className="palex-settings-shell">
      <header className="palex-titlebar" data-tauri-drag-region>
        <div className="palex-titlebar-left">
          <span className="palex-brand-tile">
            <PalexLogoMark size={17} />
          </span>
          <span className="palex-titlebar-title">{t("app.name")}</span>
          <span className="palex-titlebar-divider" aria-hidden="true" />
          <span className="palex-titlebar-section">{t("settings.title")}</span>
          <span className="palex-tag palex-tag--sage palex-titlebar-status">
            <span className="palex-status-dot" aria-hidden="true" />
            <span>{t("sync.localOnly")}</span>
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
                onClick={() => setSection(item.id)}
              >
                <span className={`palex-nav-tile ${item.tileClass}`}>
                  {item.icon}
                </span>
                <span>{item.label}</span>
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
                    <span className="palex-hotkey-badge">{settings.hotkey}</span>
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
                    <div
                      style={{
                        display: "flex",
                        alignItems: "flex-start",
                        justifyContent: "space-between",
                        gap: 12,
                        flexWrap: "wrap",
                      }}
                    >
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
