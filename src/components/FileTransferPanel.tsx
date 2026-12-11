import { useEffect, useMemo, useState } from "react";
import { formatByteSize, formatRelativeTime } from "../lib/format";
import { useI18n } from "../lib/i18n";
import {
  cancelFileTransfer,
  clearFinishedTransfers,
  copyTransferFilesToClipboard,
  openTransferFile,
  openTransferReceiveDir,
  pickFilesToSend,
  pullTransferFile,
  revealTransferFile,
  sendFiles,
} from "../lib/ipc";
import type {
  FileRefPayloadDto,
  FileTransferDto,
  SyncStatusDto,
  TransferStatus,
} from "../types/ipc";
import { platformTagClass } from "./ClipboardPreviewPane";
import {
  AlertCircleIcon,
  ArrowLeftIcon,
  CloseIcon,
  CopyIcon,
  DownloadIcon,
  ExternalLinkIcon,
  FileIcon,
  FolderIcon,
  PlusIcon,
  SendIcon,
  TrashIcon,
  UploadIcon,
} from "./Icons";

export function parseFileRefPayload(inlineText?: string | null): FileRefPayloadDto | null {
  if (!inlineText) return null;
  const trimmed = inlineText.trim();
  if (!trimmed.startsWith("{")) return null;
  try {
    const parsed = JSON.parse(trimmed) as Partial<FileRefPayloadDto>;
    if (
      typeof parsed.transferId === "string" &&
      parsed.transferId.length > 0 &&
      Array.isArray(parsed.files)
    ) {
      return {
        version: typeof parsed.version === "number" ? parsed.version : 1,
        transferId: parsed.transferId,
        sourceMode: parsed.sourceMode ?? "clipboard_pull",
        files: parsed.files,
        totalBytes: typeof parsed.totalBytes === "number" ? parsed.totalBytes : 0,
      };
    }
  } catch {
    return null;
  }
  return null;
}

export function extractBasename(fullPath: string): string {
  const cleaned = fullPath.replace(/[\\/]+$/, "");
  const parts = cleaned.split(/[\\/]/);
  return parts[parts.length - 1] || fullPath;
}

export function formatTransferSpeed(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return "";
  return `${formatByteSize(bytesPerSec)}/s`;
}

function formatErrorMessage(err: unknown, fallback: string): string {
  if (typeof err === "string" && err.trim().length > 0) {
    return err.trim();
  }
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message.trim();
  }
  return fallback;
}

function isTransferActive(status: TransferStatus): boolean {
  return status === "queued" || status === "offering" || status === "transferring";
}

function isTransferTerminal(status: TransferStatus): boolean {
  return status === "completed" || status === "failed" || status === "cancelled";
}

interface FileTransferPanelProps {
  transfers: FileTransferDto[];
  stagedPaths: string[];
  syncStatus: SyncStatusDto;
  onUpdateStagedPaths: (next: string[]) => void;
  onTransfersChanged: (next: FileTransferDto[]) => void;
  onUpsertTransfer: (dto: FileTransferDto) => void;
  onClose: () => void;
  onOpenSyncSettings: () => void;
  onNotify: (message: string) => void;
}

export function FileTransferPanel({
  transfers,
  stagedPaths,
  syncStatus,
  onUpdateStagedPaths,
  onTransfersChanged,
  onUpsertTransfer,
  onClose,
  onOpenSyncSettings,
  onNotify,
}: FileTransferPanelProps) {
  const { t } = useI18n();
  const [selectedPeerId, setSelectedPeerId] = useState<string>("");
  const [sending, setSending] = useState(false);
  const [busyTransferId, setBusyTransferId] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const connectedPeers = useMemo(
    () => syncStatus.peers.filter((peer) => peer.connected),
    [syncStatus.peers],
  );

  useEffect(() => {
    if (connectedPeers.length === 0) {
      setSelectedPeerId("");
      return;
    }
    if (!connectedPeers.some((p) => p.deviceId === selectedPeerId)) {
      setSelectedPeerId(connectedPeers[0].deviceId);
    }
  }, [connectedPeers, selectedPeerId]);

  const isLanMode = (syncStatus.mode ?? "relay") === "lan_p2p";
  const canTransmit =
    syncStatus.state === "connected" && (!isLanMode || connectedPeers.length > 0);
  const hasFinished = transfers.some((item) => isTransferTerminal(item.status));

  const handlePickFiles = async () => {
    setErrorMsg(null);
    try {
      const picked = await pickFilesToSend();
      if (picked.length > 0) {
        const merged = Array.from(new Set([...stagedPaths, ...picked]));
        onUpdateStagedPaths(merged);
      }
    } catch (err) {
      setErrorMsg(formatErrorMessage(err, t("transfer.errors.pickFailed")));
    }
  };

  const handleRemoveStaged = (pathToRemove: string) => {
    onUpdateStagedPaths(stagedPaths.filter((p) => p !== pathToRemove));
  };

  const handleSendNow = async () => {
    if (stagedPaths.length === 0 || sending) return;
    setSending(true);
    setErrorMsg(null);
    try {
      const targetPeer = isLanMode && selectedPeerId ? selectedPeerId : null;
      const dto = await sendFiles(stagedPaths, targetPeer);
      onUpsertTransfer(dto);
      onUpdateStagedPaths([]);
      if ((dto.skippedDirectories ?? 0) > 0) {
        onNotify(
          t("transfer.toasts.sentWithSkippedDirs", {
            count: dto.files.length,
            skipped: dto.skippedDirectories ?? 0,
          }),
        );
      } else {
        onNotify(t("transfer.toasts.sendStarted", { count: dto.files.length }));
      }
    } catch (err) {
      setErrorMsg(formatErrorMessage(err, t("transfer.errors.sendFailed")));
    } finally {
      setSending(false);
    }
  };

  const handlePull = async (transferId: string) => {
    if (busyTransferId) return;
    setBusyTransferId(transferId);
    setErrorMsg(null);
    try {
      const dto = await pullTransferFile(transferId);
      onUpsertTransfer(dto);
      onNotify(t("transfer.toasts.pullStarted"));
    } catch (err) {
      setErrorMsg(formatErrorMessage(err, t("transfer.errors.pullFailed")));
    } finally {
      setBusyTransferId(null);
    }
  };

  const handleCancel = async (transferId: string) => {
    if (busyTransferId) return;
    setBusyTransferId(transferId);
    setErrorMsg(null);
    try {
      const dto = await cancelFileTransfer(transferId);
      onUpsertTransfer(dto);
      onNotify(t("transfer.toasts.cancelled"));
    } catch (err) {
      setErrorMsg(formatErrorMessage(err, t("transfer.errors.cancelFailed")));
    } finally {
      setBusyTransferId(null);
    }
  };

  const handleCopyFiles = async (transferId: string) => {
    setErrorMsg(null);
    try {
      const count = await copyTransferFilesToClipboard(transferId);
      onNotify(t("transfer.toasts.copiedFiles", { count }));
    } catch (err) {
      setErrorMsg(formatErrorMessage(err, t("transfer.errors.copyFailed")));
    }
  };

  const handleOpenFile = async (transferId: string) => {
    setErrorMsg(null);
    try {
      await openTransferFile(transferId, 0);
    } catch (err) {
      setErrorMsg(formatErrorMessage(err, t("transfer.errors.openFailed")));
    }
  };

  const handleRevealFile = async (transferId: string) => {
    setErrorMsg(null);
    try {
      await revealTransferFile(transferId, 0);
    } catch (err) {
      setErrorMsg(formatErrorMessage(err, t("transfer.errors.revealFailed")));
    }
  };

  const handleOpenReceiveDir = async () => {
    setErrorMsg(null);
    try {
      await openTransferReceiveDir();
    } catch (err) {
      setErrorMsg(formatErrorMessage(err, t("transfer.errors.openFolderFailed")));
    }
  };

  const handleClearFinished = async () => {
    try {
      const next = await clearFinishedTransfers();
      onTransfersChanged(next);
    } catch {
      // Ignore transient clear error.
    }
  };

  const statusBadgeFor = (item: FileTransferDto): { label: string; tagClass: string } => {
    switch (item.status) {
      case "queued":
      case "offering":
        return { label: t("transfer.status.offering"), tagClass: "palex-tag--butter" };
      case "transferring":
        return {
          label:
            item.direction === "send"
              ? t("transfer.status.sending")
              : t("transfer.status.receiving"),
          tagClass: "palex-tag--sky",
        };
      case "available_to_pull":
        return { label: t("transfer.status.availableToPull"), tagClass: "palex-tag--lilac" };
      case "completed":
        return {
          label:
            item.direction === "send"
              ? t("transfer.status.sent")
              : t("transfer.status.saved"),
          tagClass: "palex-tag--sage",
        };
      case "cancelled":
        return { label: t("transfer.status.cancelled"), tagClass: "palex-tag--gray" };
      case "failed":
      default:
        return { label: t("transfer.status.failed"), tagClass: "palex-tag--rose" };
    }
  };

  const transportBadge = (() => {
    if (syncStatus.state !== "connected") {
      return { label: t("transfer.transportOffline"), tagClass: "palex-tag--gray" };
    }
    if (isLanMode) {
      return {
        label: t("transfer.transportLan", { count: connectedPeers.length }),
        tagClass: "palex-tag--sage",
      };
    }
    return { label: t("transfer.transportRelay"), tagClass: "palex-tag--sky" };
  })();

  return (
    <section
      className="palex-transfer-panel"
      aria-label={t("transfer.panelTitle")}
      onKeyDown={(e) => {
        if (e.key === "Enter" && !e.shiftKey && stagedPaths.length > 0 && canTransmit && !sending) {
          e.preventDefault();
          void handleSendNow();
        }
      }}
    >
      <header className="palex-transfer-header">
        <div className="palex-transfer-header-left">
          <button
            type="button"
            className="palex-icon-btn"
            aria-label={t("transfer.backToSearch")}
            title={t("transfer.backToSearch")}
            onClick={onClose}
          >
            <ArrowLeftIcon size={14} />
          </button>
          <span className="palex-transfer-title">{t("transfer.panelTitle")}</span>
          <span className={`palex-tag ${transportBadge.tagClass}`}>{transportBadge.label}</span>
        </div>

        <div className="palex-transfer-header-actions">
          {stagedPaths.length > 0 && (
            <button
              type="button"
              className="palex-btn palex-btn--sm"
              onClick={() => void handlePickFiles()}
            >
              <PlusIcon size={13} />
              <span>{t("transfer.pickFiles")}</span>
            </button>
          )}
          <button
            type="button"
            className="palex-icon-btn"
            aria-label={t("transfer.openReceiveDir")}
            title={t("transfer.openReceiveDir")}
            onClick={() => void handleOpenReceiveDir()}
          >
            <FolderIcon size={14} />
          </button>
        </div>
      </header>

      <div className="palex-transfer-body">
        {errorMsg && (
          <div className="palex-transfer-error" role="alert">
            <AlertCircleIcon size={14} />
            <span>{errorMsg}</span>
          </div>
        )}

        {!canTransmit && (
          <div className="palex-transfer-notice">
            <span>{t("transfer.offlineHint")}</span>
            <button
              type="button"
              className="palex-btn palex-btn--sm"
              onClick={onOpenSyncSettings}
            >
              {t("transfer.configureSync")}
            </button>
          </div>
        )}

        {stagedPaths.length > 0 ? (
          <div className="palex-transfer-composer">
            <div className="palex-transfer-composer-head">
              <span className="palex-transfer-section-label">
                {t("transfer.readyToSend", { count: stagedPaths.length })}
              </span>
              <button
                type="button"
                className="palex-btn palex-btn--sm"
                onClick={() => onUpdateStagedPaths([])}
              >
                {t("transfer.clearQueue")}
              </button>
            </div>

            <div className="palex-transfer-staged-list">
              {stagedPaths.map((filePath) => (
                <span
                  key={filePath}
                  className="palex-transfer-staged-chip"
                  title={filePath}
                >
                  <FileIcon size={12} />
                  <span className="palex-transfer-staged-name">
                    {extractBasename(filePath)}
                  </span>
                  <button
                    type="button"
                    className="palex-chip-remove"
                    aria-label={t("transfer.removeFile", {
                      name: extractBasename(filePath),
                    })}
                    onClick={() => handleRemoveStaged(filePath)}
                  >
                    <CloseIcon size={11} />
                  </button>
                </span>
              ))}
            </div>

            {isLanMode && connectedPeers.length > 0 && (
              <div className="palex-transfer-peers-row">
                <span className="palex-transfer-peer-label">{t("transfer.targetDevice")}</span>
                <div className="palex-transfer-peer-pills" role="radiogroup">
                  {connectedPeers.map((peer) => {
                    const active = selectedPeerId === peer.deviceId;
                    return (
                      <button
                        key={peer.deviceId}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        className={`palex-transfer-peer-pill${
                          active ? " palex-transfer-peer-pill--active" : ""
                        }`}
                        onClick={() => setSelectedPeerId(peer.deviceId)}
                      >
                        <span
                          className="palex-status-dot palex-status-dot--connected"
                          aria-hidden="true"
                        />
                        <span>{peer.deviceId}</span>
                        <span className={`palex-tag ${platformTagClass(peer.platform)}`}>
                          {t(`palette.platforms.${peer.platform}`)}
                        </span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}

            <div className="palex-transfer-composer-footer">
              <span className="palex-transfer-channel-note">
                {isLanMode ? t("transfer.lanUnlimitedHint") : t("transfer.relayLimitHint")}
              </span>
              <button
                type="button"
                className="palex-btn palex-btn--sm palex-btn--primary"
                disabled={sending || !canTransmit}
                onClick={() => void handleSendNow()}
              >
                <SendIcon size={13} />
                <span>
                  {sending ? t("transfer.sendingNow") : t("transfer.sendNow")}
                </span>
              </button>
            </div>
          </div>
        ) : (
          <div className="palex-transfer-drop-cta">
            <span className="palex-nav-tile palex-tile--peach" aria-hidden="true">
              <UploadIcon size={15} />
            </span>
            <div className="palex-transfer-drop-copy">
              <span className="palex-transfer-drop-title">{t("transfer.dropHintTitle")}</span>
              <span className="palex-transfer-drop-desc">{t("transfer.dropHintDesc")}</span>
            </div>
            <button
              type="button"
              className="palex-btn palex-btn--sm palex-btn--primary"
              onClick={() => void handlePickFiles()}
            >
              <SendIcon size={13} />
              <span>{t("transfer.pickFiles")}</span>
            </button>
          </div>
        )}

        <div className="palex-transfer-list-section">
          <div className="palex-transfer-list-head">
            <span className="palex-transfer-section-label">
              {t("transfer.recentTitle")}
            </span>
            {hasFinished && (
              <button
                type="button"
                className="palex-transfer-clear-btn"
                onClick={() => void handleClearFinished()}
              >
                <TrashIcon size={12} />
                <span>{t("transfer.clearFinished")}</span>
              </button>
            )}
          </div>

          {transfers.length === 0 ? (
            <div className="palex-transfer-empty" role="status">
              <span>{t("transfer.emptyHistory")}</span>
            </div>
          ) : (
            <ul className="palex-transfer-list" aria-label={t("transfer.recentTitle")}>
              {transfers.map((item) => {
                const badge = statusBadgeFor(item);
                const active = isTransferActive(item.status);
                const firstFile = item.files[0];
                const extraCount = Math.max(0, item.files.length - 1);
                const percent =
                  item.totalBytes > 0
                    ? Math.min(100, Math.round((item.transferredBytes / item.totalBytes) * 100))
                    : item.status === "completed"
                      ? 100
                      : 0;
                const speedText = formatTransferSpeed(item.speedBytesPerSec);
                const hasLocal = item.files.some((f) => Boolean(f.localPath));
                const relative = formatRelativeTime(item.updatedAtMs, {
                  justNow: t("time.justNow"),
                  minutesAgo: (n) => t("time.minutesAgo", { n }),
                  hoursAgo: (n) => t("time.hoursAgo", { n }),
                  daysAgo: (n) => t("time.daysAgo", { n }),
                });

                return (
                  <li key={item.transferId} className="palex-transfer-row">
                    <span
                      className={`palex-row-icon ${
                        item.direction === "send" ? "palex-tile--peach" : "palex-tile--teal"
                      }`}
                      aria-hidden="true"
                    >
                      {item.direction === "send" ? (
                        <UploadIcon size={15} />
                      ) : (
                        <DownloadIcon size={15} />
                      )}
                    </span>

                    <div className="palex-transfer-row-main">
                      <div className="palex-transfer-row-top">
                        <span className="palex-transfer-row-name">
                          {firstFile?.fileName || item.transferId}
                        </span>
                        {extraCount > 0 && (
                          <span className="palex-tag palex-tag--sand ui-tabular">
                            +{extraCount}
                          </span>
                        )}
                        <span className={`palex-tag ${badge.tagClass}`}>{badge.label}</span>
                      </div>

                      <div className="palex-transfer-row-meta ui-tabular">
                        <span>{formatByteSize(item.totalBytes)}</span>
                        <span aria-hidden="true">-</span>
                        <span>{item.peerDeviceId}</span>
                        <span aria-hidden="true">-</span>
                        <span>
                          {item.channel === "lan_p2p"
                            ? t("transfer.channelLan")
                            : t("transfer.channelRelay")}
                        </span>
                        <span aria-hidden="true">-</span>
                        <span>{relative}</span>
                      </div>

                      {active && (
                        <div className="palex-transfer-progress">
                          <div
                            className="palex-update-progress-track"
                            role="progressbar"
                            aria-valuemin={0}
                            aria-valuemax={100}
                            aria-valuenow={percent}
                          >
                            <div
                              className="palex-update-progress-fill"
                              style={{ width: `${Math.max(4, percent)}%` }}
                            />
                          </div>
                          <span className="palex-transfer-progress-meta ui-tabular">
                            {`${formatByteSize(item.transferredBytes)} / ${formatByteSize(item.totalBytes)} (${percent}%)${
                              speedText ? ` - ${speedText}` : ""
                            }`}
                          </span>
                        </div>
                      )}

                      {item.status === "failed" && item.error && (
                        <span className="palex-transfer-row-error">{item.error}</span>
                      )}
                    </div>

                    <div className="palex-transfer-row-actions">
                      {active && (
                        <button
                          type="button"
                          className="palex-btn palex-btn--sm"
                          disabled={busyTransferId === item.transferId}
                          onClick={() => void handleCancel(item.transferId)}
                        >
                          {t("transfer.actions.cancel")}
                        </button>
                      )}
                      {item.status === "available_to_pull" && (
                        <button
                          type="button"
                          className="palex-btn palex-btn--sm palex-btn--primary"
                          disabled={busyTransferId === item.transferId}
                          onClick={() => void handlePull(item.transferId)}
                        >
                          <DownloadIcon size={12} />
                          <span>{t("transfer.actions.pull")}</span>
                        </button>
                      )}
                      {item.status === "completed" && hasLocal && (
                        <>
                          <button
                            type="button"
                            className="palex-icon-btn"
                            aria-label={t("transfer.actions.open")}
                            title={t("transfer.actions.open")}
                            onClick={() => void handleOpenFile(item.transferId)}
                          >
                            <ExternalLinkIcon size={13} />
                          </button>
                          <button
                            type="button"
                            className="palex-icon-btn"
                            aria-label={t("transfer.actions.reveal")}
                            title={t("transfer.actions.reveal")}
                            onClick={() => void handleRevealFile(item.transferId)}
                          >
                            <FolderIcon size={13} />
                          </button>
                          <button
                            type="button"
                            className="palex-icon-btn"
                            aria-label={t("transfer.actions.copyFiles")}
                            title={t("transfer.actions.copyFiles")}
                            onClick={() => void handleCopyFiles(item.transferId)}
                          >
                            <CopyIcon size={13} />
                          </button>
                        </>
                      )}
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </div>
    </section>
  );
}
