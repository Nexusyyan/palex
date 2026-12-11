import { useEffect, useRef } from "react";
import { formatByteSize, formatRelativeTime } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { DetailView, PaletteResultItem } from "../types/ipc";
import { ClipboardPreviewPane } from "./ClipboardPreviewPane";
import {
  CopyIcon,
  ExternalLinkIcon,
  FileIcon,
  FolderIcon,
  SendIcon,
  StopIcon,
  TerminalIcon,
} from "./Icons";

interface PaletteDetailPaneProps {
  item: PaletteResultItem | null;
  overrideDetail?: DetailView | null;
  onPinClip: (id: string) => void;
  onCopyClip: (id: string) => void;
  onDeleteClip: (id: string) => void;
  onPullFileRef?: (transferId: string) => void;
  onOpenFileRef?: (transferId: string) => void;
  onRevealFileRef?: (transferId: string) => void;
  onCopyFileRef?: (transferId: string) => void;
  onExecuteAction: (item: PaletteResultItem, actionId: string) => void;
  onCopyText: (text: string, label?: string) => void;
  onCancelTask: (taskId: string) => void;
  onOpenInTerminal: (command: string, cwd?: string | null) => void;
}

function getFileBasename(fullPath: string): string {
  const cleaned = fullPath.replace(/[\\/]+$/, "");
  const parts = cleaned.split(/[\\/]/);
  return parts[parts.length - 1] || fullPath;
}

export function PaletteDetailPane({
  item,
  overrideDetail,
  onPinClip,
  onCopyClip,
  onDeleteClip,
  onPullFileRef,
  onOpenFileRef,
  onRevealFileRef,
  onCopyFileRef,
  onExecuteAction,
  onCopyText,
  onCancelTask,
  onOpenInTerminal,
}: PaletteDetailPaneProps) {
  const { t } = useI18n();
  const termOutputRef = useRef<HTMLDivElement | null>(null);

  const resolvedDetail: DetailView | null = overrideDetail ?? item?.preview ?? null;

  useEffect(() => {
    if (resolvedDetail?.kind === "terminal_stream" && termOutputRef.current) {
      termOutputRef.current.scrollTop = termOutputRef.current.scrollHeight;
    }
  }, [
    resolvedDetail?.kind,
    resolvedDetail?.kind === "terminal_stream" ? resolvedDetail.stdout : "",
    resolvedDetail?.kind === "terminal_stream" ? resolvedDetail.stderr : "",
  ]);

  if (!overrideDetail && item?.category === "clipboard" && item.clip) {
    return (
      <ClipboardPreviewPane
        clip={item.clip}
        onPin={onPinClip}
        onCopy={onCopyClip}
        onDelete={onDeleteClip}
        onPullFileRef={onPullFileRef}
        onOpenFileRef={onOpenFileRef}
        onRevealFileRef={onRevealFileRef}
        onCopyFileRef={onCopyFileRef}
      />
    );
  }

  if (!resolvedDetail) {
    return null;
  }

  if (resolvedDetail.kind === "file_meta") {
    const basename = getFileBasename(resolvedDetail.path);
    const modifiedText =
      typeof resolvedDetail.modifiedMs === "number"
        ? formatRelativeTime(resolvedDetail.modifiedMs, {
            justNow: t("time.justNow"),
            minutesAgo: (n) => t("time.minutesAgo", { n }),
            hoursAgo: (n) => t("time.hoursAgo", { n }),
            daysAgo: (n) => t("time.daysAgo", { n }),
          })
        : "--";
    const sizeText =
      resolvedDetail.isDir || typeof resolvedDetail.sizeBytes !== "number"
        ? "--"
        : formatByteSize(resolvedDetail.sizeBytes);
    const extBadge = resolvedDetail.extension
      ? resolvedDetail.extension.toUpperCase()
      : null;

    return (
      <aside className="palex-preview-pane" aria-label={t("palette.detail.fileTitle")}>
        <div className="palex-preview-header">
          <div className="palex-preview-tags">
            <span
              className={`palex-tag ${
                resolvedDetail.isDir ? "palex-tag--sand" : "palex-tag--teal"
              }`}
            >
              {resolvedDetail.isDir
                ? t("palette.detail.folder")
                : t("palette.categories.file")}
            </span>
            {extBadge && <span className="palex-tag palex-tag--sky">{extBadge}</span>}
          </div>
        </div>

        <div className="palex-preview-content">
          <div className="palex-detail-file-hero">
            <span
              className={`palex-detail-file-tile ${
                resolvedDetail.isDir ? "palex-tile--sand" : "palex-tile--teal"
              }`}
            >
              {resolvedDetail.isDir ? <FolderIcon size={20} /> : <FileIcon size={20} />}
            </span>
            <div className="palex-detail-file-name">{basename}</div>
            <div className="palex-detail-path">{resolvedDetail.path}</div>
          </div>
        </div>

        <div className="palex-preview-meta">
          <span className="palex-preview-meta-label">{t("palette.preview.size")}</span>
          <span className="palex-preview-meta-value ui-tabular">{sizeText}</span>

          <span className="palex-preview-meta-label">{t("palette.detail.modified")}</span>
          <span className="palex-preview-meta-value ui-tabular">{modifiedText}</span>

          <span className="palex-preview-meta-label">{t("palette.detail.type")}</span>
          <span className="palex-preview-meta-value">
            {resolvedDetail.isDir
              ? t("palette.detail.folder")
              : resolvedDetail.extension
                ? `.${resolvedDetail.extension}`
                : t("palette.categories.file")}
          </span>
        </div>

        <div className="palex-preview-actions">
          {item && (
            <button
              type="button"
              className="palex-btn palex-btn--sm palex-btn--primary"
              onClick={() => onExecuteAction(item, "open")}
            >
              <ExternalLinkIcon size={13} />
              <span>{t("palette.hints.open")}</span>
            </button>
          )}
          {item && (
            <button
              type="button"
              className="palex-btn palex-btn--sm"
              onClick={() => onExecuteAction(item, "reveal")}
            >
              <span>{t("palette.detail.reveal")}</span>
            </button>
          )}
          {item && !resolvedDetail.isDir && (
            <button
              type="button"
              className="palex-icon-btn"
              aria-label={t("transfer.sendToDevice")}
              title={t("transfer.sendToDevice")}
              onClick={() => onExecuteAction(item, "send_to_device")}
            >
              <SendIcon size={14} />
            </button>
          )}
          <button
            type="button"
            className="palex-icon-btn"
            aria-label={t("palette.detail.copyPath")}
            title={t("palette.detail.copyPath")}
            onClick={() => onCopyText(resolvedDetail.path, t("toast.copiedPath"))}
          >
            <CopyIcon size={14} />
          </button>
        </div>
      </aside>
    );
  }

  if (resolvedDetail.kind === "translation") {
    return (
      <aside
        className="palex-preview-pane"
        aria-label={t("palette.detail.translationTitle")}
      >
        <div className="palex-preview-header">
          <div className="palex-preview-tags">
            <span className="palex-tag palex-tag--lilac">
              {`${resolvedDetail.sourceLang.toUpperCase()} -> ${resolvedDetail.targetLang.toUpperCase()}`}
            </span>
            <span className="palex-tag palex-tag--sand">
              {resolvedDetail.providerLabel}
            </span>
            {resolvedDetail.cached && (
              <span className="palex-tag palex-tag--sage">
                {t("palette.detail.cached")}
              </span>
            )}
          </div>
        </div>

        <div className="palex-preview-content">
          <div className="palex-detail-translation-card">
            <div className="palex-detail-translation-main">
              {resolvedDetail.translatedText}
            </div>
            <div className="palex-detail-divider" />
            <div className="palex-detail-translation-src">
              {resolvedDetail.sourceText}
            </div>
          </div>

          {resolvedDetail.note && (
            <p className="palex-detail-note">{resolvedDetail.note}</p>
          )}
        </div>

        <div className="palex-preview-actions">
          <button
            type="button"
            className="palex-btn palex-btn--sm palex-btn--primary"
            onClick={() =>
              onCopyText(resolvedDetail.translatedText, t("toast.copied"))
            }
          >
            <CopyIcon size={13} />
            <span>{t("palette.actions.copy")}</span>
          </button>
        </div>
      </aside>
    );
  }

  if (resolvedDetail.kind === "color_swatch") {
    const rows: Array<{ label: string; value: string }> = [
      { label: "HEX", value: resolvedDetail.hex },
      { label: "RGB", value: resolvedDetail.rgb },
      { label: "HSL", value: resolvedDetail.hsl },
    ];

    return (
      <aside className="palex-preview-pane" aria-label={t("palette.detail.colorTitle")}>
        <div className="palex-preview-header">
          <div className="palex-preview-tags">
            <span className="palex-tag palex-tag--peach">
              {t("palette.detail.colorBadge")}
            </span>
            <span className="palex-tag palex-tag--sand ui-tabular">
              {resolvedDetail.hex}
            </span>
          </div>
        </div>

        <div className="palex-preview-content">
          <div
            className="palex-detail-swatch-box"
            style={{ backgroundColor: resolvedDetail.hex }}
            aria-label={resolvedDetail.hex}
          />
          <div className="palex-detail-swatch-rows">
            {rows.map((row) => (
              <button
                key={row.label}
                type="button"
                className="palex-detail-swatch-row"
                onClick={() =>
                  onCopyText(row.value, t("toast.copiedValue", { value: row.value }))
                }
              >
                <span className="palex-detail-swatch-key">{row.label}</span>
                <span className="palex-detail-swatch-val ui-tabular">{row.value}</span>
                <CopyIcon size={12} />
              </button>
            ))}
          </div>
        </div>

        <div className="palex-preview-actions">
          <button
            type="button"
            className="palex-btn palex-btn--sm palex-btn--primary"
            onClick={() =>
              onCopyText(
                resolvedDetail.hex,
                t("toast.copiedValue", { value: resolvedDetail.hex }),
              )
            }
          >
            <CopyIcon size={13} />
            <span>{t("palette.actions.copy")}</span>
          </button>
        </div>
      </aside>
    );
  }

  if (resolvedDetail.kind === "rich_text") {
    const canApplyCommand = Boolean(
      item && item.actions?.some((action) => action.id === "apply"),
    );
    const canConfigure = Boolean(
      item && item.actions?.some((action) => action.id === "open_settings"),
    );
    return (
      <aside className="palex-preview-pane" aria-label={t("palette.detail.richTextTitle")}>
        <div className="palex-preview-header">
          <div className="palex-preview-tags">
            {resolvedDetail.badges.map((badge) => (
              <span
                key={`${badge.tone}-${badge.label}`}
                className={`palex-tag palex-tag--${badge.tone}`}
              >
                {badge.label}
              </span>
            ))}
          </div>
        </div>

        <div className="palex-preview-content">
          <div className="palex-detail-rich-head">
            <div className="palex-detail-rich-title">{resolvedDetail.title}</div>
            {resolvedDetail.subtitle && (
              <div className="palex-detail-rich-subtitle">{resolvedDetail.subtitle}</div>
            )}
          </div>
          <div
            className={`palex-preview-text-card${
              resolvedDetail.mono ? " palex-preview-text-card--mono" : ""
            }`}
          >
            {resolvedDetail.body}
          </div>
        </div>

        <div className="palex-preview-actions">
          {canApplyCommand && item ? (
            <>
              <button
                type="button"
                className="palex-btn palex-btn--sm palex-btn--primary"
                onClick={() => onExecuteAction(item, "apply")}
              >
                <span>{t("palette.detail.useCommand")}</span>
              </button>
              {canConfigure && (
                <button
                  type="button"
                  className="palex-btn palex-btn--sm"
                  onClick={() => onExecuteAction(item, "open_settings")}
                >
                  <span>{t("palette.detail.configure")}</span>
                </button>
              )}
              <button
                type="button"
                className="palex-icon-btn"
                aria-label={t("palette.actions.copy")}
                title={t("palette.actions.copy")}
                onClick={() => onExecuteAction(item, "copy")}
              >
                <CopyIcon size={14} />
              </button>
            </>
          ) : (
            <button
              type="button"
              className="palex-btn palex-btn--sm palex-btn--primary"
              onClick={() => onCopyText(resolvedDetail.body, t("toast.copied"))}
            >
              <CopyIcon size={13} />
              <span>{t("palette.actions.copy")}</span>
            </button>
          )}
        </div>
      </aside>
    );
  }

  const combinedOutput = [resolvedDetail.stdout, resolvedDetail.stderr]
    .filter((chunk) => chunk.length > 0)
    .join("\n");
  const isReadyToRun = !resolvedDetail.running && resolvedDetail.exitCode == null;
  const isSuccessExit = !resolvedDetail.running && resolvedDetail.exitCode === 0;

  return (
    <aside className="palex-preview-pane" aria-label={t("palette.detail.terminalTitle")}>
      <div className="palex-preview-header">
        <div className="palex-preview-tags">
          {resolvedDetail.running ? (
            <span className="palex-tag palex-tag--butter">
              <span className="palex-status-dot palex-status-dot--warn" aria-hidden="true" />
              <span>{t("palette.detail.running")}</span>
            </span>
          ) : isReadyToRun ? (
            <span className="palex-tag palex-tag--sand">
              {t("palette.detail.ready")}
            </span>
          ) : (
            <span
              className={`palex-tag ui-tabular ${
                isSuccessExit ? "palex-tag--sage" : "palex-tag--rose"
              }`}
            >
              {t("palette.detail.exitCode", { code: resolvedDetail.exitCode! })}
            </span>
          )}
          {typeof resolvedDetail.durationMs === "number" && (
            <span className="palex-tag palex-tag--gray ui-tabular">
              {resolvedDetail.durationMs} ms
            </span>
          )}
        </div>
      </div>

      <div className="palex-detail-term-cmd">
        <span className="palex-detail-term-prompt">$ {resolvedDetail.command}</span>
        {resolvedDetail.cwd && (
          <span className="palex-detail-term-cwd">{resolvedDetail.cwd}</span>
        )}
      </div>

      <div className="palex-preview-content" ref={termOutputRef}>
        <div className="palex-preview-text-card palex-preview-text-card--mono palex-detail-term-output">
          {resolvedDetail.stdout && <span>{resolvedDetail.stdout}</span>}
          {resolvedDetail.stderr && (
            <span className="palex-detail-term-stderr">{resolvedDetail.stderr}</span>
          )}
          {!resolvedDetail.stdout && !resolvedDetail.stderr && (
            <span className="palex-detail-term-empty">
              {resolvedDetail.running
                ? t("palette.detail.waitingOutput")
                : isReadyToRun
                  ? t("palette.detail.readyHint")
                  : t("palette.detail.noOutput")}
            </span>
          )}
        </div>
      </div>

      <div className="palex-preview-actions">
        {resolvedDetail.running && resolvedDetail.taskId ? (
          <button
            type="button"
            className="palex-btn palex-btn--sm palex-btn--danger"
            onClick={() => onCancelTask(resolvedDetail.taskId!)}
          >
            <StopIcon size={12} />
            <span>{t("palette.detail.stop")}</span>
          </button>
        ) : (
          <button
            type="button"
            className="palex-btn palex-btn--sm palex-btn--primary"
            onClick={() =>
              onCopyText(combinedOutput || resolvedDetail.command, t("toast.copied"))
            }
          >
            <CopyIcon size={13} />
            <span>{t("palette.detail.copyOutput")}</span>
          </button>
        )}
        <button
          type="button"
          className="palex-btn palex-btn--sm"
          onClick={() => onOpenInTerminal(resolvedDetail.command, resolvedDetail.cwd)}
        >
          <TerminalIcon size={13} />
          <span>{t("palette.detail.openInTerminal")}</span>
        </button>
      </div>
    </aside>
  );
}
