import { useEffect, useState, type FormEvent } from "react";
import { useI18n } from "../lib/i18n";
import { openTransferReceiveDir } from "../lib/ipc";
import { normalizeFileTransferSettings } from "../lib/settingsDefaults";
import type { AppSettings, FileTransferSettings } from "../types/ipc";
import { FolderIcon, SendIcon } from "./Icons";
import { SegmentedControl } from "./SegmentedControl";

interface FileTransferSettingsSectionProps {
  settings: AppSettings;
  onUpdateSettings: (next: AppSettings, toastMessage?: string) => Promise<void>;
  onNotify: (message: string) => void;
}

const AUTO_PULL_PRESETS = ["0", "25", "50", "100", "200"] as const;

function formatIpcError(err: unknown, fallback: string): string {
  if (typeof err === "string" && err.trim().length > 0) {
    return err.trim();
  }
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message.trim();
  }
  return fallback;
}

export function FileTransferSettingsSection({
  settings,
  onUpdateSettings,
  onNotify,
}: FileTransferSettingsSectionProps) {
  const { t } = useI18n();
  const ft: FileTransferSettings = normalizeFileTransferSettings(settings.fileTransfer);
  const [receiveDirDraft, setReceiveDirDraft] = useState(ft.receiveDir);

  useEffect(() => {
    setReceiveDirDraft(ft.receiveDir);
  }, [ft.receiveDir]);

  const updateFileTransfer = (patch: Partial<FileTransferSettings>) => {
    const nextFt: FileTransferSettings = { ...ft, ...patch };
    void onUpdateSettings(
      { ...settings, fileTransfer: nextFt },
      t("toast.settingsSaved"),
    );
  };

  const handleSaveReceiveDir = (event: FormEvent) => {
    event.preventDefault();
    updateFileTransfer({ receiveDir: receiveDirDraft.trim() });
  };

  const handleOpenReceiveDir = async () => {
    try {
      await openTransferReceiveDir();
    } catch (err) {
      onNotify(formatIpcError(err, t("transfer.errors.openFolderFailed")));
    }
  };

  const selectedAutoPullValue = AUTO_PULL_PRESETS.includes(
    String(ft.clipboardAutoPullMaxMb) as (typeof AUTO_PULL_PRESETS)[number],
  )
    ? String(ft.clipboardAutoPullMaxMb)
    : "50";

  return (
    <div className="palex-card" aria-label={t("settings.fileTransfer.cardTitle")}>
      <div className="palex-card-row">
        <div className="palex-ext-card-head">
          <span className="palex-nav-tile palex-tile--peach" aria-hidden="true">
            <SendIcon size={15} />
          </span>
          <div className="palex-field-info">
            <span className="palex-field-title">
              {t("settings.fileTransfer.cardTitle")}
            </span>
            <span className="palex-field-desc">
              {t("settings.fileTransfer.cardDesc")}
            </span>
          </div>
        </div>
        <div className="palex-field-control">
          <button
            type="button"
            role="switch"
            aria-checked={ft.enabled}
            aria-label={t("settings.fileTransfer.cardTitle")}
            className="palex-switch-pill"
            onClick={() => updateFileTransfer({ enabled: !ft.enabled })}
          >
            <span className="palex-switch-track">
              <span className="palex-switch-knob" />
            </span>
          </button>
        </div>
      </div>

      <form className="palex-card-row palex-card-row--stacked" onSubmit={handleSaveReceiveDir}>
        <div className="palex-field-info">
          <label htmlFor="palex-receive-dir" className="palex-field-title">
            {t("settings.fileTransfer.receiveDirTitle")}
          </label>
          <span className="palex-field-desc">
            {t("settings.fileTransfer.receiveDirDesc")}
          </span>
        </div>
        <div className="palex-denylist-form">
          <input
            id="palex-receive-dir"
            type="text"
            className="palex-input palex-input--mono"
            value={receiveDirDraft}
            onChange={(e) => setReceiveDirDraft(e.target.value)}
            placeholder={t("settings.fileTransfer.receiveDirPlaceholder")}
            aria-label={t("settings.fileTransfer.receiveDirTitle")}
            autoComplete="off"
            spellCheck={false}
          />
          <button
            type="submit"
            className="palex-btn palex-btn--sm"
            disabled={receiveDirDraft.trim() === ft.receiveDir}
          >
            {t("settings.syncFields.saveEndpointButton")}
          </button>
          <button
            type="button"
            className="palex-btn palex-btn--sm"
            onClick={() => void handleOpenReceiveDir()}
          >
            <FolderIcon size={13} />
            <span>{t("settings.fileTransfer.openFolderButton")}</span>
          </button>
        </div>
      </form>

      <div className="palex-card-row">
        <div className="palex-field-info">
          <span className="palex-field-title">
            {t("settings.fileTransfer.clipboardFileSyncTitle")}
          </span>
          <span className="palex-field-desc">
            {t("settings.fileTransfer.clipboardFileSyncDesc")}
          </span>
        </div>
        <div className="palex-field-control">
          <button
            type="button"
            role="switch"
            aria-checked={ft.clipboardFileSyncEnabled}
            aria-label={t("settings.fileTransfer.clipboardFileSyncTitle")}
            className="palex-switch-pill"
            onClick={() =>
              updateFileTransfer({
                clipboardFileSyncEnabled: !ft.clipboardFileSyncEnabled,
              })
            }
          >
            <span className="palex-switch-track">
              <span className="palex-switch-knob" />
            </span>
          </button>
        </div>
      </div>

      {ft.clipboardFileSyncEnabled && (
        <div className="palex-card-row">
          <div className="palex-field-info">
            <span className="palex-field-title">
              {t("settings.fileTransfer.autoPullMaxTitle")}
            </span>
            <span className="palex-field-desc">
              {t("settings.fileTransfer.autoPullMaxDesc")}
            </span>
          </div>
          <div className="palex-field-control">
            <SegmentedControl<string>
              ariaLabel={t("settings.fileTransfer.autoPullMaxTitle")}
              compact
              value={selectedAutoPullValue}
              onChange={(nextVal) =>
                updateFileTransfer({ clipboardAutoPullMaxMb: Number(nextVal) })
              }
              options={AUTO_PULL_PRESETS.map((mb) => ({
                value: mb,
                label:
                  mb === "0"
                    ? t("settings.fileTransfer.autoPullManualOnly")
                    : t("settings.fileTransfer.autoPullMbOption", { mb }),
              }))}
            />
          </div>
        </div>
      )}

      <div className="palex-card-row">
        <div className="palex-field-info">
          <span className="palex-field-title">
            {t("settings.fileTransfer.autoAcceptTitle")}
          </span>
          <span className="palex-field-desc">
            {t("settings.fileTransfer.autoAcceptDesc")}
          </span>
        </div>
        <div className="palex-field-control">
          <button
            type="button"
            role="switch"
            aria-checked={ft.autoAcceptFromPaired}
            aria-label={t("settings.fileTransfer.autoAcceptTitle")}
            className="palex-switch-pill"
            onClick={() =>
              updateFileTransfer({ autoAcceptFromPaired: !ft.autoAcceptFromPaired })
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
            {t("settings.fileTransfer.modifyClipboardTitle")}
          </span>
          <span className="palex-field-desc">
            {t("settings.fileTransfer.modifyClipboardDesc")}
          </span>
        </div>
        <div className="palex-field-control">
          <button
            type="button"
            role="switch"
            aria-checked={ft.modifyClipboardOnReceive}
            aria-label={t("settings.fileTransfer.modifyClipboardTitle")}
            className="palex-switch-pill"
            onClick={() =>
              updateFileTransfer({
                modifyClipboardOnReceive: !ft.modifyClipboardOnReceive,
              })
            }
          >
            <span className="palex-switch-track">
              <span className="palex-switch-knob" />
            </span>
          </button>
        </div>
      </div>
    </div>
  );
}
