import { useId } from "react";
import { formatByteSize } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type {
  ClipboardEntryDto,
  MergeClipsPreviewDto,
  MergeSeparatorPreset,
} from "../types/ipc";
import {
  AlertTriangleIcon,
  ChevronDownIcon,
  ChevronUpIcon,
  CloseIcon,
  CopyIcon,
  ListChecksIcon,
} from "./Icons";

interface ClipboardMergePaneProps {
  selectedIds: string[];
  clipMetaById: Record<string, ClipboardEntryDto>;
  separatorPreset: MergeSeparatorPreset;
  customSeparator: string;
  preview: MergeClipsPreviewDto | null;
  loading: boolean;
  copying: boolean;
  errorMsg: string | null;
  onMoveItem: (index: number, delta: -1 | 1) => void;
  onRemoveItem: (id: string) => void;
  onChangeSeparatorPreset: (preset: MergeSeparatorPreset) => void;
  onChangeCustomSeparator: (value: string) => void;
  onCopyMerged: () => void;
  onCancel: () => void;
}

const SEPARATOR_PRESETS: Array<{
  id: MergeSeparatorPreset;
  labelKey: string;
}> = [
  { id: "newline", labelKey: "palette.merge.separators.newline" },
  { id: "blank_line", labelKey: "palette.merge.separators.blankLine" },
  { id: "space", labelKey: "palette.merge.separators.space" },
  { id: "custom", labelKey: "palette.merge.separators.custom" },
];

export function resolveMergeSeparator(
  preset: MergeSeparatorPreset,
  customSeparator: string,
): string {
  switch (preset) {
    case "newline":
      return "\n";
    case "blank_line":
      return "\n\n";
    case "space":
      return " ";
    case "custom":
      return customSeparator;
  }
}

export function ClipboardMergePane({
  selectedIds,
  clipMetaById,
  separatorPreset,
  customSeparator,
  preview,
  loading,
  copying,
  errorMsg,
  onMoveItem,
  onRemoveItem,
  onChangeSeparatorPreset,
  onChangeCustomSeparator,
  onCopyMerged,
  onCancel,
}: ClipboardMergePaneProps) {
  const { t } = useI18n();
  const sepGroupLabelId = useId();
  const customInputId = useId();

  const hasSelection = selectedIds.length > 0;
  const issues = preview?.issues ?? [];
  const hasBlockingIssues = Boolean(preview && !preview.complete);
  const canCopy =
    hasSelection && !loading && !copying && !errorMsg && Boolean(preview?.complete);

  const previewEntryById = new Map(
    (preview?.entries ?? []).map((entry) => [entry.id, entry]),
  );

  return (
    <aside
      className="palex-preview-pane palex-merge-pane"
      aria-label={t("palette.merge.panelTitle")}
    >
      <div className="palex-preview-header palex-merge-header">
        <div className="palex-preview-tags">
          <span className="palex-merge-heading">{t("palette.merge.panelTitle")}</span>
          <span className="palex-tag palex-tag--peach ui-tabular">
            {t("palette.merge.selectedCount", { count: selectedIds.length })}
          </span>
        </div>
        <button
          type="button"
          className="palex-icon-btn"
          aria-label={t("palette.merge.exitAria")}
          title={t("palette.merge.exitAria")}
          onClick={onCancel}
        >
          <CloseIcon size={13} />
        </button>
      </div>

      <div className="palex-preview-content palex-merge-scroll">
        {!hasSelection ? (
          <div className="palex-merge-empty">
            <span className="palex-merge-empty-icon palex-tile--sand">
              <ListChecksIcon size={16} />
            </span>
            <p className="palex-merge-empty-title">{t("palette.merge.emptyTitle")}</p>
            <p className="palex-merge-empty-hint">{t("palette.merge.emptyHint")}</p>
          </div>
        ) : (
          <>
            <ol
              className="palex-merge-list"
              aria-label={t("palette.merge.orderListLabel")}
            >
              {selectedIds.map((clipId, index) => {
                const order = index + 1;
                const stripped = clipId.startsWith("clip:") ? clipId.slice(5) : clipId;
                const summary =
                  previewEntryById.get(clipId) ?? previewEntryById.get(stripped);
                const cached = clipMetaById[clipId] ?? clipMetaById[stripped];
                const title =
                  summary?.previewText ?? cached?.previewText ?? clipId;
                const byteSize = summary?.byteSize ?? cached?.byteSize ?? 0;
                const isIncomplete =
                  (summary !== undefined && !summary.complete) ||
                  (summary === undefined && cached?.isTextComplete === false);

                return (
                  <li
                    key={clipId}
                    className={`palex-merge-item${
                      isIncomplete ? " palex-merge-item--blocked" : ""
                    }`}
                  >
                    <span className="palex-merge-order-badge ui-tabular" aria-hidden="true">
                      {order}
                    </span>
                    <div className="palex-merge-item-body">
                      <span className="palex-merge-item-title" title={title}>
                        {title}
                      </span>
                      {isIncomplete && (
                        <span className="palex-tag palex-tag--rose palex-merge-item-flag">
                          {t("palette.merge.truncatedBadge")}
                        </span>
                      )}
                    </div>
                    <span className="palex-merge-item-size ui-tabular">
                      {formatByteSize(byteSize)}
                    </span>
                    <div className="palex-merge-item-controls">
                      <button
                        type="button"
                        className="palex-icon-btn palex-merge-ctrl-btn"
                        disabled={index === 0}
                        aria-label={t("palette.merge.moveUpAria", { order })}
                        title={t("palette.merge.moveUpAria", { order })}
                        onClick={() => onMoveItem(index, -1)}
                      >
                        <ChevronUpIcon size={13} />
                      </button>
                      <button
                        type="button"
                        className="palex-icon-btn palex-merge-ctrl-btn"
                        disabled={index === selectedIds.length - 1}
                        aria-label={t("palette.merge.moveDownAria", { order })}
                        title={t("palette.merge.moveDownAria", { order })}
                        onClick={() => onMoveItem(index, 1)}
                      >
                        <ChevronDownIcon size={13} />
                      </button>
                      <button
                        type="button"
                        className="palex-icon-btn palex-icon-btn--danger palex-merge-ctrl-btn"
                        aria-label={t("palette.merge.removeItemAria", { order })}
                        title={t("palette.merge.removeItemAria", { order })}
                        onClick={() => onRemoveItem(clipId)}
                      >
                        <CloseIcon size={12} />
                      </button>
                    </div>
                  </li>
                );
              })}
            </ol>

            <div className="palex-merge-section">
              <span id={sepGroupLabelId} className="palex-merge-section-label">
                {t("palette.merge.separatorLabel")}
              </span>
              <div
                className="palex-merge-sep-group"
                role="group"
                aria-labelledby={sepGroupLabelId}
              >
                {SEPARATOR_PRESETS.map((preset) => {
                  const active = separatorPreset === preset.id;
                  return (
                    <button
                      key={preset.id}
                      type="button"
                      aria-pressed={active}
                      className={`palex-merge-sep-btn${
                        active ? " palex-merge-sep-btn--active" : ""
                      }`}
                      onClick={() => onChangeSeparatorPreset(preset.id)}
                    >
                      <span>{t(preset.labelKey)}</span>
                    </button>
                  );
                })}
              </div>
              {separatorPreset === "custom" && (
                <div className="palex-merge-custom-row">
                  <label htmlFor={customInputId} className="palex-merge-custom-label">
                    {t("palette.merge.customSeparatorLabel")}
                  </label>
                  <input
                    id={customInputId}
                    type="text"
                    className="palex-merge-custom-input"
                    value={customSeparator}
                    onChange={(e) => onChangeCustomSeparator(e.target.value)}
                    placeholder={t("palette.merge.customSeparatorPlaceholder")}
                    autoComplete="off"
                    spellCheck={false}
                  />
                </div>
              )}
            </div>

            {(hasBlockingIssues || errorMsg) && (
              <div className="palex-merge-alert" role="alert">
                <div className="palex-merge-alert-head">
                  <AlertTriangleIcon size={14} />
                  <span>{t("palette.merge.blockedTitle")}</span>
                </div>
                {errorMsg ? (
                  <p className="palex-merge-alert-detail">{errorMsg}</p>
                ) : (
                  <>
                    <ul className="palex-merge-alert-list">
                      {issues.map((issue) => (
                        <li key={`${issue.id}-${issue.kind}`}>{issue.message}</li>
                      ))}
                    </ul>
                    <p className="palex-merge-alert-hint">{t("palette.merge.blockedHint")}</p>
                  </>
                )}
              </div>
            )}

            <div className="palex-merge-section">
              <div className="palex-merge-preview-head">
                <span className="palex-merge-section-label">
                  {t("palette.merge.previewLabel")}
                </span>
                {preview && (
                  <span className="palex-merge-preview-stats ui-tabular">
                    {t("palette.merge.previewStats", {
                      bytes: formatByteSize(preview.totalBytes),
                      chars: preview.totalChars,
                    })}
                  </span>
                )}
              </div>
              <pre
                className="palex-preview-text-card palex-merge-preview-box"
                data-testid="palex-merge-preview"
              >
                {loading && !preview
                  ? t("palette.merge.loadingPreview")
                  : (preview?.mergedText ?? "")}
              </pre>
            </div>
          </>
        )}
      </div>

      <div className="palex-preview-actions palex-merge-footer">
        <button
          type="button"
          className="palex-btn palex-btn--sm"
          onClick={onCancel}
        >
          {t("palette.merge.cancel")}
        </button>
        <button
          type="button"
          className="palex-btn palex-btn--sm palex-btn--primary"
          disabled={!canCopy}
          onClick={onCopyMerged}
        >
          <CopyIcon size={13} />
          <span>{t("palette.merge.copyMerged")}</span>
        </button>
      </div>
    </aside>
  );
}
