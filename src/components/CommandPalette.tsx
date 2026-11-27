import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import { useI18n } from "../lib/i18n";
import { formatPrimaryShortcut, isMacPlatform } from "../lib/platform";
import {
  deleteClip,
  executePaletteItem,
  hidePaletteWindow,
  isTauriRuntime,
  resolveIconSrc,
  searchPalette,
  subscribeClipboardUpdated,
  togglePinClip,
} from "../lib/ipc";
import type {
  ExecuteMode,
  PaletteResultItem,
  PaletteTab,
  ResolvedTheme,
  SettingsSectionId,
  SyncStatusDto,
} from "../types/ipc";
import { ClipboardPreviewPane, platformTagClass } from "./ClipboardPreviewPane";
import { HighlightedText } from "./HighlightedText";
import {
  AlertCircleIcon,
  AppWindowIcon,
  ClipboardIcon,
  CloseIcon,
  CopyIcon,
  EqualsIcon,
  FileIcon,
  FileTextIcon,
  ImageIcon,
  MoonIcon,
  PinFilledIcon,
  PinIcon,
  SearchIcon,
  SettingsIcon,
  SunIcon,
  TerminalIcon,
  TrashIcon,
} from "./Icons";

const TABS: readonly PaletteTab[] = ["all", "apps", "clipboard", "pinned"];

const COMMAND_LOCALE_KEY: Record<string, string> = {
  "cmd:settings": "palette.commands.settings",
  "cmd:refresh_apps": "palette.commands.refreshApps",
  "cmd:clear_clipboard": "palette.commands.clearClipboard",
  "cmd:toggle_theme": "palette.commands.toggleTheme",
  "cmd:quit": "palette.commands.quit",
};

interface CommandPaletteProps {
  resolvedTheme: ResolvedTheme;
  syncStatus: SyncStatusDto;
  onToggleTheme: () => void;
  onOpenSettings: (section?: SettingsSectionId) => void;
  onNotify: (message: string) => void;
}

export function CommandPalette({
  resolvedTheme,
  syncStatus,
  onToggleTheme,
  onOpenSettings,
  onNotify,
}: CommandPaletteProps) {
  const { t } = useI18n();
  const isMac = isMacPlatform();
  const copyShortcut = formatPrimaryShortcut("C", isMac);
  const pinShortcut = formatPrimaryShortcut("P", isMac);
  const [query, setQuery] = useState("");
  const [tab, setTab] = useState<PaletteTab>("all");
  const [items, setItems] = useState<PaletteResultItem[]>([]);
  const [indexedAppCount, setIndexedAppCount] = useState(0);
  const [clipboardCount, setClipboardCount] = useState(0);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [refreshTick, setRefreshTick] = useState(0);
  const [brokenIcons, setBrokenIcons] = useState<Record<string, true>>({});

  const inputRef = useRef<HTMLInputElement | null>(null);
  const rowRefs = useRef<Array<HTMLDivElement | null>>([]);

  useEffect(() => {
    let active = true;
    setErrorMsg(null);

    const runSearch = async () => {
      try {
        const res = await searchPalette({ query, tab, limit: 50 });
        if (!active) return;
        setItems(res.items);
        setIndexedAppCount(res.indexedAppCount);
        setClipboardCount(res.clipboardCount);
        setSelectedIndex((prev) => {
          if (res.items.length === 0) return 0;
          return prev < res.items.length ? prev : 0;
        });
      } catch (err) {
        if (!active) return;
        setErrorMsg(
          err instanceof Error && err.message
            ? err.message
            : t("palette.errorFallback"),
        );
      } finally {
        if (active) {
          setLoading(false);
        }
      }
    };

    void runSearch();
    return () => {
      active = false;
    };
  }, [query, tab, refreshTick, t]);

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let mounted = true;
    void subscribeClipboardUpdated(() => {
      if (mounted) {
        setRefreshTick((tick) => tick + 1);
      }
    }).then((fn) => {
      if (mounted) {
        unlisten = fn;
      } else {
        fn();
      }
    });

    return () => {
      mounted = false;
      if (unlisten) unlisten();
    };
  }, []);

  useEffect(() => {
    inputRef.current?.focus();
    const handleWindowFocus = () => {
      inputRef.current?.focus();
    };
    window.addEventListener("focus", handleWindowFocus);
    return () => window.removeEventListener("focus", handleWindowFocus);
  }, []);

  useEffect(() => {
    const activeRow = rowRefs.current[selectedIndex];
    if (activeRow && typeof activeRow.scrollIntoView === "function") {
      activeRow.scrollIntoView({ block: "nearest" });
    }
  }, [selectedIndex, items.length]);

  const selectedItem = items[selectedIndex] ?? null;
  const selectedClip =
    selectedItem?.category === "clipboard" && selectedItem.clip
      ? selectedItem.clip
      : null;

  const pinnedCount = useMemo(
    () =>
      items.reduce(
        (acc, item) => (item.category === "clipboard" && item.clip?.pinned ? acc + 1 : acc),
        0,
      ),
    [items],
  );

  const handleExecute = useCallback(
    async (item: PaletteResultItem, mode: ExecuteMode = "default") => {
      try {
        const res = await executePaletteItem({
          id: item.id,
          category: item.category,
          mode,
        });

        if (res.action === "open_settings") {
          onOpenSettings();
          return;
        }
        if (res.action === "toggled_theme") {
          onNotify(
            res.message === "dark"
              ? t("toast.themeSwitchedDark")
              : t("toast.themeSwitchedLight"),
          );
          return;
        }
        if (res.action === "cleared_unpinned") {
          const count = Number(res.message) || 0;
          onNotify(
            count > 0
              ? t("toast.clearedUnpinned", { count })
              : t("toast.nothingToClear"),
          );
          setRefreshTick((tick) => tick + 1);
          return;
        }
        if (res.action === "refreshed_apps") {
          const count = Number(res.message) || indexedAppCount;
          onNotify(t("toast.refreshedApps", { count }));
          setRefreshTick((tick) => tick + 1);
          return;
        }
        if (res.action === "copied_calculator") {
          onNotify(t("toast.copiedValue", { value: item.calculatorValue ?? res.message }));
          return;
        }
        if (res.action === "copied_clip" || res.action === "copied_plain" || res.action === "copied_path") {
          onNotify(t("toast.copied"));
          return;
        }
        if (res.action === "launched_app") {
          onNotify(t("toast.launched", { name: item.title }));
          return;
        }
        if (res.action === "quit") {
          onNotify(t("toast.quitRequested"));
          return;
        }
        if (res.message) {
          onNotify(res.message);
        }
      } catch (err) {
        setErrorMsg(
          err instanceof Error && err.message
            ? err.message
            : t("palette.errorFallback"),
        );
      }
    },
    [indexedAppCount, onNotify, onOpenSettings, t],
  );

  const handleTogglePin = useCallback(
    async (clipId: string) => {
      try {
        const res = await togglePinClip({ id: clipId });
        onNotify(res.pinned ? t("toast.pinned") : t("toast.unpinned"));
        setRefreshTick((tick) => tick + 1);
      } catch (err) {
        setErrorMsg(
          err instanceof Error && err.message
            ? err.message
            : t("palette.errorFallback"),
        );
      }
    },
    [onNotify, t],
  );

  const handleDeleteClip = useCallback(
    async (clipId: string) => {
      try {
        const res = await deleteClip({ id: clipId });
        if (res.deleted) {
          onNotify(t("toast.deleted"));
          setRefreshTick((tick) => tick + 1);
        }
      } catch (err) {
        setErrorMsg(
          err instanceof Error && err.message
            ? err.message
            : t("palette.errorFallback"),
        );
      }
    },
    [onNotify, t],
  );

  const handleCopyClip = useCallback(
    async (clipId: string) => {
      const target = items.find(
        (i) => i.id === clipId || i.clip?.id === clipId,
      );
      if (target) {
        const mode: ExecuteMode = target.clip?.kind === "image" ? "default" : "copy_plain";
        await handleExecute(target, mode);
      }
    },
    [handleExecute, items],
  );

  useEffect(() => {
    const onGlobalKeyDown = (event: globalThis.KeyboardEvent) => {
      const mod = (event.metaKey || event.ctrlKey) && !event.altKey;
      if (mod && event.key === ",") {
        event.preventDefault();
        onOpenSettings();
        return;
      }

      if (
        event.key === "/" &&
        document.activeElement !== inputRef.current &&
        !(document.activeElement instanceof HTMLInputElement) &&
        !(document.activeElement instanceof HTMLTextAreaElement)
      ) {
        event.preventDefault();
        inputRef.current?.focus();
      }
    };

    window.addEventListener("keydown", onGlobalKeyDown);
    return () => window.removeEventListener("keydown", onGlobalKeyDown);
  }, [onOpenSettings]);

  const handlePaletteKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const mod = (event.metaKey || event.ctrlKey) && !event.altKey;

    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (items.length > 0) {
        setSelectedIndex((prev) => (prev + 1) % items.length);
      }
      return;
    }

    if (event.key === "ArrowUp") {
      event.preventDefault();
      if (items.length > 0) {
        setSelectedIndex((prev) => (prev - 1 + items.length) % items.length);
      }
      return;
    }

    if (event.key === "Enter" && selectedItem) {
      event.preventDefault();
      void handleExecute(selectedItem, event.shiftKey ? "copy_plain" : "default");
      return;
    }

    if (mod && event.key.toLowerCase() === "c" && selectedItem) {
      const input = inputRef.current;
      const hasInputSelection =
        input &&
        document.activeElement === input &&
        input.selectionStart !== null &&
        input.selectionEnd !== null &&
        input.selectionStart !== input.selectionEnd;
      if (!hasInputSelection) {
        event.preventDefault();
        void handleExecute(selectedItem, "copy_plain");
      }
      return;
    }

    if (mod && event.key.toLowerCase() === "p" && selectedClip) {
      event.preventDefault();
      void handleTogglePin(selectedClip.id);
      return;
    }

    if (mod && (event.key === "Backspace" || event.key === "Delete") && selectedClip) {
      event.preventDefault();
      void handleDeleteClip(selectedClip.id);
      return;
    }

    if (event.key === "Escape") {
      event.preventDefault();
      if (query.length > 0) {
        setQuery("");
        setSelectedIndex(0);
      } else if (isTauriRuntime()) {
        void hidePaletteWindow();
      } else {
        onNotify(t("toast.paletteHidden"));
      }
    }
  };

  const handleTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>, currentIdx: number) => {
    if (event.key === "ArrowRight") {
      event.preventDefault();
      const next = TABS[(currentIdx + 1) % TABS.length];
      setTab(next);
      setSelectedIndex(0);
    } else if (event.key === "ArrowLeft") {
      event.preventDefault();
      const prev = TABS[(currentIdx - 1 + TABS.length) % TABS.length];
      setTab(prev);
      setSelectedIndex(0);
    }
  };

  const renderDisplayTitle = (item: PaletteResultItem): string => {
    if (item.category === "command" && item.commandId) {
      const base = COMMAND_LOCALE_KEY[item.commandId];
      if (base) return t(`${base}.title`);
    }
    return item.title;
  };

  const renderDisplaySubtitle = (item: PaletteResultItem): string => {
    if (item.category === "command" && item.commandId) {
      const base = COMMAND_LOCALE_KEY[item.commandId];
      if (base) return t(`${base}.subtitle`);
    }
    if (item.category === "calculator") {
      return `${item.subtitle} - ${t("palette.calculator.copyHint")}`;
    }
    return item.subtitle;
  };

  const markIconBroken = useCallback((url: string) => {
    setBrokenIcons((prev) => (prev[url] ? prev : { ...prev, [url]: true }));
  }, []);

  const renderRowIcon = (item: PaletteResultItem) => {
    const iconUrl = resolveIconSrc(item.iconPath);
    if (iconUrl && !brokenIcons[iconUrl]) {
      return (
        <span className="palex-row-icon palex-row-icon--native">
          <img
            src={iconUrl}
            alt=""
            onError={() => markIconBroken(iconUrl)}
          />
        </span>
      );
    }

    if (item.category === "calculator") {
      return (
        <span className="palex-row-icon palex-tile--butter">
          <EqualsIcon size={16} />
        </span>
      );
    }
    if (item.category === "app") {
      return (
        <span className="palex-row-icon palex-tile--sky">
          <AppWindowIcon size={16} />
        </span>
      );
    }
    if (item.category === "command") {
      return (
        <span className="palex-row-icon palex-tile--gray">
          <TerminalIcon size={16} />
        </span>
      );
    }
    if (item.clip?.kind === "image") {
      if (item.clip.thumbDataUrl) {
        return (
          <span className="palex-row-icon palex-tile--teal">
            <img src={item.clip.thumbDataUrl} alt="" />
          </span>
        );
      }
      return (
        <span className="palex-row-icon palex-tile--teal">
          <ImageIcon size={16} />
        </span>
      );
    }
    if (item.clip?.kind === "file_ref") {
      return (
        <span className="palex-row-icon palex-tile--gray">
          <FileIcon size={16} />
        </span>
      );
    }
    return (
      <span className="palex-row-icon palex-tile--sand">
        <FileTextIcon size={16} />
      </span>
    );
  };

  const renderCategoryTag = (item: PaletteResultItem) => {
    if (item.category === "calculator") {
      return (
        <span className="palex-tag palex-tag--butter">
          {t("palette.categories.calculator")}
        </span>
      );
    }
    if (item.category === "app") {
      return (
        <span className="palex-tag palex-tag--sky">
          {t("palette.categories.app")}
        </span>
      );
    }
    if (item.category === "command") {
      return (
        <span className="palex-tag palex-tag--gray">
          {t("palette.categories.command")}
        </span>
      );
    }
    if (item.clip) {
      return (
        <span className={`palex-tag ${platformTagClass(item.clip.originPlatform)}`}>
          {t(`palette.platforms.${item.clip.originPlatform}`)}
        </span>
      );
    }
    return null;
  };

  const renderEmptyState = () => {
    if (query.trim().length > 0) {
      return (
        <div className="palex-state-box" role="status">
          <span className="palex-state-icon palex-tile--sand">
            <SearchIcon size={18} />
          </span>
          <p className="palex-state-title">{t("palette.empty")}</p>
          <p className="palex-state-desc">{t("palette.emptySearchHint")}</p>
        </div>
      );
    }

    if (tab === "pinned") {
      return (
        <div className="palex-state-box" role="status">
          <span className="palex-state-icon palex-tile--butter">
            <PinIcon size={18} />
          </span>
          <p className="palex-state-title">{t("palette.emptyPinned")}</p>
          <p className="palex-state-desc">
            {t("palette.emptyPinnedHint", { shortcut: pinShortcut })}
          </p>
        </div>
      );
    }

    return (
      <div className="palex-state-box" role="status">
        <span className="palex-state-icon palex-tile--teal">
          <ClipboardIcon size={18} />
        </span>
        <p className="palex-state-title">{t("palette.emptyClipboard")}</p>
        <p className="palex-state-desc">{t("palette.emptyClipboardHint")}</p>
      </div>
    );
  };

  const tabCountFor = (tabId: PaletteTab): number | null => {
    if (tabId === "apps") return indexedAppCount;
    if (tabId === "clipboard") return clipboardCount;
    if (tabId === "pinned" && (tab === "pinned" || tab === "all" || tab === "clipboard")) {
      return pinnedCount;
    }
    return null;
  };

  const syncMode = syncStatus.mode ?? "relay";
  const isLanListening = syncMode === "lan_p2p" && syncStatus.state === "connecting";

  const syncFooterLabel = (() => {
    switch (syncStatus.state) {
      case "connected":
        if (syncMode === "lan_p2p") {
          return syncStatus.connectedPeers === 1
            ? t("sync.footerLanPeerOne")
            : t("sync.footerLanPeers", { count: syncStatus.connectedPeers });
        }
        return t("sync.footerRelaySynced");
      case "connecting":
        return syncMode === "lan_p2p"
          ? t("sync.footerLanListening")
          : t("sync.connecting");
      case "reconnecting":
        return t("sync.reconnecting");
      case "auth_error":
        return t("sync.footerAuthError");
      case "disabled":
      default:
        return t("palette.status.localReady");
    }
  })();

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

  const syncBtnModifier = isLanListening ? "listening" : syncStatus.state;

  return (
    <main
      className="palex-viewport palex-viewport--palette"
      onKeyDown={handlePaletteKeyDown}
    >
      <section className="palex-shell" aria-label={t("app.name")}>
        <header className="palex-search-header">
          <span className="palex-search-icon">
            <SearchIcon size={17} />
          </span>
          <input
            ref={inputRef}
            type="text"
            className="palex-search-input"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setSelectedIndex(0);
            }}
            placeholder={t("palette.searchPlaceholder")}
            aria-label={t("palette.searchAriaLabel")}
            role="combobox"
            aria-expanded="true"
            aria-controls="palex-results-listbox"
            aria-activedescendant={selectedItem ? `palex-row-${selectedItem.id}` : undefined}
            autoComplete="off"
            spellCheck={false}
          />
          {query.length > 0 ? (
            <button
              type="button"
              className="palex-icon-btn"
              aria-label={t("palette.clearSearch")}
              onClick={() => {
                setQuery("");
                setSelectedIndex(0);
                inputRef.current?.focus();
              }}
            >
              <CloseIcon size={14} />
            </button>
          ) : (
            <kbd className="palex-kbd palex-search-kbd">/</kbd>
          )}
        </header>

        <div className="palex-tabs-bar" data-tauri-drag-region>
          <div
            className="palex-tabs-list"
            role="tablist"
            aria-label={t("palette.tabsLabel")}
          >
            {TABS.map((tabId, idx) => {
              const active = tab === tabId;
              const badgeCount = tabCountFor(tabId);
              return (
                <button
                  key={tabId}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  className={`palex-tab-pill${active ? " palex-tab-pill--active" : ""}`}
                  onClick={() => {
                    setTab(tabId);
                    setSelectedIndex(0);
                    inputRef.current?.focus();
                  }}
                  onKeyDown={(e) => handleTabKeyDown(e, idx)}
                >
                  <span>{t(`palette.tabs.${tabId}`)}</span>
                  {badgeCount !== null && (
                    <span className="palex-tab-count ui-tabular">{badgeCount}</span>
                  )}
                </button>
              );
            })}
          </div>
        </div>

        {errorMsg && (
          <div className="palex-error-banner" role="alert">
            <span style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
              <AlertCircleIcon size={15} />
              <span>
                {t("palette.errorTitle")}: {errorMsg}
              </span>
            </span>
            <button
              type="button"
              className="palex-btn palex-btn--sm"
              onClick={() => setRefreshTick((tick) => tick + 1)}
            >
              {t("palette.actions.retry")}
            </button>
          </div>
        )}

        <div className="palex-body">
          <div
            id="palex-results-listbox"
            className="palex-list-pane"
            role="listbox"
            aria-label={t("palette.resultsLabel")}
          >
            {loading ? (
              <div className="palex-skeleton-list" aria-label={t("palette.loading")}>
                {[0, 1, 2, 3].map((slot) => (
                  <div key={slot} className="palex-skeleton-row">
                    <div className="palex-skeleton-tile" />
                    <div className="palex-skeleton-lines">
                      <div className="palex-skeleton-line" />
                      <div className="palex-skeleton-line palex-skeleton-line--short" />
                    </div>
                  </div>
                ))}
              </div>
            ) : items.length === 0 ? (
              renderEmptyState()
            ) : (
              items.map((item, idx) => {
                const isSelected = idx === selectedIndex;
                const displayTitle = renderDisplayTitle(item);
                const displaySubtitle = renderDisplaySubtitle(item);
                const useMatchHighlight =
                  item.matchIndices.length > 0 && displayTitle === item.title;

                return (
                  <div
                    key={item.id}
                    id={`palex-row-${item.id}`}
                    ref={(el) => {
                      rowRefs.current[idx] = el;
                    }}
                    role="option"
                    aria-selected={isSelected}
                    className={`palex-row${isSelected ? " palex-row--selected" : ""}${
                      item.category === "calculator" ? " palex-row--calc" : ""
                    }`}
                    onMouseEnter={() => setSelectedIndex(idx)}
                    onClick={() => {
                      setSelectedIndex(idx);
                      void handleExecute(item, "default");
                    }}
                  >
                    {renderRowIcon(item)}

                    <div className="palex-row-main">
                      <div className="palex-row-title-line">
                        {item.clip?.pinned && (
                          <span
                            className="palex-pin-indicator"
                            aria-label={t("palette.categories.pinned")}
                          >
                            <PinFilledIcon size={12} />
                          </span>
                        )}
                        <span
                          className={`palex-row-title${
                            item.category === "calculator"
                              ? " palex-row-title--calc ui-tabular"
                              : ""
                          }`}
                        >
                          {useMatchHighlight ? (
                            <HighlightedText
                              text={displayTitle}
                              indices={item.matchIndices}
                            />
                          ) : (
                            displayTitle
                          )}
                        </span>
                      </div>
                      <span className="palex-row-subtitle">{displaySubtitle}</span>
                    </div>

                    <div className="palex-row-trail">
                      {item.clip && (
                        <div className="palex-row-actions">
                          <button
                            type="button"
                            className={`palex-icon-btn${
                              item.clip.pinned ? " palex-icon-btn--active" : ""
                            }`}
                            aria-label={
                              item.clip.pinned
                                ? t("palette.actions.unpin")
                                : t("palette.actions.pin")
                            }
                            title={
                              item.clip.pinned
                                ? t("palette.actions.unpin")
                                : t("palette.actions.pin")
                            }
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleTogglePin(item.clip!.id);
                            }}
                          >
                            {item.clip.pinned ? (
                              <PinFilledIcon size={13} />
                            ) : (
                              <PinIcon size={13} />
                            )}
                          </button>
                          <button
                            type="button"
                            className="palex-icon-btn"
                            aria-label={t("palette.actions.copy")}
                            title={t("palette.actions.copy")}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleExecute(item, "copy_plain");
                            }}
                          >
                            <CopyIcon size={13} />
                          </button>
                          <button
                            type="button"
                            className="palex-icon-btn palex-icon-btn--danger"
                            aria-label={t("palette.actions.delete")}
                            title={t("palette.actions.delete")}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleDeleteClip(item.clip!.id);
                            }}
                          >
                            <TrashIcon size={13} />
                          </button>
                        </div>
                      )}

                      {item.category === "calculator" ? (
                        <kbd className="palex-kbd">Enter</kbd>
                      ) : (
                        renderCategoryTag(item)
                      )}
                    </div>
                  </div>
                );
              })
            )}
          </div>

          {selectedClip && (
            <ClipboardPreviewPane
              clip={selectedClip}
              onPin={(id) => void handleTogglePin(id)}
              onCopy={(id) => void handleCopyClip(id)}
              onDelete={(id) => void handleDeleteClip(id)}
            />
          )}
        </div>

        <footer className="palex-footer" data-tauri-drag-region>
          <div className="palex-footer-left">
            <button
              type="button"
              className={`palex-footer-sync-btn palex-footer-sync-btn--${syncBtnModifier}`}
              title={t("sync.openSettings")}
              aria-label={t("sync.openSettings")}
              onClick={() => onOpenSettings("sync")}
            >
              <span className={syncDotClass} aria-hidden="true" />
              <span className="palex-footer-status ui-tabular">{syncFooterLabel}</span>
              {syncStatus.state === "connected" &&
                syncMode === "relay" &&
                typeof syncStatus.latencyMs === "number" && (
                  <span className="palex-footer-latency ui-tabular">
                    {t("sync.latency", { ms: syncStatus.latencyMs })}
                  </span>
                )}
            </button>
            <span className="palex-footer-counts ui-tabular">
              {t("palette.status.counts", {
                apps: indexedAppCount,
                clips: clipboardCount,
              })}
            </span>
          </div>

          <div className="palex-footer-right">
            <div className="palex-hints" aria-hidden="true">
              <span className="palex-hint">
                <kbd className="palex-kbd">Enter</kbd>
                <span>{t("palette.hints.open")}</span>
              </span>
              <span className="palex-hint">
                <kbd className="palex-kbd">{copyShortcut}</kbd>
                <span>{t("palette.hints.copy")}</span>
              </span>
              {selectedClip && (
                <span className="palex-hint">
                  <kbd className="palex-kbd">{pinShortcut}</kbd>
                  <span>{t("palette.hints.pin")}</span>
                </span>
              )}
              <span className="palex-hint">
                <kbd className="palex-kbd">Esc</kbd>
                <span>{t("palette.hints.dismiss")}</span>
              </span>
            </div>

            <div className="palex-footer-controls">
              <button
                type="button"
                className="palex-icon-btn"
                aria-label={t("palette.actions.toggleTheme")}
                title={t("palette.actions.toggleTheme")}
                onClick={onToggleTheme}
              >
                {resolvedTheme === "dark" ? <SunIcon size={14} /> : <MoonIcon size={14} />}
              </button>
              <button
                type="button"
                className="palex-icon-btn"
                aria-label={t("palette.actions.openSettings")}
                title={t("palette.actions.openSettings")}
                onClick={() => onOpenSettings()}
              >
                <SettingsIcon size={14} />
              </button>
            </div>
          </div>
        </footer>
      </section>
    </main>
  );
}
