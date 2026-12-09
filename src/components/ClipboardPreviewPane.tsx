import {
  formatByteSize,
  formatRelativeTime,
  formatShortDigest,
  isCodeOrUrlText,
} from "../lib/format";
import { useI18n } from "../lib/i18n";
import { resolveIconSrc } from "../lib/ipc";
import type { ClipboardEntryDto, OriginPlatform } from "../types/ipc";
import { CopyIcon, PinFilledIcon, PinIcon, TrashIcon } from "./Icons";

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
}

export function ClipboardPreviewPane({
  clip,
  onPin,
  onCopy,
  onDelete,
}: ClipboardPreviewPaneProps) {
  const { t } = useI18n();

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
        ? "palex-tag--gray"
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
