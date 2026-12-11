import {
  formatByteSize,
  formatRelativeTime,
  formatShortDigest,
  isCodeOrUrlText,
} from "../lib/format";
import { useI18n } from "../lib/i18n";
import { resolveIconSrc } from "../lib/ipc";
import type { ClipboardEntryDto, OriginPlatform } from "../types/ipc";
import { parseFileRefPayload } from "./FileTransferPanel";
import {
  CopyIcon,
  DownloadIcon,
  ExternalLinkIcon,
  FileIcon,
  FolderIcon,
  PinFilledIcon,
  PinIcon,
  TrashIcon,
} from "./Icons";

export function platformTagClass(platform: OriginPlatform): string {
  switch (platform) {
    case "macos":
      return "palex-tag--sky";
    case "windows":
      return "palex-tag--lilac";
    case "ios":
      return "palex-tag--peach";
    case "linux":
      return "palex-tag--gray";
  }
}

interface ClipboardPreviewPaneProps {
  clip: ClipboardEntryDto;
  onPin: (id: string) => void;
  onCopy: (id: string) => void;
  onDelete: (id: string) => void;
  onPullFileRef?: (transferId: string) => void;
  onOpenFileRef?: (transferId: string) => void;
  onRevealFileRef?: (transferId: string) => void;
  onCopyFileRef?: (transferId: string) => void;
}

export function ClipboardPreviewPane({
  clip,
  onPin,
  onCopy,
  onDelete,
  onPullFileRef,
  onOpenFileRef,
  onRevealFileRef,
  onCopyFileRef,
}: ClipboardPreviewPaneProps) {
  const { t } = useI18n();

  const fileRefPayload =
    clip.kind === "file_ref" ? parseFileRefPayload(clip.inlineText) : null;
  const hasLocalFiles = Boolean(clip.localFilePaths && clip.localFilePaths.length > 0);
  const bodyText = clip.inlineText ?? clip.previewText;
  const useMono = clip.kind === "text" && isCodeOrUrlText(bodyText);
  const kindLabel =
    clip.kind === "image"
      ? t("palette.categories.image")
      : clip.kind === "file_ref"
        ? t("palette.categories.fileRef")
        : t("palette.categories.text");
  const kindTagClass =
    clip.kind === "image"
      ? "palex-tag--teal"
      : clip.kind === "file_ref"
        ? "palex-tag--peach"
        : "palex-tag--sand";

  const relativeTime = formatRelativeTime(clip.createdAtMs, {
    justNow: t("time.justNow"),
    minutesAgo: (n) => t("time.minutesAgo", { n }),
    hoursAgo: (n) => t("time.hoursAgo", { n }),
    daysAgo: (n) => t("time.daysAgo", { n }),
  });

  const thumbSrc =
    clip.kind === "image"
      ? (resolveIconSrc(clip.thumbPath) ?? clip.thumbDataUrl ?? null)
      : null;

  return (
    <aside className="palex-preview-pane" aria-label={t("palette.preview.title")}>
      <div className="palex-preview-header">
        <div className="palex-preview-tags">
          <span className={`palex-tag ${kindTagClass}`}>{kindLabel}</span>
          <span className={`palex-tag ${platformTagClass(clip.originPlatform)}`}>
            {t(`palette.platforms.${clip.originPlatform}`)}
          </span>
          {clip.pinned && (
            <span className="palex-tag palex-tag--sage">
              {t("palette.categories.pinned")}
            </span>
          )}
          {fileRefPayload && (
            <span
              className={`palex-tag ${
                hasLocalFiles ? "palex-tag--sage" : "palex-tag--lilac"
              }`}
            >
              {hasLocalFiles
                ? t("transfer.status.saved")
                : t("transfer.status.availableToPull")}
            </span>
          )}
        </div>
      </div>

      <div className="palex-preview-content">
        {clip.kind === "image" && thumbSrc ? (
          <div className="palex-preview-image-frame">
            <img
              className="palex-preview-thumb"
              src={thumbSrc}
              alt={clip.previewText || t("palette.preview.imageAlt")}
            />
          </div>
        ) : fileRefPayload ? (
          <div className="palex-fileref-preview-card">
            <ul className="palex-fileref-list">
              {fileRefPayload.files.slice(0, 8).map((entry, idx) => (
                <li key={`${entry.fileName}-${idx}`} className="palex-fileref-entry">
                  <FileIcon size={13} />
                  <span className="palex-fileref-name" title={entry.fileName}>
                    {entry.fileName}
                  </span>
                  <span className="palex-fileref-size ui-tabular">
                    {formatByteSize(entry.byteSize)}
                  </span>
                </li>
              ))}
              {fileRefPayload.files.length > 8 && (
                <li className="palex-fileref-more ui-tabular">
                  {t("transfer.moreFilesCount", {
                    count: fileRefPayload.files.length - 8,
                  })}
                </li>
              )}
            </ul>
            <p className="palex-fileref-note">
              {hasLocalFiles
                ? t("transfer.fileRefLocalNote")
                : t("transfer.fileRefRemoteNote")}
            </p>
          </div>
        ) : (
          <div
            className={`palex-preview-text-card${useMono ? " palex-preview-text-card--mono" : ""}`}
          >
            {bodyText}
          </div>
        )}
      </div>

      <div className="palex-preview-meta">
        <span className="palex-preview-meta-label">{t("palette.preview.size")}</span>
        <span className="palex-preview-meta-value ui-tabular">
          {clip.kind === "image" && clip.imageWidth && clip.imageHeight
            ? `${formatByteSize(clip.byteSize)} / ${clip.imageWidth}x${clip.imageHeight}`
            : formatByteSize(clip.byteSize)}
        </span>

        <span className="palex-preview-meta-label">{t("palette.preview.source")}</span>
        <span className="palex-preview-meta-value">
          {clip.sourceApp || t("palette.preview.unknownSource")}
        </span>

        <span className="palex-preview-meta-label">{t("palette.preview.origin")}</span>
        <span className="palex-preview-meta-value">{clip.originDeviceId}</span>

        <span className="palex-preview-meta-label">{t("palette.preview.captured")}</span>
        <span className="palex-preview-meta-value ui-tabular">{relativeTime}</span>

        <span className="palex-preview-meta-label palex-preview-meta-digest">
          {t("palette.preview.digest")}
        </span>
        <span className="palex-preview-meta-value palex-preview-meta-value--mono palex-preview-meta-digest">
          {formatShortDigest(clip.sha256)}
        </span>
      </div>

      <div className="palex-preview-actions">
        {fileRefPayload ? (
          hasLocalFiles ? (
            <>
              {onOpenFileRef && (
                <button
                  type="button"
                  className="palex-btn palex-btn--sm palex-btn--primary"
                  onClick={() => onOpenFileRef(fileRefPayload.transferId)}
                >
                  <ExternalLinkIcon size={13} />
                  <span>{t("transfer.actions.open")}</span>
                </button>
              )}
              {onRevealFileRef && (
                <button
                  type="button"
                  className="palex-btn palex-btn--sm"
                  onClick={() => onRevealFileRef(fileRefPayload.transferId)}
                >
                  <FolderIcon size={13} />
                  <span>{t("transfer.actions.reveal")}</span>
                </button>
              )}
              <button
                type="button"
                className="palex-icon-btn"
                aria-label={t("transfer.actions.copyFiles")}
                title={t("transfer.actions.copyFiles")}
                onClick={() =>
                  onCopyFileRef
                    ? onCopyFileRef(fileRefPayload.transferId)
                    : onCopy(clip.id)
                }
              >
                <CopyIcon size={14} />
              </button>
            </>
          ) : (
            <button
              type="button"
              className="palex-btn palex-btn--sm palex-btn--primary"
              onClick={() =>
                onPullFileRef
                  ? onPullFileRef(fileRefPayload.transferId)
                  : onCopy(clip.id)
              }
            >
              <DownloadIcon size={13} />
              <span>{t("transfer.actions.pull")}</span>
            </button>
          )
        ) : (
          <>
            <button
              type="button"
              className="palex-btn palex-btn--sm"
              onClick={() => onPin(clip.id)}
            >
              {clip.pinned ? <PinFilledIcon size={13} /> : <PinIcon size={13} />}
              <span>
                {clip.pinned ? t("palette.actions.unpin") : t("palette.actions.pin")}
              </span>
            </button>

            <button
              type="button"
              className="palex-btn palex-btn--sm palex-btn--primary"
              onClick={() => onCopy(clip.id)}
            >
              <CopyIcon size={13} />
              <span>{t("palette.actions.copy")}</span>
            </button>
          </>
        )}

        <button
          type="button"
          className="palex-icon-btn palex-icon-btn--danger"
          aria-label={t("palette.actions.delete")}
          title={t("palette.actions.delete")}
          onClick={() => onDelete(clip.id)}
        >
          <TrashIcon size={14} />
        </button>
      </div>
    </aside>
  );
}
