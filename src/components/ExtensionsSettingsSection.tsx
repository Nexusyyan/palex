import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import { useI18n } from "../lib/i18n";
import {
  clearProviderSecret,
  listExtensions,
  refreshCurrencyRates,
  refreshExtensions,
  saveProviderSecret,
  testFileSearchBackend,
} from "../lib/ipc";
import { normalizeExtensionsSettings } from "../lib/settingsDefaults";
import type {
  AppSettings,
  CurrencyRatesRefreshDto,
  ExtensionHealthState,
  ExtensionSummaryDto,
  ExtensionsSettings,
  FileSearchTestDto,
  QuicklinkConfig,
  SettingFieldSchema,
  TranslatorBackend,
} from "../types/ipc";
import {
  AlertCircleIcon,
  CheckIcon,
  CloseIcon,
  CodeIcon,
  CoinsIcon,
  FolderIcon,
  GlobeIcon,
  KeyIcon,
  PlusIcon,
  PuzzleIcon,
  RefreshIcon,
  TerminalIcon,
  TranslateIcon,
} from "./Icons";
import { SegmentedControl } from "./SegmentedControl";

const CURRENCY_OPTIONS = [
  "CNY",
  "USD",
  "EUR",
  "GBP",
  "JPY",
  "HKD",
  "TWD",
  "KRW",
  "AUD",
  "CAD",
  "SGD",
];

const TARGET_LANG_OPTIONS: Array<{ value: string; label: string }> = [
  { value: "zh-CN", label: "zh-CN" },
  { value: "en", label: "en" },
  { value: "ja", label: "ja" },
  { value: "ko", label: "ko" },
  { value: "fr", label: "fr" },
  { value: "de", label: "de" },
  { value: "es", label: "es" },
];

function healthTagClass(health: ExtensionHealthState): string {
  switch (health) {
    case "ready":
      return "palex-tag--sage";
    case "degraded":
      return "palex-tag--butter";
    case "unavailable":
      return "palex-tag--rose";
    case "disabled":
    default:
      return "palex-tag--gray";
  }
}

export function formatFileSearchBadge(result: FileSearchTestDto): string {
  const backendName = result.backendName.trim();
  const version = result.version?.trim() ?? "";
  if (!version) {
    return backendName;
  }
  if (backendName.toLowerCase().includes(version.toLowerCase())) {
    return backendName;
  }
  return `${backendName} (${version})`;
}

export function formatFileSearchBanner(result: FileSearchTestDto): string {
  const backendName = result.backendName.trim();
  const message = result.message.trim();
  if (!backendName) {
    return message;
  }
  if (!message) {
    return backendName;
  }
  if (message.toLowerCase().startsWith(backendName.toLowerCase())) {
    return message;
  }
  return `${backendName}: ${message}`;
}

interface ExtensionsSettingsSectionProps {
  settings: AppSettings;
  onUpdateSettings: (next: AppSettings, toastMessage?: string) => Promise<void>;
  onRefreshState: () => Promise<void>;
  onNotify: (message: string) => void;
}

export function ExtensionsSettingsSection({
  settings,
  onUpdateSettings,
  onRefreshState,
  onNotify,
}: ExtensionsSettingsSectionProps) {
  const { t } = useI18n();
  const ext = useMemo(
    () => normalizeExtensionsSettings(settings.extensions),
    [settings.extensions],
  );

  // File Search drafts and backend test
  const [fileTriggerDraft, setFileTriggerDraft] = useState(ext.fileSearch.trigger);
  const [everythingInstDraft, setEverythingInstDraft] = useState(
    ext.fileSearch.everythingInstance,
  );
  const [testingFileSearch, setTestingFileSearch] = useState(false);
  const [fileSearchTest, setFileSearchTest] = useState<FileSearchTestDto | null>(null);

  // Currency rates refresh
  const [refreshingRates, setRefreshingRates] = useState(false);
  const [ratesResult, setRatesResult] = useState<CurrencyRatesRefreshDto | null>(null);

  // Translator drafts & Keychain secrets
  const [trTriggerDraft, setTrTriggerDraft] = useState(ext.translator.trigger);
  const [openaiBaseUrlDraft, setOpenaiBaseUrlDraft] = useState(ext.translator.openaiBaseUrl);
  const [openaiModelDraft, setOpenaiModelDraft] = useState(ext.translator.openaiModel);
  const [trKeyInput, setTrKeyInput] = useState("");
  const [trKeyBusy, setTrKeyBusy] = useState(false);
  const [trKeyError, setTrKeyError] = useState<string | null>(null);

  // Quick Shell drafts
  const [shellTriggerDraft, setShellTriggerDraft] = useState(ext.shell.trigger);
  const [preferredTermDraft, setPreferredTermDraft] = useState(ext.shell.preferredTerminal);

  // Quicklinks editor drafts
  const [qlKeyword, setQlKeyword] = useState("");
  const [qlTitle, setQlTitle] = useState("");
  const [qlUrl, setQlUrl] = useState("");
  const [qlError, setQlError] = useState<string | null>(null);

  // External plugins & declarative secrets
  const [extensionsList, setExtensionsList] = useState<ExtensionSummaryDto[]>([]);
  const [loadingExtensions, setLoadingExtensions] = useState(false);
  const [pluginSecretDrafts, setPluginSecretDrafts] = useState<Record<string, string>>({});
  const [pluginSecretBusy, setPluginSecretBusy] = useState<Record<string, boolean>>({});
  const [pluginSecretSaved, setPluginSecretSaved] = useState<Record<string, boolean>>({});

  useEffect(() => {
    setFileTriggerDraft(ext.fileSearch.trigger);
    setEverythingInstDraft(ext.fileSearch.everythingInstance);
  }, [ext.fileSearch.trigger, ext.fileSearch.everythingInstance]);

  useEffect(() => {
    setTrTriggerDraft(ext.translator.trigger);
    setOpenaiBaseUrlDraft(ext.translator.openaiBaseUrl);
    setOpenaiModelDraft(ext.translator.openaiModel);
  }, [
    ext.translator.trigger,
    ext.translator.openaiBaseUrl,
    ext.translator.openaiModel,
  ]);

  useEffect(() => {
    setShellTriggerDraft(ext.shell.trigger);
    setPreferredTermDraft(ext.shell.preferredTerminal);
  }, [ext.shell.trigger, ext.shell.preferredTerminal]);

  const loadExtensionsList = useCallback(async (forceRefresh: boolean) => {
    setLoadingExtensions(true);
    try {
      const list = forceRefresh ? await refreshExtensions() : await listExtensions();
      setExtensionsList(list);
    } catch {
      // Keep existing list on transient errors.
    } finally {
      setLoadingExtensions(false);
    }
  }, []);

  useEffect(() => {
    void loadExtensionsList(false);
  }, [loadExtensionsList]);

  const updateExt = useCallback(
    async (nextExt: ExtensionsSettings, toastMessage?: string) => {
      await onUpdateSettings(
        {
          ...settings,
          extensions: nextExt,
        },
        toastMessage,
      );
    },
    [onUpdateSettings, settings],
  );

  const handleSaveFileSearchFields = (event: FormEvent) => {
    event.preventDefault();
    const cleanedTrigger = fileTriggerDraft.trim() || "f";
    void updateExt(
      {
        ...ext,
        fileSearch: {
          ...ext.fileSearch,
          trigger: cleanedTrigger,
          everythingInstance: everythingInstDraft.trim(),
        },
      },
      t("toast.settingsSaved"),
    );
  };

  const handleTestFileSearch = async () => {
    setTestingFileSearch(true);
    try {
      const res = await testFileSearchBackend();
      setFileSearchTest(res);
    } catch (err) {
      setFileSearchTest({
        ok: false,
        backendName: "File Search",
        version: null,
        message:
          err instanceof Error && err.message
            ? err.message
            : t("palette.errorFallback"),
        latencyMs: null,
      });
    } finally {
      setTestingFileSearch(false);
    }
  };

  const handleRefreshCurrency = async () => {
    setRefreshingRates(true);
    try {
      const res = await refreshCurrencyRates();
      setRatesResult(res);
      if (res.ok) {
        onNotify(t("toast.currencyRefreshed", { count: res.currencyCount }));
      }
    } catch (err) {
      setRatesResult({
        ok: false,
        source: "offline",
        currencyCount: 0,
        updatedAtMs: null,
        message:
          err instanceof Error && err.message
            ? err.message
            : t("palette.errorFallback"),
      });
    } finally {
      setRefreshingRates(false);
    }
  };

  const handleTranslatorBackendChange = (nextBackend: TranslatorBackend) => {
    setTrKeyInput("");
    setTrKeyError(null);
    void updateExt(
      {
        ...ext,
        translator: {
          ...ext.translator,
          backend: nextBackend,
        },
      },
      t("toast.settingsSaved"),
    );
  };

  const handleSaveTranslatorFields = (event: FormEvent) => {
    event.preventDefault();
    void updateExt(
      {
        ...ext,
        translator: {
          ...ext.translator,
          trigger: trTriggerDraft.trim() || "tr",
          openaiBaseUrl: openaiBaseUrlDraft.trim() || "https://api.openai.com/v1",
          openaiModel: openaiModelDraft.trim() || "gpt-4o-mini",
        },
      },
      t("toast.settingsSaved"),
    );
  };

  const activeTranslatorSecretKey =
    ext.translator.backend === "deepl" ? "deepl_api_key" : "openai_api_key";
  const hasActiveTranslatorKey =
    ext.translator.backend === "deepl"
      ? ext.translator.hasDeeplKey
      : ext.translator.hasOpenaiKey;

  const handleSaveTranslatorSecret = async (event: FormEvent) => {
    event.preventDefault();
    const candidate = trKeyInput.trim();
    if (!candidate) return;
    setTrKeyBusy(true);
    setTrKeyError(null);
    try {
      await saveProviderSecret({
        providerId: "translator",
        key: activeTranslatorSecretKey,
        value: candidate,
      });
      setTrKeyInput("");
      await onRefreshState();
      onNotify(t("toast.providerSecretSaved"));
    } catch (err) {
      const msg =
        err instanceof Error && err.message ? err.message : t("toast.providerSecretError");
      setTrKeyError(msg);
      onNotify(t("toast.providerSecretError"));
    } finally {
      setTrKeyBusy(false);
    }
  };

  const handleClearTranslatorSecret = async () => {
    setTrKeyBusy(true);
    setTrKeyError(null);
    try {
      await clearProviderSecret({
        providerId: "translator",
        key: activeTranslatorSecretKey,
      });
      setTrKeyInput("");
      await onRefreshState();
      onNotify(t("toast.providerSecretCleared"));
    } catch (err) {
      const msg =
        err instanceof Error && err.message ? err.message : t("toast.providerSecretError");
      setTrKeyError(msg);
      onNotify(t("toast.providerSecretError"));
    } finally {
      setTrKeyBusy(false);
    }
  };

  const handleSaveShellFields = (event: FormEvent) => {
    event.preventDefault();
    void updateExt(
      {
        ...ext,
        shell: {
          ...ext.shell,
          trigger: shellTriggerDraft.trim() || ">",
          preferredTerminal: preferredTermDraft.trim(),
        },
      },
      t("toast.settingsSaved"),
    );
  };

  const handleAddQuicklink = (event: FormEvent) => {
    event.preventDefault();
    const keyword = qlKeyword.trim().toLowerCase();
    const title = qlTitle.trim();
    const urlTemplate = qlUrl.trim();
    if (!keyword || /\s/.test(keyword)) {
      setQlError(t("settings.extensionsFields.quicklinkKeywordError"));
      return;
    }
    if (!title) {
      setQlError(t("settings.extensionsFields.quicklinkTitleError"));
      return;
    }
    if (!/^https?:\/\//i.test(urlTemplate) || !urlTemplate.includes("{query}")) {
      setQlError(t("settings.extensionsFields.quicklinkUrlError"));
      return;
    }
    if (ext.quicklinks.items.some((item) => item.keyword === keyword)) {
      setQlError(t("settings.extensionsFields.quicklinkDuplicateError"));
      return;
    }

    setQlError(null);
    const created: QuicklinkConfig = {
      id: `ql:${keyword}-${Date.now()}`,
      keyword,
      title,
      urlTemplate,
    };
    setQlKeyword("");
    setQlTitle("");
    setQlUrl("");
    void updateExt(
      {
        ...ext,
        quicklinks: {
          ...ext.quicklinks,
          items: [...ext.quicklinks.items, created],
        },
      },
      t("toast.quicklinkAdded", { keyword }),
    );
  };

  const handleRemoveQuicklink = (target: QuicklinkConfig) => {
    void updateExt(
      {
        ...ext,
        quicklinks: {
          ...ext.quicklinks,
          items: ext.quicklinks.items.filter((item) => item.id !== target.id),
        },
      },
      t("toast.quicklinkRemoved", { keyword: target.keyword }),
    );
  };

  const handleToggleExternalPlugin = async (plugin: ExtensionSummaryDto) => {
    const currentlyDisabled = ext.disabledPlugins.includes(plugin.id);
    const nextDisabled = currentlyDisabled
      ? ext.disabledPlugins.filter((id) => id !== plugin.id)
      : [...ext.disabledPlugins, plugin.id];
    await updateExt(
      {
        ...ext,
        disabledPlugins: nextDisabled,
      },
      t("toast.settingsSaved"),
    );
    await loadExtensionsList(false);
  };

  const handleUpdatePluginConfig = (
    pluginId: string,
    key: string,
    value: unknown,
  ) => {
    const existing = ext.pluginConfigs[pluginId] ?? {};
    void updateExt({
      ...ext,
      pluginConfigs: {
        ...ext.pluginConfigs,
        [pluginId]: {
          ...existing,
          [key]: value,
        },
      },
    });
  };

  const handleSavePluginSecret = async (pluginId: string, key: string) => {
    const mapKey = `${pluginId}:${key}`;
    const value = (pluginSecretDrafts[mapKey] ?? "").trim();
    if (!value) return;
    setPluginSecretBusy((prev) => ({ ...prev, [mapKey]: true }));
    try {
      await saveProviderSecret({ providerId: pluginId, key, value });
      setPluginSecretDrafts((prev) => ({ ...prev, [mapKey]: "" }));
      setPluginSecretSaved((prev) => ({ ...prev, [mapKey]: true }));
      await loadExtensionsList(false);
      onNotify(t("toast.providerSecretSaved"));
    } catch {
      onNotify(t("toast.providerSecretError"));
    } finally {
      setPluginSecretBusy((prev) => ({ ...prev, [mapKey]: false }));
    }
  };

  const handleClearPluginSecret = async (pluginId: string, key: string) => {
    const mapKey = `${pluginId}:${key}`;
    setPluginSecretBusy((prev) => ({ ...prev, [mapKey]: true }));
    try {
      await clearProviderSecret({ providerId: pluginId, key });
      setPluginSecretDrafts((prev) => ({ ...prev, [mapKey]: "" }));
      setPluginSecretSaved((prev) => ({ ...prev, [mapKey]: false }));
      await loadExtensionsList(false);
      onNotify(t("toast.providerSecretCleared"));
    } catch {
      onNotify(t("toast.providerSecretError"));
    } finally {
      setPluginSecretBusy((prev) => ({ ...prev, [mapKey]: false }));
    }
  };

  const externalPlugins = extensionsList.filter((item) => item.tier === "external");
  const builtinFileSummary = extensionsList.find((item) => item.id === "file_search");

  const renderSchemaField = (plugin: ExtensionSummaryDto, field: SettingFieldSchema) => {
    const cfg = ext.pluginConfigs[plugin.id] ?? {};
    const currentValue = field.key in cfg ? cfg[field.key] : field.defaultValue;
    const inputId = `palex-plugin-${plugin.id}-${field.key}`;

    if (field.kind === "boolean") {
      const checked = Boolean(currentValue);
      return (
        <div key={field.key} className="palex-plugin-field">
          <div className="palex-field-info">
            <span className="palex-plugin-field-label">{field.label}</span>
            {field.description && (
              <span className="palex-field-desc">{field.description}</span>
            )}
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={checked}
            aria-label={field.label}
            className="palex-switch-pill"
            onClick={() => handleUpdatePluginConfig(plugin.id, field.key, !checked)}
          >
            <span className="palex-switch-track">
              <span className="palex-switch-knob" />
            </span>
          </button>
        </div>
      );
    }

    if (field.kind === "select") {
      const val = typeof currentValue === "string" ? currentValue : "";
      return (
        <div key={field.key} className="palex-plugin-field">
          <div className="palex-field-info">
            <label htmlFor={inputId} className="palex-plugin-field-label">
              {field.label}
            </label>
            {field.description && (
              <span className="palex-field-desc">{field.description}</span>
            )}
          </div>
          <select
            id={inputId}
            className="palex-select"
            value={val}
            onChange={(e) => handleUpdatePluginConfig(plugin.id, field.key, e.target.value)}
          >
            {(field.options ?? []).map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>
        </div>
      );
    }

    if (field.kind === "number") {
      const val = typeof currentValue === "number" ? currentValue : Number(field.defaultValue ?? 0);
      return (
        <div key={field.key} className="palex-plugin-field">
          <div className="palex-field-info">
            <label htmlFor={inputId} className="palex-plugin-field-label">
              {field.label}
            </label>
            {field.description && (
              <span className="palex-field-desc">{field.description}</span>
            )}
          </div>
          <input
            id={inputId}
            type="number"
            className="palex-input palex-input--mono palex-port-input ui-tabular"
            min={field.min ?? undefined}
            max={field.max ?? undefined}
            value={Number.isFinite(val) ? val : 0}
            onChange={(e) =>
              handleUpdatePluginConfig(plugin.id, field.key, Number(e.target.value))
            }
          />
        </div>
      );
    }

    if (field.kind === "secret") {
      const mapKey = `${plugin.id}:${field.key}`;
      const draft = pluginSecretDrafts[mapKey] ?? "";
      const busy = Boolean(pluginSecretBusy[mapKey]);
      const isSaved = Boolean(pluginSecretSaved[mapKey]);
      return (
        <div key={field.key} className="palex-plugin-field palex-plugin-field--stacked">
          <div className="palex-field-info">
            <div className="palex-callout-head">
              <label htmlFor={inputId} className="palex-plugin-field-label">
                {field.label}
              </label>
              {isSaved && (
                <span className="palex-tag palex-tag--sage">
                  <KeyIcon size={11} />
                  <span>{t("settings.syncFields.tokenSaved")}</span>
                </span>
              )}
            </div>
            {field.description && (
              <span className="palex-field-desc">{field.description}</span>
            )}
          </div>
          <div className="palex-sync-input-row">
            <input
              id={inputId}
              type="password"
              className="palex-input palex-input--mono"
              value={draft}
              onChange={(e) =>
                setPluginSecretDrafts((prev) => ({ ...prev, [mapKey]: e.target.value }))
              }
              placeholder={field.placeholder ?? t("settings.extensionsFields.secretPlaceholder")}
              autoComplete="new-password"
              spellCheck={false}
            />
            <button
              type="button"
              className="palex-btn palex-btn--sm palex-btn--primary"
              disabled={busy || draft.trim().length === 0}
              onClick={() => void handleSavePluginSecret(plugin.id, field.key)}
            >
              {t("settings.extensionsFields.saveKeyButton")}
            </button>
            <button
              type="button"
              className="palex-btn palex-btn--sm palex-btn--danger"
              disabled={busy}
              onClick={() => void handleClearPluginSecret(plugin.id, field.key)}
            >
              {t("settings.extensionsFields.clearKeyButton")}
            </button>
          </div>
        </div>
      );
    }

    const strVal = typeof currentValue === "string" ? currentValue : "";
    return (
      <div key={field.key} className="palex-plugin-field palex-plugin-field--stacked">
        <div className="palex-field-info">
          <label htmlFor={inputId} className="palex-plugin-field-label">
            {field.label}
          </label>
          {field.description && (
            <span className="palex-field-desc">{field.description}</span>
          )}
        </div>
        <input
          id={inputId}
          type="text"
          className="palex-input palex-input--mono"
          value={strVal}
          placeholder={field.placeholder ?? ""}
          onChange={(e) => handleUpdatePluginConfig(plugin.id, field.key, e.target.value)}
        />
      </div>
    );
  };

  return (
    <>
      {/* 1. File Search Card */}
      <div className="palex-card">
        <div className="palex-card-row">
          <div className="palex-ext-card-head">
            <span className="palex-nav-tile palex-tile--teal">
              <FolderIcon size={15} />
            </span>
            <div className="palex-field-info">
              <div className="palex-callout-head">
                <span className="palex-field-title">
                  {t("settings.extensionsFields.fileSearchTitle")}
                </span>
                <span
                  className={`palex-tag ${
                    ext.fileSearch.enabled
                      ? healthTagClass(builtinFileSummary?.health ?? "ready")
                      : "palex-tag--gray"
                  }`}
                >
                  {fileSearchTest
                    ? formatFileSearchBadge(fileSearchTest)
                    : builtinFileSummary?.healthMessage ||
                      (ext.fileSearch.enabled
                        ? t("settings.extensionsFields.healthReady")
                        : t("settings.extensionsFields.healthDisabled"))}
                </span>
              </div>
              <span className="palex-field-desc">
                {t("settings.extensionsFields.fileSearchDesc")}
              </span>
            </div>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.fileSearch.enabled}
              aria-label={t("settings.extensionsFields.fileSearchTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    fileSearch: { ...ext.fileSearch, enabled: !ext.fileSearch.enabled },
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

        <div className="palex-card-row">
          <div className="palex-field-info">
            <span className="palex-field-title">
              {t("settings.extensionsFields.fileAmbientTitle")}
            </span>
            <span className="palex-field-desc">
              {t("settings.extensionsFields.fileAmbientDesc")}
            </span>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.fileSearch.ambientEnabled}
              aria-label={t("settings.extensionsFields.fileAmbientTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    fileSearch: {
                      ...ext.fileSearch,
                      ambientEnabled: !ext.fileSearch.ambientEnabled,
                    },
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

        <form className="palex-card-row palex-card-row--stacked" onSubmit={handleSaveFileSearchFields}>
          <div className="palex-ext-inline-grid">
            <div className="palex-field-info">
              <label htmlFor="palex-file-trigger" className="palex-field-title">
                {t("settings.extensionsFields.triggerLabel")}
              </label>
              <input
                id="palex-file-trigger"
                type="text"
                className="palex-input palex-input--mono palex-trigger-input"
                value={fileTriggerDraft}
                onChange={(e) => setFileTriggerDraft(e.target.value)}
                spellCheck={false}
              />
            </div>

            <div className="palex-field-info">
              <label htmlFor="palex-everything-instance" className="palex-field-title">
                {t("settings.extensionsFields.everythingInstanceTitle")}
              </label>
              <input
                id="palex-everything-instance"
                type="text"
                className="palex-input palex-input--mono"
                value={everythingInstDraft}
                onChange={(e) => setEverythingInstDraft(e.target.value)}
                placeholder={t("settings.extensionsFields.everythingInstancePlaceholder")}
                spellCheck={false}
              />
            </div>
          </div>

          <div className="palex-row-header-split">
            <div className="palex-range-wrap">
              <label htmlFor="palex-file-max-results" className="palex-field-desc">
                {t("settings.extensionsFields.fileMaxResults")}
              </label>
              <input
                id="palex-file-max-results"
                type="range"
                min={5}
                max={100}
                step={5}
                className="palex-range"
                value={ext.fileSearch.maxResults}
                onChange={(e) =>
                  void updateExt({
                    ...ext,
                    fileSearch: {
                      ...ext.fileSearch,
                      maxResults: Number(e.target.value),
                    },
                  })
                }
              />
              <span className="palex-range-value ui-tabular">{ext.fileSearch.maxResults}</span>
            </div>

            <div className="palex-field-control">
              <button type="submit" className="palex-btn palex-btn--sm">
                {t("settings.syncFields.saveEndpointButton")}
              </button>
              <button
                type="button"
                className="palex-btn palex-btn--sm"
                disabled={testingFileSearch}
                onClick={() => void handleTestFileSearch()}
              >
                <RefreshIcon size={13} />
                <span>
                  {testingFileSearch
                    ? t("settings.extensionsFields.testingBackend")
                    : t("settings.extensionsFields.testBackendButton")}
                </span>
              </button>
            </div>
          </div>

          {fileSearchTest && (
            <div
              className={`palex-sync-test-banner ${
                fileSearchTest.ok
                  ? "palex-sync-test-banner--ok"
                  : "palex-sync-test-banner--err"
              }`}
              role="status"
              aria-live="polite"
            >
              {fileSearchTest.ok ? <CheckIcon size={14} /> : <AlertCircleIcon size={14} />}
              <span className="ui-tabular">
                {formatFileSearchBanner(fileSearchTest)}
              </span>
            </div>
          )}
        </form>
      </div>

      {/* 2. Smart Eval & Currency Card */}
      <div className="palex-card">
        <div className="palex-card-row">
          <div className="palex-ext-card-head">
            <span className="palex-nav-tile palex-tile--butter">
              <CoinsIcon size={15} />
            </span>
            <div className="palex-field-info">
              <span className="palex-field-title">
                {t("settings.extensionsFields.smartEvalTitle")}
              </span>
              <span className="palex-field-desc">
                {t("settings.extensionsFields.smartEvalDesc")}
              </span>
            </div>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.smartEval.enabled}
              aria-label={t("settings.extensionsFields.smartEvalTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    smartEval: { ...ext.smartEval, enabled: !ext.smartEval.enabled },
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

        <div className="palex-card-row">
          <div className="palex-field-info">
            <label htmlFor="palex-default-currency" className="palex-field-title">
              {t("settings.extensionsFields.defaultCurrencyTitle")}
            </label>
            <span className="palex-field-desc">
              {t("settings.extensionsFields.defaultCurrencyDesc")}
            </span>
          </div>
          <div className="palex-field-control">
            <select
              id="palex-default-currency"
              className="palex-select"
              value={ext.smartEval.defaultCurrency}
              onChange={(e) =>
                void updateExt(
                  {
                    ...ext,
                    smartEval: {
                      ...ext.smartEval,
                      defaultCurrency: e.target.value,
                    },
                  },
                  t("toast.settingsSaved"),
                )
              }
            >
              {CURRENCY_OPTIONS.map((code) => (
                <option key={code} value={code}>
                  {code}
                </option>
              ))}
            </select>
          </div>
        </div>

        <div className="palex-card-row palex-card-row--stacked">
          <div className="palex-row-header-split">
            <div className="palex-field-info">
              <span className="palex-field-title">
                {t("settings.extensionsFields.currencyAutoRefreshTitle")}
              </span>
              <span className="palex-field-desc">
                {t("settings.extensionsFields.currencyAutoRefreshDesc")}
              </span>
            </div>
            <div className="palex-field-control">
              <button
                type="button"
                role="switch"
                aria-checked={ext.smartEval.currencyAutoRefresh}
                aria-label={t("settings.extensionsFields.currencyAutoRefreshTitle")}
                className="palex-switch-pill"
                onClick={() =>
                  void updateExt(
                    {
                      ...ext,
                      smartEval: {
                        ...ext.smartEval,
                        currencyAutoRefresh: !ext.smartEval.currencyAutoRefresh,
                      },
                    },
                    t("toast.settingsSaved"),
                  )
                }
              >
                <span className="palex-switch-track">
                  <span className="palex-switch-knob" />
                </span>
              </button>
              <button
                type="button"
                className="palex-btn palex-btn--sm"
                disabled={refreshingRates}
                onClick={() => void handleRefreshCurrency()}
              >
                <RefreshIcon size={13} />
                <span>
                  {refreshingRates
                    ? t("settings.extensionsFields.refreshingRates")
                    : t("settings.extensionsFields.refreshRatesButton")}
                </span>
              </button>
            </div>
          </div>

          {ratesResult && (
            <div
              className={`palex-sync-test-banner ${
                ratesResult.ok
                  ? "palex-sync-test-banner--ok"
                  : "palex-sync-test-banner--err"
              }`}
              role="status"
            >
              {ratesResult.ok ? <CheckIcon size={14} /> : <AlertCircleIcon size={14} />}
              <span className="ui-tabular">
                {`${ratesResult.source}: ${ratesResult.message}`}
              </span>
            </div>
          )}
        </div>
      </div>

      {/* 3. Dual-Mode Translator Card */}
      <div className="palex-card">
        <div className="palex-card-row">
          <div className="palex-ext-card-head">
            <span className="palex-nav-tile palex-tile--lilac">
              <TranslateIcon size={15} />
            </span>
            <div className="palex-field-info">
              <div className="palex-callout-head">
                <span className="palex-field-title">
                  {t("settings.extensionsFields.translatorTitle")}
                </span>
                <span className="palex-tag palex-tag--sage">
                  {t("settings.extensionsFields.translatorPrivacyTag")}
                </span>
              </div>
              <span className="palex-field-desc">
                {t("settings.extensionsFields.translatorDesc")}
              </span>
            </div>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.translator.enabled}
              aria-label={t("settings.extensionsFields.translatorTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    translator: { ...ext.translator, enabled: !ext.translator.enabled },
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

        <div className="palex-card-row">
          <div className="palex-field-info">
            <span className="palex-field-title">
              {t("settings.extensionsFields.translatorBackendTitle")}
            </span>
            <span className="palex-field-desc">
              {t("settings.extensionsFields.translatorBackendDesc")}
            </span>
          </div>
          <div className="palex-field-control">
            <SegmentedControl<TranslatorBackend>
              ariaLabel={t("settings.extensionsFields.translatorBackendTitle")}
              value={ext.translator.backend}
              onChange={handleTranslatorBackendChange}
              options={[
                {
                  value: "free",
                  label: t("settings.extensionsFields.translatorBackendFree"),
                },
                {
                  value: "openai_compatible",
                  label: t("settings.extensionsFields.translatorBackendOpenai"),
                },
                {
                  value: "deepl",
                  label: t("settings.extensionsFields.translatorBackendDeepl"),
                },
              ]}
            />
          </div>
        </div>

        <form className="palex-card-row palex-card-row--stacked" onSubmit={handleSaveTranslatorFields}>
          <div className="palex-ext-inline-grid">
            <div className="palex-field-info">
              <label htmlFor="palex-tr-trigger" className="palex-field-title">
                {t("settings.extensionsFields.triggerLabel")}
              </label>
              <input
                id="palex-tr-trigger"
                type="text"
                className="palex-input palex-input--mono palex-trigger-input"
                value={trTriggerDraft}
                onChange={(e) => setTrTriggerDraft(e.target.value)}
                spellCheck={false}
              />
            </div>

            <div className="palex-field-info">
              <label htmlFor="palex-tr-target-lang" className="palex-field-title">
                {t("settings.extensionsFields.translatorTargetLang")}
              </label>
              <select
                id="palex-tr-target-lang"
                className="palex-select"
                value={ext.translator.defaultTargetLang}
                onChange={(e) =>
                  void updateExt(
                    {
                      ...ext,
                      translator: {
                        ...ext.translator,
                        defaultTargetLang: e.target.value,
                      },
                    },
                    t("toast.settingsSaved"),
                  )
                }
              >
                {TARGET_LANG_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>
          </div>

          {ext.translator.backend === "openai_compatible" && (
            <div className="palex-ext-inline-grid">
              <div className="palex-field-info">
                <label htmlFor="palex-tr-base-url" className="palex-field-title">
                  {t("settings.extensionsFields.openaiBaseUrl")}
                </label>
                <input
                  id="palex-tr-base-url"
                  type="url"
                  className="palex-input palex-input--mono"
                  value={openaiBaseUrlDraft}
                  onChange={(e) => setOpenaiBaseUrlDraft(e.target.value)}
                  placeholder="https://api.openai.com/v1"
                  spellCheck={false}
                />
              </div>

              <div className="palex-field-info">
                <label htmlFor="palex-tr-model" className="palex-field-title">
                  {t("settings.extensionsFields.openaiModel")}
                </label>
                <input
                  id="palex-tr-model"
                  type="text"
                  className="palex-input palex-input--mono"
                  value={openaiModelDraft}
                  onChange={(e) => setOpenaiModelDraft(e.target.value)}
                  placeholder="gpt-4o-mini"
                  spellCheck={false}
                />
              </div>
            </div>
          )}

          {ext.translator.backend === "deepl" && (
            <div className="palex-row-header-split">
              <div className="palex-field-info">
                <span className="palex-field-title">
                  {t("settings.extensionsFields.deeplProTitle")}
                </span>
                <span className="palex-field-desc">
                  {t("settings.extensionsFields.deeplProDesc")}
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={ext.translator.deeplPro}
                aria-label={t("settings.extensionsFields.deeplProTitle")}
                className="palex-switch-pill"
                onClick={() =>
                  void updateExt(
                    {
                      ...ext,
                      translator: { ...ext.translator, deeplPro: !ext.translator.deeplPro },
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
          )}

          <div className="palex-row-header-split">
            <span className="palex-field-desc">
              {ext.translator.backend === "free"
                ? t("settings.extensionsFields.translatorFreeNote")
                : t("settings.extensionsFields.translatorKeychainNote")}
            </span>
            <button type="submit" className="palex-btn palex-btn--sm">
              {t("settings.syncFields.saveEndpointButton")}
            </button>
          </div>
        </form>

        {ext.translator.backend !== "free" && (
          <div className="palex-card-row palex-card-row--stacked">
            <div className="palex-callout-head">
              <label htmlFor="palex-tr-api-key" className="palex-field-title">
                {ext.translator.backend === "deepl"
                  ? t("settings.extensionsFields.deeplKeyTitle")
                  : t("settings.extensionsFields.openaiKeyTitle")}
              </label>
              <span
                className={`palex-tag ${
                  hasActiveTranslatorKey ? "palex-tag--sage" : "palex-tag--gray"
                }`}
              >
                <KeyIcon size={11} />
                <span>
                  {hasActiveTranslatorKey
                    ? t("settings.syncFields.tokenSaved")
                    : t("settings.syncFields.tokenMissing")}
                </span>
              </span>
            </div>

            <form
              className="palex-sync-token-form"
              onSubmit={(e) => void handleSaveTranslatorSecret(e)}
            >
              <input
                id="palex-tr-api-key"
                type="password"
                className="palex-input palex-input--mono"
                value={trKeyInput}
                onChange={(e) => {
                  setTrKeyInput(e.target.value);
                  if (trKeyError) setTrKeyError(null);
                }}
                placeholder={t("settings.extensionsFields.secretPlaceholder")}
                aria-label={t("settings.extensionsFields.translatorApiKeyLabel")}
                autoComplete="new-password"
                spellCheck={false}
              />
              <div className="palex-sync-token-actions">
                <button
                  type="submit"
                  className="palex-btn palex-btn--primary"
                  disabled={trKeyBusy || trKeyInput.trim().length === 0}
                >
                  {t("settings.extensionsFields.saveKeyButton")}
                </button>
                <button
                  type="button"
                  className="palex-btn palex-btn--danger"
                  disabled={trKeyBusy || !hasActiveTranslatorKey}
                  onClick={() => void handleClearTranslatorSecret()}
                >
                  {t("settings.extensionsFields.clearKeyButton")}
                </button>
              </div>
            </form>

            {trKeyError && (
              <div className="palex-sync-test-banner palex-sync-test-banner--err" role="alert">
                <AlertCircleIcon size={14} />
                <span>{trKeyError}</span>
              </div>
            )}
          </div>
        )}
      </div>

      {/* 4. Quick Shell & SSH Card */}
      <div className="palex-card">
        <div className="palex-card-row">
          <div className="palex-ext-card-head">
            <span className="palex-nav-tile palex-tile--peach">
              <TerminalIcon size={15} />
            </span>
            <div className="palex-field-info">
              <span className="palex-field-title">
                {t("settings.extensionsFields.shellTitle")}
              </span>
              <span className="palex-field-desc">
                {t("settings.extensionsFields.shellDesc")}
              </span>
            </div>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.shell.enabled}
              aria-label={t("settings.extensionsFields.shellTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    shell: { ...ext.shell, enabled: !ext.shell.enabled },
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

        <div className="palex-card-row">
          <div className="palex-field-info">
            <span className="palex-field-title">
              {t("settings.extensionsFields.shellConfirmTitle")}
            </span>
            <span className="palex-field-desc">
              {t("settings.extensionsFields.shellConfirmDesc")}
            </span>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.shell.confirmDestructive}
              aria-label={t("settings.extensionsFields.shellConfirmTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    shell: {
                      ...ext.shell,
                      confirmDestructive: !ext.shell.confirmDestructive,
                    },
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

        <div className="palex-card-row">
          <div className="palex-field-info">
            <span className="palex-field-title">
              {t("settings.extensionsFields.sshEnabledTitle")}
            </span>
            <span className="palex-field-desc">
              {t("settings.extensionsFields.sshEnabledDesc")}
            </span>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.shell.sshEnabled}
              aria-label={t("settings.extensionsFields.sshEnabledTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    shell: { ...ext.shell, sshEnabled: !ext.shell.sshEnabled },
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

        <form className="palex-card-row palex-card-row--stacked" onSubmit={handleSaveShellFields}>
          <div className="palex-ext-inline-grid">
            <div className="palex-field-info">
              <label htmlFor="palex-shell-trigger" className="palex-field-title">
                {t("settings.extensionsFields.triggerLabel")}
              </label>
              <input
                id="palex-shell-trigger"
                type="text"
                className="palex-input palex-input--mono palex-trigger-input"
                value={shellTriggerDraft}
                onChange={(e) => setShellTriggerDraft(e.target.value)}
                spellCheck={false}
              />
            </div>

            <div className="palex-field-info">
              <label htmlFor="palex-preferred-terminal" className="palex-field-title">
                {t("settings.extensionsFields.preferredTerminalTitle")}
              </label>
              <div className="palex-sync-input-row">
                <input
                  id="palex-preferred-terminal"
                  type="text"
                  className="palex-input palex-input--mono"
                  value={preferredTermDraft}
                  onChange={(e) => setPreferredTermDraft(e.target.value)}
                  placeholder={t("settings.extensionsFields.preferredTerminalPlaceholder")}
                  spellCheck={false}
                />
                <button type="submit" className="palex-btn palex-btn--sm">
                  {t("settings.syncFields.saveEndpointButton")}
                </button>
              </div>
            </div>
          </div>
        </form>
      </div>

      {/* 5. Web Quicklinks Card */}
      <div className="palex-card">
        <div className="palex-card-row">
          <div className="palex-ext-card-head">
            <span className="palex-nav-tile palex-tile--sky">
              <GlobeIcon size={15} />
            </span>
            <div className="palex-field-info">
              <span className="palex-field-title">
                {t("settings.extensionsFields.quicklinksTitle")}
              </span>
              <span className="palex-field-desc">
                {t("settings.extensionsFields.quicklinksDesc")}
              </span>
            </div>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.quicklinks.enabled}
              aria-label={t("settings.extensionsFields.quicklinksTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    quicklinks: { ...ext.quicklinks, enabled: !ext.quicklinks.enabled },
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

        <div className="palex-card-row palex-card-row--stacked">
          <ul className="palex-quicklink-list" aria-label={t("settings.extensionsFields.quicklinksTitle")}>
            {ext.quicklinks.items.map((item) => (
              <li key={item.id} className="palex-quicklink-row">
                <span className="palex-tag palex-tag--sky palex-quicklink-kw">
                  {item.keyword}
                </span>
                <span className="palex-quicklink-title">{item.title}</span>
                <span className="palex-quicklink-url">{item.urlTemplate}</span>
                <button
                  type="button"
                  className="palex-icon-btn palex-icon-btn--danger"
                  aria-label={t("settings.extensionsFields.removeQuicklink", {
                    keyword: item.keyword,
                  })}
                  onClick={() => handleRemoveQuicklink(item)}
                >
                  <CloseIcon size={13} />
                </button>
              </li>
            ))}
          </ul>

          <form className="palex-quicklink-form" onSubmit={handleAddQuicklink}>
            <input
              type="text"
              className="palex-input palex-input--mono palex-quicklink-kw-input"
              value={qlKeyword}
              onChange={(e) => {
                setQlKeyword(e.target.value);
                if (qlError) setQlError(null);
              }}
              placeholder={t("settings.extensionsFields.quicklinkKeywordPlaceholder")}
              aria-label={t("settings.extensionsFields.quicklinkKeywordPlaceholder")}
              spellCheck={false}
            />
            <input
              type="text"
              className="palex-input palex-quicklink-title-input"
              value={qlTitle}
              onChange={(e) => {
                setQlTitle(e.target.value);
                if (qlError) setQlError(null);
              }}
              placeholder={t("settings.extensionsFields.quicklinkTitlePlaceholder")}
              aria-label={t("settings.extensionsFields.quicklinkTitlePlaceholder")}
            />
            <input
              type="text"
              className="palex-input palex-input--mono"
              value={qlUrl}
              onChange={(e) => {
                setQlUrl(e.target.value);
                if (qlError) setQlError(null);
              }}
              placeholder={t("settings.extensionsFields.quicklinkUrlPlaceholder")}
              aria-label={t("settings.extensionsFields.quicklinkUrlPlaceholder")}
              autoComplete="off"
              spellCheck={false}
            />
            <button type="submit" className="palex-btn palex-btn--primary">
              <PlusIcon size={13} />
              <span>{t("settings.extensionsFields.addQuicklinkButton")}</span>
            </button>
          </form>

          {qlError && (
            <div className="palex-sync-test-banner palex-sync-test-banner--err" role="alert">
              <AlertCircleIcon size={14} />
              <span>{qlError}</span>
            </div>
          )}
        </div>
      </div>

      {/* 6. System Actions & Dev Utils Card */}
      <div className="palex-card">
        <div className="palex-card-row">
          <div className="palex-ext-card-head">
            <span className="palex-nav-tile palex-tile--sand">
              <CodeIcon size={15} />
            </span>
            <div className="palex-field-info">
              <span className="palex-field-title">
                {t("settings.extensionsFields.systemActionsTitle")}
              </span>
              <span className="palex-field-desc">
                {t("settings.extensionsFields.systemActionsDesc")}
              </span>
            </div>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.systemActionsEnabled}
              aria-label={t("settings.extensionsFields.systemActionsTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    systemActionsEnabled: !ext.systemActionsEnabled,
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

        <div className="palex-card-row">
          <div className="palex-field-info">
            <span className="palex-field-title">
              {t("settings.extensionsFields.devUtilsTitle")}
            </span>
            <span className="palex-field-desc">
              {t("settings.extensionsFields.devUtilsDesc")}
            </span>
          </div>
          <div className="palex-field-control">
            <button
              type="button"
              role="switch"
              aria-checked={ext.devUtilsEnabled}
              aria-label={t("settings.extensionsFields.devUtilsTitle")}
              className="palex-switch-pill"
              onClick={() =>
                void updateExt(
                  {
                    ...ext,
                    devUtilsEnabled: !ext.devUtilsEnabled,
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

      {/* 7. Tier 2 External Plugins Card */}
      <div className="palex-card">
        <div className="palex-card-row palex-card-row--stacked">
          <div className="palex-row-header-split">
            <div className="palex-ext-card-head">
              <span className="palex-nav-tile palex-tile--sage">
                <PuzzleIcon size={15} />
              </span>
              <div className="palex-field-info">
                <span className="palex-field-title">
                  {t("settings.extensionsFields.externalPluginsTitle")}
                </span>
                <span className="palex-field-desc">
                  {t("settings.extensionsFields.externalPluginsDesc")}
                </span>
              </div>
            </div>
            <button
              type="button"
              className="palex-btn palex-btn--sm"
              disabled={loadingExtensions}
              onClick={() => {
                void loadExtensionsList(true).then(() => {
                  onNotify(t("toast.extensionsRefreshed"));
                });
              }}
            >
              <RefreshIcon size={13} />
              <span>{t("settings.extensionsFields.reloadPluginsButton")}</span>
            </button>
          </div>

          {externalPlugins.length === 0 ? (
            <div className="palex-lan-empty" role="status">
              <span className="palex-nav-tile palex-tile--gray">
                <PuzzleIcon size={15} />
              </span>
              <span className="palex-lan-empty-text">
                {t("settings.extensionsFields.externalPluginsEmpty")}
              </span>
            </div>
          ) : (
            <div className="palex-plugin-list">
              {externalPlugins.map((plugin) => (
                <div key={plugin.id} className="palex-plugin-card">
                  <div className="palex-plugin-card-head">
                    <div className="palex-field-info">
                      <div className="palex-callout-head">
                        <span className="palex-field-title">{plugin.name}</span>
                        <span className="palex-tag palex-tag--gray ui-tabular">
                          v{plugin.version}
                        </span>
                        <span className={`palex-tag ${healthTagClass(plugin.health)}`}>
                          {plugin.healthMessage || plugin.health}
                        </span>
                      </div>
                      <span className="palex-field-desc">{plugin.description}</span>
                      <div className="palex-plugin-meta-chips">
                        {plugin.triggers.map((tr) => (
                          <span key={tr} className="palex-kbd">
                            {tr}
                          </span>
                        ))}
                        {plugin.permissions.map((perm) => (
                          <span key={perm} className="palex-tag palex-tag--sand">
                            {perm}
                          </span>
                        ))}
                      </div>
                    </div>

                    <button
                      type="button"
                      role="switch"
                      aria-checked={plugin.enabled}
                      aria-label={t("settings.extensionsFields.togglePlugin", {
                        name: plugin.name,
                      })}
                      className="palex-switch-pill"
                      onClick={() => void handleToggleExternalPlugin(plugin)}
                    >
                      <span className="palex-switch-track">
                        <span className="palex-switch-knob" />
                      </span>
                    </button>
                  </div>

                  {plugin.settingsSchema.length > 0 && (
                    <div className="palex-plugin-schema">
                      {plugin.settingsSchema.map((field) =>
                        renderSchemaField(plugin, field),
                      )}
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
    </>
  );
}
