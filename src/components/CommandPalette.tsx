import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type UIEvent,
} from "react";
import { useI18n } from "../lib/i18n";
import {
  cancelStreamTask,
  centerPaletteWindow,
  copyMergedClips,
  copyTransferFilesToClipboard,
  deleteClip,
  executePaletteItem,
  hidePaletteWindow,
  isTauriRuntime,
  listFileTransfers,
  openTransferFile,
  previewMergedClips,
  pullTransferFile,
  resolveIconSrc,
  revealTransferFile,
  searchPalette,
  startCurrentWindowDragging,
  subscribeClipboardUpdated,
  subscribeFileDropHover,
  subscribePaletteHidden,
  subscribePaletteOpened,
  subscribePendingSendFiles,
  subscribeSearchPatch,
  subscribeTaskStream,
  subscribeTransferUpdated,
  takePendingSendFiles,
  togglePinClip,
} from "../lib/ipc";
import { normalizeExtensionsSettings } from "../lib/mockBackend";
import { formatPrimaryShortcut, isMacPlatform } from "../lib/platform";
import type {
  AutoClearSearchMode,
  ClipboardEntryDto,
  DetailView,
  ExecuteMode,
  ExtensionsSettings,
  FileDropHoverEvent,
  FileTransferDto,
  HomeScreenMode,
  MergeClipsPreviewDto,
  MergeSeparatorPreset,
  PaletteResultItem,
  PaletteTab,
  PastelTone,
  ResolvedTheme,
  ScopeBadgeDto,
  SettingsSectionId,
  SyncStatusDto,
} from "../types/ipc";
import { ClipboardMergePane, resolveMergeSeparator } from "./ClipboardMergePane";
import { platformTagClass } from "./ClipboardPreviewPane";
import { FileTransferPanel } from "./FileTransferPanel";
import { HighlightedText } from "./HighlightedText";
import {
  AlertCircleIcon,
  AlertTriangleIcon,
  AppWindowIcon,
  ClipboardIcon,
  CloseIcon,
  CodeIcon,
  CoinsIcon,
  CopyIcon,
  EqualsIcon,
  FileIcon,
  FileTextIcon,
  FolderIcon,
  GlobeIcon,
  ImageIcon,
  ListChecksIcon,
  MoonIcon,
  PinFilledIcon,
  PinIcon,
  PowerIcon,
  PuzzleIcon,
  RefreshIcon,
  SearchIcon,
  SendIcon,
  ServerIcon,
  SettingsIcon,
  ShieldIcon,
  SunIcon,
  SwatchIcon,
  TerminalIcon,
  TranslateIcon,
  TrashIcon,
  UploadIcon,
} from "./Icons";
import { PaletteDetailPane } from "./PaletteDetailPane";

const TABS: readonly PaletteTab[] = ["all", "apps", "clipboard", "pinned", "commands"];
const PALETTE_PAGE_SIZE = 50;
const ROW_HEIGHT_PX = 54;
const ROW_GAP_PX = 3;
const ROW_STRIDE_PX = ROW_HEIGHT_PX + ROW_GAP_PX;
const LIST_PADDING_Y_PX = 8;
const VIRTUALIZE_THRESHOLD = 40;
const VIRTUAL_OVERSCAN_ROWS = 8;
const DEFAULT_LIST_VIEWPORT_HEIGHT_PX = 360;
const LOAD_MORE_SCROLL_THRESHOLD_PX = 240;
const PAGE_STEP_ROWS = 6;
const MAX_REFRESH_HYDRATE_ITEMS = 1_000;
const MAX_STREAM_BUFFER_CHARS = 65_536;
const POINTER_UNLOCK_THRESHOLD_PX = 4;
const WINDOW_DRAG_THRESHOLD_PX = 4;
const DOUBLE_CLICK_CENTER_DEDUPE_MS = 250;
const INTERACTIVE_DRAG_BLOCK_SELECTOR = [
  "button",
  "a",
  "input",
  "textarea",
  "select",
  "label",
  "summary",
  '[role="button"]',
  '[role="link"]',
  '[role="tab"]',
  '[role="menuitem"]',
  '[role="checkbox"]',
  '[role="radio"]',
  '[role="switch"]',
  '[role="option"]',
  '[contenteditable]:not([contenteditable="false"])',
  '[data-no-window-drag="true"]',
].join(", ");

function isInteractiveDragTarget(target: EventTarget | null): boolean {
  const el =
    target instanceof Element
      ? target
      : target instanceof Node
        ? target.parentElement
        : null;
  if (!el) {
    return false;
  }
  return el.closest(INTERACTIVE_DRAG_BLOCK_SELECTOR) !== null;
}

interface ShortcutItemPayload {
  shortcutKey?: string | null;
  trigger?: string;
  aliases?: string[];
  examples?: string[];
  replaceQuery?: string | null;
  triggerCopy?: string;
  sourceKind?: "builtin" | "dev" | "system" | "quicklink" | "plugin";
}

function readShortcutPayload(item: PaletteResultItem): ShortcutItemPayload | null {
  if (
    item.providerId !== "builtin.shortcuts" &&
    item.providerId !== "shortcuts" &&
    !item.id.startsWith("shortcut:")
  ) {
    return null;
  }
  if (!item.payload || typeof item.payload !== "object") {
    return null;
  }
  return item.payload as ShortcutItemPayload;
}

const COMMAND_LOCALE_KEY: Record<string, string> = {
  "cmd:settings": "palette.commands.settings",
  "cmd:refresh_apps": "palette.commands.refreshApps",
  "cmd:clear_clipboard": "palette.commands.clearClipboard",
  "cmd:toggle_theme": "palette.commands.toggleTheme",
  "cmd:send_files": "palette.commands.sendFiles",
  "cmd:check_updates": "palette.commands.checkUpdates",
  "cmd:quit": "palette.commands.quit",
};

interface PendingConfirmationState {
  item: PaletteResultItem;
  mode: ExecuteMode;
  actionId?: string | null;
  prompt: string;
  commandPreview?: string | null;
}

interface CommandPaletteProps {
  resolvedTheme: ResolvedTheme;
  syncStatus: SyncStatusDto;
  extensions?: ExtensionsSettings;
  homeScreenMode?: HomeScreenMode;
  autoClearSearch?: AutoClearSearchMode;
  onSyncRefreshNeeded?: () => void;
  onToggleTheme: () => void;
  onOpenSettings: (section?: SettingsSectionId) => void;
  onCheckUpdates?: () => void;
  onNotify: (message: string) => void;
}

function detectPrefixScope(
  value: string,
  ext: ExtensionsSettings,
  labels: { files: string; translate: string; shell: string; ssh: string },
): { scope: ScopeBadgeDto; rest: string } | null {
  const match = /^([^\s]+)\s(.*)$/.exec(value);
  if (!match) return null;
  const triggerRaw = match[1];
  const token = triggerRaw.toLowerCase();
  const rest = match[2];

  const fileTrigger = (ext.fileSearch.trigger || "f").toLowerCase();
  if (ext.fileSearch.enabled && (token === fileTrigger || token === "file")) {
    return {
      scope: {
        id: "file_search",
        trigger: triggerRaw,
        label: labels.files,
        tone: "teal",
      },
      rest,
    };
  }

  const trTrigger = (ext.translator.trigger || "tr").toLowerCase();
  if (ext.translator.enabled && (token === trTrigger || token === "fy")) {
    return {
      scope: {
        id: "translator",
        trigger: triggerRaw,
        label: labels.translate,
        tone: "lilac",
      },
      rest,
    };
  }

  const shellTrigger = (ext.shell.trigger || ">").toLowerCase();
  if (ext.shell.enabled && (token === shellTrigger || token === "$")) {
    return {
      scope: {
        id: "shell",
        trigger: triggerRaw,
        label: labels.shell,
        tone: "peach",
      },
      rest,
    };
  }

  if (ext.shell.sshEnabled && token === "ssh") {
    return {
      scope: {
        id: "ssh",
        trigger: "ssh",
        label: labels.ssh,
        tone: "sky",
      },
      rest,
    };
  }

  if (ext.quicklinks.enabled) {
    const ql = ext.quicklinks.items.find((item) => item.keyword.toLowerCase() === token);
    if (ql) {
      return {
        scope: {
          id: `quicklink:${ql.keyword}`,
          trigger: ql.keyword,
          label: ql.title,
          tone: "sky",
        },
        rest,
      };
    }
  }

  return null;
}

function renderBuiltinGlyph(name: string) {
  switch (name) {
    case "folder":
      return <FolderIcon size={16} />;
    case "file":
      return <FileIcon size={16} />;
    case "translate":
    case "languages":
      return <TranslateIcon size={16} />;
    case "terminal":
      return <TerminalIcon size={16} />;
    case "server":
      return <ServerIcon size={16} />;
    case "globe":
    case "network":
      return <GlobeIcon size={16} />;
    case "currency":
      return <CoinsIcon size={16} />;
    case "swatch":
    case "palette":
      return <SwatchIcon size={16} />;
    case "code":
    case "hash":
      return <CodeIcon size={16} />;
    case "power":
      return <PowerIcon size={16} />;
    case "calc":
    case "calculator":
      return <EqualsIcon size={16} />;
    case "app":
      return <AppWindowIcon size={16} />;
    case "clipboard":
      return <ClipboardIcon size={16} />;
    case "search":
      return <SearchIcon size={16} />;
    case "moon":
      return <MoonIcon size={16} />;
    case "contrast":
      return <SunIcon size={16} />;
    case "trash":
      return <TrashIcon size={16} />;
    case "refresh":
      return <RefreshIcon size={16} />;
    case "lock":
      return <ShieldIcon size={16} />;
    default:
      return <PuzzleIcon size={16} />;
  }
}

function appendCappedStream(existing: string, chunk: string): string {
  const combined = existing + chunk;
  if (combined.length <= MAX_STREAM_BUFFER_CHARS) {
    return combined;
  }
  return combined.slice(combined.length - MAX_STREAM_BUFFER_CHARS);
}

export function CommandPalette({
  resolvedTheme,
  syncStatus,
  extensions,
  homeScreenMode = "frequent_first",
  autoClearSearch = "immediately",
  onSyncRefreshNeeded,
  onToggleTheme,
  onOpenSettings,
  onCheckUpdates,
  onNotify,
}: CommandPaletteProps) {
  const { t } = useI18n();
  const isMac = isMacPlatform();
  const copyShortcut = formatPrimaryShortcut("C", isMac);
  const pinShortcut = formatPrimaryShortcut("P", isMac);
  const normalizedExt = useMemo(
    () => normalizeExtensionsSettings(extensions),
    [extensions],
  );

  const [query, setQuery] = useState("");
  const [lockedScope, setLockedScope] = useState<ScopeBadgeDto | null>(null);
  const [responseScope, setResponseScope] = useState<ScopeBadgeDto | null>(null);
  const [pendingProviders, setPendingProviders] = useState<string[]>([]);
  const [tab, setTab] = useState<PaletteTab>("all");
  const [items, setItems] = useState<PaletteResultItem[]>([]);
  const [totalCount, setTotalCount] = useState(0);
  const [hasMore, setHasMore] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [listScrollTop, setListScrollTop] = useState(0);
  const [listViewportHeight, setListViewportHeight] = useState(0);
  const [indexedAppCount, setIndexedAppCount] = useState(0);
  const [clipboardCount, setClipboardCount] = useState(0);
  const [globalPinnedCount, setGlobalPinnedCount] = useState<number | null>(null);
  const [commandCount, setCommandCount] = useState<number | null>(null);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [refreshTick, setRefreshTick] = useState(0);
  const [brokenIcons, setBrokenIcons] = useState<Record<string, true>>({});
  const [activeDetail, setActiveDetail] = useState<DetailView | null>(null);
  const [pendingConfirm, setPendingConfirm] = useState<PendingConfirmationState | null>(null);
  const [multiSelectMode, setMultiSelectMode] = useState(false);
  const [selectedClipIds, setSelectedClipIds] = useState<string[]>([]);
  const [clipMetaById, setClipMetaById] = useState<Record<string, ClipboardEntryDto>>({});
  const [separatorPreset, setSeparatorPreset] = useState<MergeSeparatorPreset>("newline");
  const [customSeparator, setCustomSeparator] = useState(", ");
  const [mergePreview, setMergePreview] = useState<MergeClipsPreviewDto | null>(null);
  const [mergeLoading, setMergeLoading] = useState(false);
  const [mergeError, setMergeError] = useState<string | null>(null);
  const [mergeCopying, setMergeCopying] = useState(false);
  const [transferPanelOpen, setTransferPanelOpen] = useState<boolean>(() => {
    if (typeof window === "undefined" || isTauriRuntime()) return false;
    return new URLSearchParams(window.location.search).get("panel") === "transfer";
  });
  const [transfers, setTransfers] = useState<FileTransferDto[]>([]);
  const [stagedSendPaths, setStagedSendPaths] = useState<string[]>([]);
  const [dropHover, setDropHover] = useState<FileDropHoverEvent>({ active: false, count: 0 });

  const isMergeActive = multiSelectMode || selectedClipIds.length > 0;
  const effectiveSeparator = resolveMergeSeparator(separatorPreset, customSeparator);
  const selectedOrderByClipId = useMemo(() => {
    const map = new Map<string, number>();
    selectedClipIds.forEach((id, idx) => {
      map.set(id, idx + 1);
    });
    return map;
  }, [selectedClipIds]);

  const inputRef = useRef<HTMLInputElement | null>(null);
  const listPaneRef = useRef<HTMLDivElement | null>(null);
  const rowRefs = useRef<Array<HTMLDivElement | null>>([]);
  const queryIdRef = useRef(0);
  const searchSessionRef = useRef(0);
  const loadingMoreRef = useRef(false);
  const nextOffsetRef = useRef(0);
  const scrollRafRef = useRef<number | null>(null);
  const shouldScrollSelectionRef = useRef(false);
  const selectedIdRef = useRef<string | null>(null);
  const selectedClipIdsRef = useRef<string[]>([]);
  selectedClipIdsRef.current = selectedClipIds;
  const itemsLengthRef = useRef(0);
  itemsLengthRef.current = items.length;
  const hasMoreRef = useRef(false);
  hasMoreRef.current = hasMore;
  const baseItemsRef = useRef<PaletteResultItem[]>([]);
  const patchedByProviderRef = useRef<Map<string, PaletteResultItem[]>>(new Map());
  const canPaginateCurrentView =
    tab === "clipboard" ||
    tab === "pinned" ||
    tab === "apps" ||
    tab === "commands" ||
    (tab === "all" &&
      !lockedScope &&
      !responseScope &&
      pendingProviders.length === 0 &&
      patchedByProviderRef.current.size === 0);
  const paginationAllowedRef = useRef(false);
  paginationAllowedRef.current = canPaginateCurrentView;
  const activeTaskIdRef = useRef<string | null>(null);
  const justCopiedRef = useRef(false);
  const pointerSelectionEnabledRef = useRef(false);
  const pointerLockOriginRef = useRef<{ x: number; y: number } | null>(null);
  const userMovedSelectionRef = useRef(false);
  const lastSearchKeyRef = useRef<string | null>(null);
  const autoClearSearchRef = useRef<AutoClearSearchMode>(autoClearSearch);
  autoClearSearchRef.current = autoClearSearch;
  const onSyncRefreshNeededRef = useRef<(() => void) | undefined>(onSyncRefreshNeeded);
  onSyncRefreshNeededRef.current = onSyncRefreshNeeded;
  const isWindowHiddenRef = useRef(false);
  const pendingClipboardRefreshRef = useRef(false);
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const lastCenteredAtRef = useRef(0);

  const setDocumentWindowHidden = useCallback((hidden: boolean) => {
    if (typeof document === "undefined") {
      return;
    }
    if (hidden) {
      document.documentElement.dataset.windowHidden = "true";
    } else {
      delete document.documentElement.dataset.windowHidden;
    }
  }, []);

  const cancelPendingWindowDrag = useCallback(() => {
    if (dragCleanupRef.current) {
      dragCleanupRef.current();
      dragCleanupRef.current = null;
    }
  }, []);

  useEffect(() => {
    return () => {
      cancelPendingWindowDrag();
    };
  }, [cancelPendingWindowDrag]);

  const handleCenterPalette = useCallback(() => {
    const now = Date.now();
    if (now - lastCenteredAtRef.current < DOUBLE_CLICK_CENTER_DEDUPE_MS) {
      return;
    }
    lastCenteredAtRef.current = now;
    cancelPendingWindowDrag();
    void centerPaletteWindow().catch(() => {
      // Ignore centering failures outside the desktop host runtime.
    });
    inputRef.current?.focus();
    onNotify(t("toast.paletteCentered"));
  }, [cancelPendingWindowDrag, onNotify, t]);

  const handleChromeMouseDown = useCallback(
    (event: ReactMouseEvent<HTMLElement>) => {
      if (event.button !== 0 || isInteractiveDragTarget(event.target)) {
        return;
      }
      if (event.detail >= 2) {
        event.preventDefault();
        handleCenterPalette();
        return;
      }
      if (!isTauriRuntime()) {
        return;
      }
      cancelPendingWindowDrag();
      const startX = event.clientX;
      const startY = event.clientY;
      const onMouseMove = (moveEvent: globalThis.MouseEvent) => {
        if ((moveEvent.buttons & 1) === 0) {
          cancelPendingWindowDrag();
          return;
        }
        const dx = Math.abs(moveEvent.clientX - startX);
        const dy = Math.abs(moveEvent.clientY - startY);
        if (dx >= WINDOW_DRAG_THRESHOLD_PX || dy >= WINDOW_DRAG_THRESHOLD_PX) {
          cancelPendingWindowDrag();
          void startCurrentWindowDragging().catch(() => {
            // Ignore drag errors if the window lost focus mid-gesture.
          });
        }
      };
      const onCancel = () => {
        cancelPendingWindowDrag();
      };
      window.addEventListener("mousemove", onMouseMove);
      window.addEventListener("mouseup", onCancel);
      window.addEventListener("blur", onCancel);
      dragCleanupRef.current = () => {
        window.removeEventListener("mousemove", onMouseMove);
        window.removeEventListener("mouseup", onCancel);
        window.removeEventListener("blur", onCancel);
      };
    },
    [cancelPendingWindowDrag, handleCenterPalette],
  );

  const handleChromeDoubleClick = useCallback(
    (event: ReactMouseEvent<HTMLElement>) => {
      if (isInteractiveDragTarget(event.target)) {
        return;
      }
      event.preventDefault();
      handleCenterPalette();
    },
    [handleCenterPalette],
  );

  const lockPointerSelection = useCallback(() => {
    pointerSelectionEnabledRef.current = false;
    pointerLockOriginRef.current = null;
  }, []);

  const resetSelectionToFirst = useCallback(() => {
    lockPointerSelection();
    userMovedSelectionRef.current = false;
    shouldScrollSelectionRef.current = false;
    setSelectedIndex(0);
    setListScrollTop(0);
    if (listPaneRef.current) {
      listPaneRef.current.scrollTop = 0;
    }
  }, [lockPointerSelection]);

  const handleRowMouseMove = useCallback(
    (idx: number, event: ReactMouseEvent<HTMLDivElement>) => {
      const pos = { x: event.clientX, y: event.clientY };
      if (!pointerSelectionEnabledRef.current) {
        const origin = pointerLockOriginRef.current;
        if (!origin) {
          pointerLockOriginRef.current = pos;
          return;
        }
        if (
          Math.abs(pos.x - origin.x) < POINTER_UNLOCK_THRESHOLD_PX &&
          Math.abs(pos.y - origin.y) < POINTER_UNLOCK_THRESHOLD_PX
        ) {
          return;
        }
        pointerSelectionEnabledRef.current = true;
      }
      userMovedSelectionRef.current = true;
      setSelectedIndex((prev) => (prev === idx ? prev : idx));
    },
    [],
  );

  const handleRowMouseEnter = useCallback((idx: number) => {
    if (!pointerSelectionEnabledRef.current) {
      return;
    }
    userMovedSelectionRef.current = true;
    setSelectedIndex((prev) => (prev === idx ? prev : idx));
  }, []);

  const resetPaletteState = useCallback(() => {
    justCopiedRef.current = false;
    searchSessionRef.current += 1;
    loadingMoreRef.current = false;
    nextOffsetRef.current = 0;
    patchedByProviderRef.current.clear();
    activeTaskIdRef.current = null;
    setQuery("");
    setLockedScope(null);
    setResponseScope(null);
    setPendingProviders([]);
    setTab("all");
    setTotalCount(0);
    setHasMore(false);
    setLoadingMore(false);
    resetSelectionToFirst();
    setActiveDetail(null);
    setPendingConfirm(null);
    setMultiSelectMode(false);
    setSelectedClipIds([]);
    setClipMetaById({});
    setMergePreview(null);
    setMergeError(null);
    setMergeLoading(false);
    setErrorMsg(null);
  }, [resetSelectionToFirst]);

  const syncClipMetaForSelected = useCallback((loadedItems: PaletteResultItem[]) => {
    const selectedSet = new Set(selectedClipIdsRef.current);
    if (selectedSet.size === 0) {
      setClipMetaById((prev) => (Object.keys(prev).length === 0 ? prev : {}));
      return;
    }
    setClipMetaById((prev) => {
      const next: Record<string, ClipboardEntryDto> = {};
      let changed = false;
      for (const id of selectedSet) {
        if (prev[id]) {
          next[id] = prev[id];
        }
      }
      if (Object.keys(next).length !== Object.keys(prev).length) {
        changed = true;
      }
      for (const entry of loadedItems) {
        if (entry.clip && selectedSet.has(entry.clip.id) && next[entry.clip.id] !== entry.clip) {
          next[entry.clip.id] = entry.clip;
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, []);

  const scopeLabels = useMemo(
    () => ({
      files: t("palette.scopes.files"),
      translate: t("palette.scopes.translate"),
      shell: t("palette.scopes.shell"),
      ssh: t("palette.scopes.ssh"),
    }),
    [t],
  );

  useEffect(() => {
    if (isWindowHiddenRef.current) {
      pendingClipboardRefreshRef.current = true;
      return;
    }
    let active = true;
    const currentQueryId = ++queryIdRef.current;
    const currentSession = ++searchSessionRef.current;
    const searchKey = `${query}\0${lockedScope?.id ?? ""}\0${tab}`;
    const isNewSearch = lastSearchKeyRef.current !== searchKey;
    lastSearchKeyRef.current = searchKey;
    loadingMoreRef.current = false;
    setLoadingMore(false);
    patchedByProviderRef.current.clear();
    setErrorMsg(null);
    setPendingConfirm(null);

    const runSearch = async () => {
      try {
        const res = await searchPalette({
          query,
          tab,
          limit: PALETTE_PAGE_SIZE,
          queryId: currentQueryId,
          scope: lockedScope?.id ?? null,
        });
        if (!active || currentQueryId !== queryIdRef.current) return;

        let combinedItems = res.items;
        let latestRes = res;
        let pageHasMore =
          typeof res.hasMore === "boolean"
            ? res.hasMore
            : res.items.length < res.totalCount;

        // Preserve deeper scroll windows on in-place refreshes (e.g. pin/delete at row #180).
        if (!isNewSearch && itemsLengthRef.current > PALETTE_PAGE_SIZE && pageHasMore) {
          const targetLoaded = Math.min(itemsLengthRef.current, MAX_REFRESH_HYDRATE_ITEMS);
          const seenIds = new Set(combinedItems.map((entry) => entry.id));
          let cursor = combinedItems.length;
          while (cursor < targetLoaded && pageHasMore) {
            const pageRes = await searchPalette({
              query,
              tab,
              limit: PALETTE_PAGE_SIZE,
              offset: cursor,
              queryId: currentQueryId,
              scope: lockedScope?.id ?? null,
            });
            if (!active || currentQueryId !== queryIdRef.current) return;
            latestRes = pageRes;
            if (pageRes.items.length === 0) {
              pageHasMore = false;
              break;
            }
            const nextBatch = pageRes.items.filter((entry) => !seenIds.has(entry.id));
            for (const entry of nextBatch) {
              seenIds.add(entry.id);
            }
            combinedItems = [...combinedItems, ...nextBatch];
            cursor += pageRes.items.length;
            pageHasMore =
              typeof pageRes.hasMore === "boolean"
                ? pageRes.hasMore
                : cursor < pageRes.totalCount;
          }
        }

        if (
          !active ||
          currentQueryId !== queryIdRef.current ||
          currentSession !== searchSessionRef.current
        ) {
          return;
        }

        nextOffsetRef.current = combinedItems.length;
        baseItemsRef.current = combinedItems;
        setItems(combinedItems);
        setTotalCount(Math.max(latestRes.totalCount, combinedItems.length));
        setHasMore(pageHasMore);
        syncClipMetaForSelected(combinedItems);
        setIndexedAppCount(latestRes.indexedAppCount);
        setClipboardCount(latestRes.clipboardCount);
        if (typeof latestRes.commandCount === "number") {
          setCommandCount(latestRes.commandCount);
        } else if (tab === "commands" && query.trim().length === 0) {
          setCommandCount(combinedItems.length);
        }
        if (typeof latestRes.pinnedCount === "number") {
          setGlobalPinnedCount(latestRes.pinnedCount);
        } else {
          const isUnfilteredClipQuery =
            query.trim().length === 0 && !lockedScope && !latestRes.activeScope;
          if (
            isUnfilteredClipQuery &&
            (tab === "all" || tab === "clipboard" || tab === "pinned")
          ) {
            const exactPinned = combinedItems.reduce(
              (acc, item) =>
                item.category === "clipboard" && item.clip?.pinned ? acc + 1 : acc,
              0,
            );
            setGlobalPinnedCount(exactPinned);
          } else if (latestRes.clipboardCount === 0) {
            setGlobalPinnedCount(0);
          }
        }
        setResponseScope(latestRes.activeScope ?? null);
        setPendingProviders(latestRes.pendingProviders ?? []);
        setSelectedIndex((prev) => {
          if (combinedItems.length === 0) return 0;
          if (isNewSearch || !userMovedSelectionRef.current) return 0;
          return prev < combinedItems.length ? prev : combinedItems.length - 1;
        });
        if (isNewSearch) {
          setListScrollTop(0);
          if (listPaneRef.current) {
            listPaneRef.current.scrollTop = 0;
          }
        }
      } catch (err) {
        if (!active || currentQueryId !== queryIdRef.current) return;
        setErrorMsg(
          err instanceof Error && err.message
            ? err.message
            : t("palette.errorFallback"),
        );
      } finally {
        if (active && currentQueryId === queryIdRef.current) {
          setLoading(false);
        }
      }
    };

    void runSearch();
    return () => {
      active = false;
    };
  }, [query, lockedScope?.id, tab, homeScreenMode, refreshTick, syncClipMetaForSelected, t]);

  const loadMoreItems = useCallback(async () => {
    if (loadingMoreRef.current || !hasMoreRef.current || !paginationAllowedRef.current) {
      return;
    }
    const session = searchSessionRef.current;
    const activeQueryId = queryIdRef.current;
    const requestOffset = nextOffsetRef.current;
    loadingMoreRef.current = true;
    setLoadingMore(true);

    try {
      const res = await searchPalette({
        query,
        tab,
        limit: PALETTE_PAGE_SIZE,
        offset: requestOffset,
        queryId: activeQueryId,
        scope: lockedScope?.id ?? null,
      });
      if (session !== searchSessionRef.current || activeQueryId !== queryIdRef.current) {
        return;
      }
      nextOffsetRef.current = requestOffset + res.items.length;
      let nextLength = itemsLengthRef.current;
      setItems((prev) => {
        if (res.items.length === 0) {
          nextLength = prev.length;
          return prev;
        }
        const existingIds = new Set(prev.map((entry) => entry.id));
        const appended = res.items.filter((entry) => !existingIds.has(entry.id));
        if (appended.length === 0) {
          nextLength = prev.length;
          return prev;
        }
        const next = [...prev, ...appended];
        baseItemsRef.current = next;
        nextLength = next.length;
        return next;
      });
      syncClipMetaForSelected(res.items);
      setIndexedAppCount(res.indexedAppCount);
      setClipboardCount(res.clipboardCount);
      if (typeof res.pinnedCount === "number") {
        setGlobalPinnedCount(res.pinnedCount);
      }
      if (typeof res.commandCount === "number") {
        setCommandCount(res.commandCount);
      }
      setTotalCount(Math.max(res.totalCount, nextLength));
      const computedHasMore =
        res.items.length > 0 &&
        (typeof res.hasMore === "boolean"
          ? res.hasMore
          : requestOffset + res.items.length < res.totalCount);
      setHasMore(computedHasMore);
    } catch (err) {
      if (session === searchSessionRef.current) {
        setErrorMsg(
          err instanceof Error && err.message
            ? err.message
            : t("palette.errorFallback"),
        );
      }
    } finally {
      if (session === searchSessionRef.current) {
        loadingMoreRef.current = false;
        setLoadingMore(false);
      }
    }
  }, [lockedScope?.id, query, syncClipMetaForSelected, t, tab]);

  useEffect(() => {
    let unlistenClipboard: (() => void) | null = null;
    let unlistenPatch: (() => void) | null = null;
    let unlistenTask: (() => void) | null = null;
    let unlistenTransfer: (() => void) | null = null;
    let unlistenPendingSend: (() => void) | null = null;
    let unlistenDropHover: (() => void) | null = null;
    let mounted = true;

    const refreshTransfersAndPending = async () => {
      try {
        const [loadedTransfers, pendingPaths] = await Promise.all([
          listFileTransfers(),
          takePendingSendFiles(),
        ]);
        if (!mounted) return;
        setTransfers(loadedTransfers);
        if (pendingPaths.length > 0) {
          setStagedSendPaths((prev) => Array.from(new Set([...prev, ...pendingPaths])));
          setTransferPanelOpen(true);
        }
      } catch {
        // Ignore transient transfer list load error.
      }
    };
    void refreshTransfersAndPending();

    void subscribeTransferUpdated((dto) => {
      if (!mounted) return;
      setTransfers((prev) => {
        const idx = prev.findIndex((item) => item.transferId === dto.transferId);
        if (idx >= 0) {
          const next = [...prev];
          next[idx] = dto;
          return next;
        }
        return [dto, ...prev];
      });
    }).then((fn) => {
      if (mounted) unlistenTransfer = fn;
      else fn();
    });

    void subscribePendingSendFiles((paths) => {
      if (!mounted || paths.length === 0) return;
      void takePendingSendFiles().catch(() => []);
      setStagedSendPaths((prev) => Array.from(new Set([...prev, ...paths])));
      setTransferPanelOpen(true);
    }).then((fn) => {
      if (mounted) unlistenPendingSend = fn;
      else fn();
    });

    void subscribeFileDropHover((evt) => {
      if (!mounted) return;
      setDropHover(evt);
    }).then((fn) => {
      if (mounted) unlistenDropHover = fn;
      else fn();
    });

    void subscribeClipboardUpdated(() => {
      if (!mounted) return;
      if (isWindowHiddenRef.current) {
        pendingClipboardRefreshRef.current = true;
        return;
      }
      setRefreshTick((tick) => tick + 1);
    }).then((fn) => {
      if (mounted) {
        unlistenClipboard = fn;
      } else {
        fn();
      }
    });

    void subscribeSearchPatch((patch) => {
      if (!mounted) return;
      if (patch.queryId !== queryIdRef.current) {
        return;
      }
      patchedByProviderRef.current.set(patch.providerId, patch.items);
      const patchedIds = new Set(patchedByProviderRef.current.keys());
      const mergedMap = new Map<string, PaletteResultItem>();
      for (const baseItem of baseItemsRef.current) {
        if (baseItem.providerId && patchedIds.has(baseItem.providerId)) {
          continue;
        }
        mergedMap.set(baseItem.id, baseItem);
      }
      for (const providerItems of patchedByProviderRef.current.values()) {
        for (const item of providerItems) {
          mergedMap.set(item.id, item);
        }
      }
      const merged = Array.from(mergedMap.values()).sort((a, b) => b.score - a.score);
      const prevSelectedId = selectedIdRef.current;
      setItems(merged);
      setSelectedIndex((prev) => {
        if (merged.length === 0) return 0;
        if (!userMovedSelectionRef.current) return 0;
        if (prevSelectedId) {
          const stableIdx = merged.findIndex((entry) => entry.id === prevSelectedId);
          if (stableIdx >= 0) return stableIdx;
        }
        return prev < merged.length ? prev : 0;
      });
      if (patch.done) {
        setPendingProviders((prev) => prev.filter((id) => id !== patch.providerId));
      }
    }).then((fn) => {
      if (mounted) {
        unlistenPatch = fn;
      } else {
        fn();
      }
    });

    void subscribeTaskStream((evt) => {
      if (!mounted) return;
      setActiveDetail((prev) => {
        if (
          prev &&
          prev.kind === "terminal_stream" &&
          (prev.taskId === evt.taskId || activeTaskIdRef.current === evt.taskId)
        ) {
          return {
            ...prev,
            taskId: evt.taskId,
            command: evt.command || prev.command,
            cwd: evt.cwd ?? prev.cwd,
            stdout:
              evt.stream === "stdout"
                ? appendCappedStream(prev.stdout, evt.chunk)
                : prev.stdout,
            stderr:
              evt.stream === "stderr"
                ? appendCappedStream(prev.stderr, evt.chunk)
                : prev.stderr,
            running: !evt.done,
            exitCode: evt.done ? (evt.exitCode ?? prev.exitCode ?? 0) : prev.exitCode,
            durationMs: evt.durationMs ?? prev.durationMs,
          };
        }
        return prev;
      });
    }).then((fn) => {
      if (mounted) {
        unlistenTask = fn;
      } else {
        fn();
      }
    });

    return () => {
      mounted = false;
      if (unlistenClipboard) unlistenClipboard();
      if (unlistenPatch) unlistenPatch();
      if (unlistenTask) unlistenTask();
      if (unlistenTransfer) unlistenTransfer();
      if (unlistenPendingSend) unlistenPendingSend();
      if (unlistenDropHover) unlistenDropHover();
    };
  }, []);

  useEffect(() => {
    inputRef.current?.focus();
    const handleWindowFocus = () => {
      justCopiedRef.current = false;
      lockPointerSelection();
      if (isWindowHiddenRef.current) {
        isWindowHiddenRef.current = false;
        setDocumentWindowHidden(false);
        if (pendingClipboardRefreshRef.current) {
          pendingClipboardRefreshRef.current = false;
          setRefreshTick((tick) => tick + 1);
        }
      }
      inputRef.current?.focus();
    };
    const handleWindowBlur = () => {
      justCopiedRef.current = false;
    };
    const handleWindowMouseMove = (event: globalThis.MouseEvent) => {
      const pos = { x: event.clientX, y: event.clientY };
      if (!pointerSelectionEnabledRef.current) {
        const origin = pointerLockOriginRef.current;
        if (!origin) {
          pointerLockOriginRef.current = pos;
          return;
        }
        if (
          Math.abs(pos.x - origin.x) >= POINTER_UNLOCK_THRESHOLD_PX ||
          Math.abs(pos.y - origin.y) >= POINTER_UNLOCK_THRESHOLD_PX
        ) {
          pointerSelectionEnabledRef.current = true;
        }
      }
    };
    window.addEventListener("focus", handleWindowFocus);
    window.addEventListener("blur", handleWindowBlur);
    window.addEventListener("mousemove", handleWindowMouseMove, { passive: true });

    let mounted = true;
    let unlistenOpened: (() => void) | null = null;
    let unlistenHidden: (() => void) | null = null;

    void subscribePaletteHidden(() => {
      if (!mounted) return;
      isWindowHiddenRef.current = true;
      setDocumentWindowHidden(true);
      justCopiedRef.current = false;
      lockPointerSelection();
      if (autoClearSearchRef.current === "immediately") {
        resetPaletteState();
        // Release list DOM rows, SVGs, and decoded thumbnails while hidden.
        baseItemsRef.current = [];
        rowRefs.current = [];
        setItems([]);
        setBrokenIcons({});
        pendingClipboardRefreshRef.current = true;
      } else {
        if (selectedClipIdsRef.current.length === 0) {
          setClipMetaById((prev) => (Object.keys(prev).length === 0 ? prev : {}));
        }
        if (itemsLengthRef.current > PALETTE_PAGE_SIZE) {
          setItems((prev) => {
            const trimmed = prev.slice(0, PALETTE_PAGE_SIZE);
            baseItemsRef.current = trimmed;
            nextOffsetRef.current = trimmed.length;
            return trimmed;
          });
        }
      }
    }).then((fn) => {
      if (mounted) {
        unlistenHidden = fn;
      } else {
        fn();
      }
    });

    void subscribePaletteOpened((event) => {
      if (!mounted) return;
      isWindowHiddenRef.current = false;
      setDocumentWindowHidden(false);
      justCopiedRef.current = false;
      lockPointerSelection();
      if (event.shouldClear) {
        resetPaletteState();
      }
      if (event.shouldClear || event.refreshNeeded || pendingClipboardRefreshRef.current) {
        pendingClipboardRefreshRef.current = false;
        setRefreshTick((tick) => tick + 1);
      }
      if (event.syncRefreshNeeded) {
        onSyncRefreshNeededRef.current?.();
      }
      void Promise.all([listFileTransfers(), takePendingSendFiles()])
        .then(([loadedTransfers, pendingPaths]) => {
          if (!mounted) return;
          setTransfers(loadedTransfers);
          if (pendingPaths.length > 0) {
            setStagedSendPaths((prev) => Array.from(new Set([...prev, ...pendingPaths])));
            setTransferPanelOpen(true);
          }
        })
        .catch(() => {});
      inputRef.current?.focus();
    }).then((fn) => {
      if (mounted) {
        unlistenOpened = fn;
      } else {
        fn();
      }
    });

    return () => {
      mounted = false;
      setDocumentWindowHidden(false);
      window.removeEventListener("focus", handleWindowFocus);
      window.removeEventListener("blur", handleWindowBlur);
      window.removeEventListener("mousemove", handleWindowMouseMove);
      if (unlistenHidden) unlistenHidden();
      if (unlistenOpened) unlistenOpened();
    };
  }, [lockPointerSelection, resetPaletteState, setDocumentWindowHidden]);

  useEffect(() => {
    const el = listPaneRef.current;
    if (!el) return;
    const syncHeight = () => {
      const next = el.clientHeight;
      if (next > 0) {
        setListViewportHeight((prev) => (prev === next ? prev : next));
      }
    };
    syncHeight();
    if (typeof ResizeObserver === "undefined") {
      return;
    }
    const observer = new ResizeObserver(syncHeight);
    observer.observe(el);
    return () => {
      observer.disconnect();
    };
  }, []);

  useEffect(() => {
    return () => {
      if (scrollRafRef.current !== null && typeof window !== "undefined") {
        window.cancelAnimationFrame(scrollRafRef.current);
        scrollRafRef.current = null;
      }
    };
  }, []);

  useLayoutEffect(() => {
    if (!shouldScrollSelectionRef.current) {
      return;
    }
    shouldScrollSelectionRef.current = false;
    const container = listPaneRef.current;
    if (container && container.clientHeight > 0) {
      const rowTop = LIST_PADDING_Y_PX + selectedIndex * ROW_STRIDE_PX;
      const rowBottom = rowTop + ROW_HEIGHT_PX;
      const viewTop = container.scrollTop;
      const viewBottom = viewTop + container.clientHeight;
      if (rowTop < viewTop + LIST_PADDING_Y_PX) {
        const nextScrollTop = Math.max(0, rowTop - LIST_PADDING_Y_PX);
        container.scrollTop = nextScrollTop;
        setListScrollTop(nextScrollTop);
      } else if (rowBottom > viewBottom - LIST_PADDING_Y_PX) {
        const nextScrollTop = Math.max(
          0,
          rowBottom - container.clientHeight + LIST_PADDING_Y_PX,
        );
        container.scrollTop = nextScrollTop;
        setListScrollTop(nextScrollTop);
      }
      return;
    }
    const activeRow = rowRefs.current[selectedIndex];
    if (activeRow && typeof activeRow.scrollIntoView === "function") {
      activeRow.scrollIntoView({ block: "nearest" });
    }
  }, [selectedIndex]);

  useEffect(() => {
    if (
      hasMore &&
      canPaginateCurrentView &&
      items.length > 0 &&
      selectedIndex >= items.length - 10
    ) {
      void loadMoreItems();
    }
  }, [canPaginateCurrentView, hasMore, items.length, loadMoreItems, selectedIndex]);

  const handleListScroll = useCallback(
    (event: UIEvent<HTMLDivElement>) => {
      const el = event.currentTarget;
      const nextTop = el.scrollTop;
      if (el.clientHeight > 0 && el.clientHeight !== listViewportHeight) {
        setListViewportHeight(el.clientHeight);
      }
      if (typeof window !== "undefined" && typeof window.requestAnimationFrame === "function") {
        if (scrollRafRef.current !== null) {
          window.cancelAnimationFrame(scrollRafRef.current);
        }
        scrollRafRef.current = window.requestAnimationFrame(() => {
          scrollRafRef.current = null;
          setListScrollTop(nextTop);
        });
      } else {
        setListScrollTop(nextTop);
      }
      if (
        hasMoreRef.current &&
        paginationAllowedRef.current &&
        el.scrollHeight > 0 &&
        nextTop + el.clientHeight >= el.scrollHeight - LOAD_MORE_SCROLL_THRESHOLD_PX
      ) {
        void loadMoreItems();
      }
    },
    [listViewportHeight, loadMoreItems],
  );

  const selectedItem = items[selectedIndex] ?? null;
  selectedIdRef.current = selectedItem?.id ?? null;

  const selectedClip =
    selectedItem?.category === "clipboard" && selectedItem.clip
      ? selectedItem.clip
      : null;

  const displayedScope = lockedScope ?? responseScope;

  const handleCopyTextDirect = useCallback(
    async (text: string, toastMessage?: string) => {
      if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
        try {
          await navigator.clipboard.writeText(text);
        } catch {
          // Ignore clipboard write restrictions in headless contexts.
        }
      }
      justCopiedRef.current = true;
      inputRef.current?.focus();
      onNotify(toastMessage ?? t("toast.copied"));
    },
    [onNotify, t],
  );

  const applyInputValue = useCallback(
    (nextValue: string, allowScopeDetect: boolean) => {
      justCopiedRef.current = false;
      setPendingConfirm(null);
      setActiveDetail(null);
      activeTaskIdRef.current = null;
      if (allowScopeDetect && !lockedScope && tab === "all") {
        const detected = detectPrefixScope(nextValue, normalizedExt, scopeLabels);
        if (detected) {
          setLockedScope(detected.scope);
          setQuery(detected.rest);
          resetSelectionToFirst();
          return;
        }
      }
      setQuery(nextValue);
      resetSelectionToFirst();
    },
    [lockedScope, normalizedExt, resetSelectionToFirst, scopeLabels, tab],
  );

  const handleExitScope = useCallback(() => {
    justCopiedRef.current = false;
    setLockedScope(null);
    setResponseScope(null);
    setPendingConfirm(null);
    setActiveDetail(null);
    if (!lockedScope) {
      setQuery("");
    }
    resetSelectionToFirst();
    inputRef.current?.focus();
  }, [lockedScope, resetSelectionToFirst]);

  const handleExecute = useCallback(
    async (
      item: PaletteResultItem,
      mode: ExecuteMode = "default",
      actionId?: string | null,
      confirmed?: boolean,
    ) => {
      try {
        const res = await executePaletteItem({
          id: item.id,
          category: item.category,
          mode,
          ...(actionId ? { actionId } : {}),
          ...(item.providerId ? { providerId: item.providerId } : {}),
          ...(item.payload !== undefined ? { payload: item.payload } : {}),
          ...(confirmed !== undefined ? { confirmed } : {}),
        });

        if (res.needsConfirmation) {
          justCopiedRef.current = false;
          setPendingConfirm({
            item,
            mode,
            actionId,
            prompt: res.needsConfirmation.prompt,
            commandPreview: res.needsConfirmation.commandPreview,
          });
          return;
        }

        setPendingConfirm(null);

        if (typeof res.replaceQuery === "string" && res.replaceQuery.length > 0) {
          justCopiedRef.current = false;
          setTab("all");
          setLockedScope(null);
          setResponseScope(null);
          const detected = detectPrefixScope(
            res.replaceQuery,
            normalizedExt,
            scopeLabels,
          );
          if (detected) {
            setLockedScope(detected.scope);
            setQuery(detected.rest);
          } else {
            setQuery(res.replaceQuery);
          }
          resetSelectionToFirst();
          setActiveDetail(null);
          activeTaskIdRef.current = null;
          inputRef.current?.focus();
          if (res.message) {
            onNotify(res.message);
          }
          return;
        }

        if (res.detail) {
          justCopiedRef.current = false;
          setActiveDetail(res.detail);
          if (res.detail.kind === "terminal_stream") {
            activeTaskIdRef.current = res.taskId ?? res.detail.taskId ?? null;
          }
        }

        if (res.action === "open_file_transfer") {
          void Promise.all([listFileTransfers(), takePendingSendFiles()])
            .then(([loadedTransfers, pendingPaths]) => {
              setTransfers(loadedTransfers);
              if (pendingPaths.length > 0) {
                setStagedSendPaths((prev) => Array.from(new Set([...prev, ...pendingPaths])));
              }
            })
            .catch(() => {});
          setTransferPanelOpen(true);
          return;
        }
        if (res.action === "pulled_file_transfer") {
          void listFileTransfers()
            .then((loaded) => setTransfers(loaded))
            .catch(() => {});
          setTransferPanelOpen(true);
          onNotify(t("transfer.toasts.pullStarted"));
          return;
        }
        if (res.action === "open_settings") {
          const validSections: SettingsSectionId[] = [
            "general",
            "clipboard",
            "privacy",
            "sync",
            "extensions",
            "appearance",
          ];
          const targetSection = validSections.includes(res.message as SettingsSectionId)
            ? (res.message as SettingsSectionId)
            : undefined;
          onOpenSettings(targetSection);
          return;
        }
        if (res.action === "check_updates") {
          onOpenSettings("general");
          if (!isTauriRuntime()) {
            onCheckUpdates?.();
          }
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
          justCopiedRef.current = true;
          inputRef.current?.focus();
          onNotify(t("toast.copiedValue", { value: res.message || item.calculatorValue || "" }));
          return;
        }
        if (
          res.action === "copied_clip" ||
          res.action === "copied_plain" ||
          res.action === "copied_path" ||
          res.action === "copied_text"
        ) {
          justCopiedRef.current = true;
          inputRef.current?.focus();
          onNotify(t("toast.copied"));
          return;
        }
        if (res.action.startsWith("copied_")) {
          justCopiedRef.current = true;
          inputRef.current?.focus();
          onNotify(res.message || t("toast.copied"));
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
        if (res.message && !res.detail) {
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
    [
      indexedAppCount,
      normalizedExt,
      onCheckUpdates,
      onNotify,
      onOpenSettings,
      scopeLabels,
      t,
    ],
  );

  const handleCancelTask = useCallback(
    async (taskId: string) => {
      try {
        await cancelStreamTask({ taskId });
        onNotify(t("toast.taskCancelled"));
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

  const handleOpenInTerminal = useCallback(
    (command: string, cwd?: string | null) => {
      if (selectedItem && selectedItem.providerId === "shell") {
        void handleExecute(selectedItem, "default", "open_terminal");
        return;
      }
      onNotify(
        t("toast.openedTerminal", {
          target: cwd ? `${command} (${cwd})` : command,
        }),
      );
    },
    [handleExecute, onNotify, selectedItem, t],
  );

  const handleTogglePin = useCallback(
    async (clipId: string) => {
      try {
        justCopiedRef.current = false;
        const res = await togglePinClip({ id: clipId });
        if (
          query.trim().length > 0 ||
          lockedScope !== null ||
          responseScope !== null ||
          tab === "apps" ||
          tab === "commands"
        ) {
          setGlobalPinnedCount((prev) =>
            prev === null ? null : Math.max(0, prev + (res.pinned ? 1 : -1)),
          );
        }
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
    [lockedScope, onNotify, query, responseScope, t, tab],
  );

  useEffect(() => {
    if (selectedClipIds.length === 0) {
      setMergePreview(null);
      setMergeError(null);
      setMergeLoading(false);
      return;
    }

    let cancelled = false;
    setMergeLoading(true);
    setMergeError(null);

    void previewMergedClips({
      ids: selectedClipIds,
      separator: effectiveSeparator,
    })
      .then((plan) => {
        if (!cancelled) {
          setMergePreview(plan);
          setMergeLoading(false);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setMergePreview(null);
          setMergeError(
            err instanceof Error && err.message
              ? err.message
              : t("palette.errorFallback"),
          );
          setMergeLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [effectiveSeparator, refreshTick, selectedClipIds, t]);

  const handleCancelMultiSelect = useCallback(() => {
    justCopiedRef.current = false;
    setMultiSelectMode(false);
    setSelectedClipIds([]);
    setClipMetaById({});
    setMergePreview(null);
    setMergeError(null);
    setMergeLoading(false);
    inputRef.current?.focus();
  }, []);

  const handleToggleMultiSelectMode = useCallback(() => {
    justCopiedRef.current = false;
    if (isMergeActive) {
      handleCancelMultiSelect();
    } else {
      setMultiSelectMode(true);
      setActiveDetail(null);
    }
  }, [handleCancelMultiSelect, isMergeActive]);

  const handleToggleClipSelection = useCallback(
    (clip: ClipboardEntryDto) => {
      justCopiedRef.current = false;
      if (clip.kind !== "text") {
        onNotify(t("toast.mergeNonTextIgnored"));
        return;
      }
      setMultiSelectMode(true);
      setActiveDetail(null);
      const alreadySelected = selectedClipIdsRef.current.includes(clip.id);
      setClipMetaById((prev) => {
        if (alreadySelected) {
          if (!(clip.id in prev)) return prev;
          const next = { ...prev };
          delete next[clip.id];
          return next;
        }
        return { ...prev, [clip.id]: clip };
      });
      setSelectedClipIds((prev) => {
        if (prev.includes(clip.id)) {
          return prev.filter((id) => id !== clip.id);
        }
        return [...prev, clip.id];
      });
    },
    [onNotify, t],
  );

  const handleMoveSelectedClip = useCallback((index: number, delta: -1 | 1) => {
    setSelectedClipIds((prev) => {
      const target = index + delta;
      if (index < 0 || index >= prev.length || target < 0 || target >= prev.length) {
        return prev;
      }
      const next = [...prev];
      const moved = next[index];
      next[index] = next[target];
      next[target] = moved;
      return next;
    });
  }, []);

  const handleRemoveSelectedClip = useCallback((clipId: string) => {
    setSelectedClipIds((prev) => prev.filter((id) => id !== clipId));
    setClipMetaById((prev) => {
      if (!(clipId in prev)) return prev;
      const next = { ...prev };
      delete next[clipId];
      return next;
    });
  }, []);

  const handleCopyMerged = useCallback(async () => {
    if (selectedClipIds.length === 0 || mergeCopying) {
      return;
    }
    if (mergePreview && !mergePreview.complete) {
      onNotify(t("toast.mergeIncompleteBlocked"));
      return;
    }
    setMergeCopying(true);
    setMergeError(null);
    try {
      const res = await copyMergedClips({
        ids: selectedClipIds,
        separator: effectiveSeparator,
      });
      justCopiedRef.current = true;
      onNotify(t("toast.mergedCopied", { count: res.itemCount }));
      setMultiSelectMode(false);
      setSelectedClipIds([]);
      setClipMetaById({});
      setMergePreview(null);
      setMergeError(null);
      inputRef.current?.focus();
    } catch (err) {
      const message =
        err instanceof Error && err.message
          ? err.message
          : t("toast.mergeIncompleteBlocked");
      setMergeError(message);
      onNotify(t("toast.mergeIncompleteBlocked"));
    } finally {
      setMergeCopying(false);
    }
  }, [effectiveSeparator, mergeCopying, mergePreview, onNotify, selectedClipIds, t]);

  const handleDeleteClip = useCallback(
    async (clipId: string) => {
      try {
        justCopiedRef.current = false;
        const wasPinned = Boolean(
          items.find((entry) => entry.clip?.id === clipId)?.clip?.pinned,
        );
        const res = await deleteClip({ id: clipId });
        if (res.deleted) {
          setSelectedClipIds((prev) => prev.filter((id) => id !== clipId));
          setClipMetaById((prev) => {
            if (!(clipId in prev)) return prev;
            const next = { ...prev };
            delete next[clipId];
            return next;
          });
          if (
            wasPinned &&
            (query.trim().length > 0 ||
              lockedScope !== null ||
              responseScope !== null ||
              tab === "apps" ||
              tab === "commands")
          ) {
            setGlobalPinnedCount((prev) =>
              prev === null ? null : Math.max(0, prev - 1),
            );
          }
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
    [items, lockedScope, onNotify, query, responseScope, t, tab],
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

  const windowKeyDownRef = useRef<(event: globalThis.KeyboardEvent) => void>(() => {});

  const dismissPalette = () => {
    justCopiedRef.current = false;
    if (isTauriRuntime()) {
      void hidePaletteWindow();
    } else {
      if (autoClearSearchRef.current === "immediately") {
        resetPaletteState();
      }
      onNotify(t("toast.paletteHidden"));
    }
  };

  windowKeyDownRef.current = (event: globalThis.KeyboardEvent) => {
    if (event.defaultPrevented || event.isComposing || event.keyCode === 229) {
      return;
    }
    const mod = (event.metaKey || event.ctrlKey) && !event.altKey;
    const activeEl = document.activeElement;

    if (mod && event.key === ",") {
      event.preventDefault();
      justCopiedRef.current = false;
      onOpenSettings();
      return;
    }

    if (mod && event.key.toLowerCase() === "m") {
      event.preventDefault();
      handleToggleMultiSelectMode();
      return;
    }

    if (mod && event.shiftKey && event.key.toLowerCase() === "s") {
      if (
        selectedItem &&
        selectedItem.category === "file" &&
        selectedItem.preview?.kind === "file_meta" &&
        !selectedItem.preview.isDir
      ) {
        event.preventDefault();
        void handleExecute(selectedItem, "default", "send_to_device");
        return;
      }
    }

    if (event.key === "Escape") {
      event.preventDefault();
      if (pendingConfirm) {
        justCopiedRef.current = false;
        setPendingConfirm(null);
        inputRef.current?.focus();
        return;
      }
      if (transferPanelOpen) {
        justCopiedRef.current = false;
        setTransferPanelOpen(false);
        inputRef.current?.focus();
        return;
      }
      if (justCopiedRef.current) {
        dismissPalette();
        return;
      }
      if (activeDetail) {
        setActiveDetail(null);
        activeTaskIdRef.current = null;
        inputRef.current?.focus();
        return;
      }
      if (isMergeActive) {
        handleCancelMultiSelect();
        return;
      }
      if (query.length > 0) {
        setQuery("");
        resetSelectionToFirst();
        inputRef.current?.focus();
      } else if (lockedScope) {
        setLockedScope(null);
        setResponseScope(null);
        resetSelectionToFirst();
        inputRef.current?.focus();
      } else {
        dismissPalette();
      }
      return;
    }

    const isSecondaryTextInput =
      (activeEl instanceof HTMLInputElement && activeEl !== inputRef.current) ||
      activeEl instanceof HTMLTextAreaElement ||
      activeEl instanceof HTMLSelectElement;

    if (
      (event.key === " " || event.code === "Space") &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey &&
      !isSecondaryTextInput &&
      !(activeEl instanceof HTMLButtonElement) &&
      !(activeEl instanceof HTMLAnchorElement)
    ) {
      const toggleByShiftSpace = event.shiftKey;
      const toggleByBareSpace =
        isMergeActive &&
        query.length === 0 &&
        (!activeEl ||
          activeEl === inputRef.current ||
          activeEl === document.body ||
          activeEl === document.documentElement);
      if ((toggleByShiftSpace || toggleByBareSpace) && selectedClip) {
        event.preventDefault();
        handleToggleClipSelection(selectedClip);
        return;
      }
    }

    if (event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      if (isMergeActive && selectedClip && !isSecondaryTextInput) {
        const currentOrderIdx = selectedClipIds.indexOf(selectedClip.id);
        if (currentOrderIdx >= 0) {
          event.preventDefault();
          handleMoveSelectedClip(
            currentOrderIdx,
            event.key === "ArrowUp" ? -1 : 1,
          );
          return;
        }
      }
    }

    if (event.key === "ArrowDown") {
      if (isSecondaryTextInput) {
        return;
      }
      event.preventDefault();
      justCopiedRef.current = false;
      if (items.length > 0) {
        lockPointerSelection();
        userMovedSelectionRef.current = true;
        shouldScrollSelectionRef.current = true;
        setPendingConfirm(null);
        setSelectedIndex((prev) => {
          if (prev + 1 < items.length) {
            return prev + 1;
          }
          if (hasMoreRef.current && paginationAllowedRef.current) {
            void loadMoreItems();
            return prev;
          }
          return 0;
        });
      }
      return;
    }

    if (event.key === "ArrowUp") {
      if (isSecondaryTextInput) {
        return;
      }
      event.preventDefault();
      justCopiedRef.current = false;
      if (items.length > 0) {
        lockPointerSelection();
        userMovedSelectionRef.current = true;
        shouldScrollSelectionRef.current = true;
        setPendingConfirm(null);
        setSelectedIndex((prev) => (prev - 1 + items.length) % items.length);
      }
      return;
    }

    if (event.key === "PageDown") {
      if (isSecondaryTextInput) {
        return;
      }
      event.preventDefault();
      justCopiedRef.current = false;
      if (items.length > 0) {
        lockPointerSelection();
        userMovedSelectionRef.current = true;
        shouldScrollSelectionRef.current = true;
        setPendingConfirm(null);
        setSelectedIndex((prev) => {
          const next = Math.min(items.length - 1, prev + PAGE_STEP_ROWS);
          if (next >= items.length - 10 && hasMoreRef.current && paginationAllowedRef.current) {
            void loadMoreItems();
          }
          return next;
        });
      }
      return;
    }

    if (event.key === "PageUp") {
      if (isSecondaryTextInput) {
        return;
      }
      event.preventDefault();
      justCopiedRef.current = false;
      if (items.length > 0) {
        lockPointerSelection();
        userMovedSelectionRef.current = true;
        shouldScrollSelectionRef.current = true;
        setPendingConfirm(null);
        setSelectedIndex((prev) => Math.max(0, prev - PAGE_STEP_ROWS));
      }
      return;
    }

    if (event.key === "Enter") {
      if (activeEl instanceof HTMLButtonElement || activeEl instanceof HTMLAnchorElement) {
        return;
      }
      if (pendingConfirm) {
        event.preventDefault();
        void handleExecute(
          pendingConfirm.item,
          pendingConfirm.mode,
          pendingConfirm.actionId,
          true,
        );
        return;
      }
      if (isMergeActive && selectedClipIds.length > 0) {
        event.preventDefault();
        void handleCopyMerged();
        return;
      }
      if (selectedItem) {
        event.preventDefault();
        if (event.altKey) {
          const termAction = selectedItem.actions?.find((a) => a.id === "open_terminal");
          if (termAction) {
            void handleExecute(selectedItem, "default", termAction.id);
            return;
          }
        }
        if (event.shiftKey) {
          const secondaryAction = selectedItem.actions?.find((a) => !a.isDefault);
          if (secondaryAction) {
            void handleExecute(selectedItem, "default", secondaryAction.id);
            return;
          }
          void handleExecute(selectedItem, "copy_plain");
          return;
        }
        const defaultAction = selectedItem.actions?.find((a) => a.isDefault);
        void handleExecute(selectedItem, "default", defaultAction?.id);
        return;
      }
    }

    if (mod && event.key.toLowerCase() === "c" && selectedItem) {
      const input = inputRef.current;
      const hasInputSelection =
        input &&
        activeEl === input &&
        input.selectionStart !== null &&
        input.selectionEnd !== null &&
        input.selectionStart !== input.selectionEnd;
      const hasDocumentSelection =
        typeof window.getSelection === "function" &&
        Boolean(window.getSelection()?.toString());
      if (!hasInputSelection && !hasDocumentSelection) {
        event.preventDefault();
        const copyAction = selectedItem.actions?.find(
          (a) => a.id === "copy_path" || a.id === "copy" || a.id.startsWith("copy_"),
        );
        void handleExecute(selectedItem, "copy_plain", copyAction?.id);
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

    if (
      event.key === "/" &&
      activeEl !== inputRef.current &&
      !(activeEl instanceof HTMLInputElement) &&
      !(activeEl instanceof HTMLTextAreaElement)
    ) {
      event.preventDefault();
      inputRef.current?.focus();
      return;
    }

    if (
      event.key.length === 1 &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey &&
      (!activeEl || activeEl === document.body || activeEl === document.documentElement)
    ) {
      inputRef.current?.focus();
    }
  };

  useEffect(() => {
    const onWindowKeyDown = (event: globalThis.KeyboardEvent) => {
      windowKeyDownRef.current(event);
    };
    window.addEventListener("keydown", onWindowKeyDown);
    return () => window.removeEventListener("keydown", onWindowKeyDown);
  }, []);

  const handleInputKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Backspace" && query.length === 0 && lockedScope) {
      event.preventDefault();
      handleExitScope();
    }
  };

  const handleTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>, currentIdx: number) => {
    if (event.key === "ArrowRight") {
      event.preventDefault();
      const next = TABS[(currentIdx + 1) % TABS.length];
      setLockedScope(null);
      setTab(next);
      resetSelectionToFirst();
    } else if (event.key === "ArrowLeft") {
      event.preventDefault();
      const prev = TABS[(currentIdx - 1 + TABS.length) % TABS.length];
      setLockedScope(null);
      setTab(prev);
      resetSelectionToFirst();
    }
  };

  const renderDisplayTitle = (item: PaletteResultItem): string => {
    if (item.category === "command" && item.commandId) {
      const base = COMMAND_LOCALE_KEY[item.commandId];
      if (base) return t(`${base}.title`);
    }
    const shortcut = readShortcutPayload(item);
    if (shortcut?.shortcutKey) {
      const localized = t(`palette.shortcuts.${shortcut.shortcutKey}.title`);
      if (localized !== `palette.shortcuts.${shortcut.shortcutKey}.title`) {
        return localized;
      }
    }
    return item.title;
  };

  const renderDisplaySubtitle = (item: PaletteResultItem): string => {
    if (item.category === "command" && item.commandId) {
      const base = COMMAND_LOCALE_KEY[item.commandId];
      if (base) return t(`${base}.subtitle`);
    }
    const shortcut = readShortcutPayload(item);
    if (shortcut?.shortcutKey) {
      const key = `palette.shortcuts.${shortcut.shortcutKey}.subtitle`;
      const localized = t(key, { trigger: shortcut.trigger ?? "" });
      if (localized !== key) {
        return localized;
      }
    }
    if (item.category === "calculator" && !item.providerId) {
      return `${item.subtitle} - ${t("palette.calculator.copyHint")}`;
    }
    return item.subtitle;
  };

  const markIconBroken = useCallback((url: string) => {
    setBrokenIcons((prev) => (prev[url] ? prev : { ...prev, [url]: true }));
  }, []);

  const renderRowIcon = (item: PaletteResultItem) => {
    if (item.icon) {
      if (item.icon.kind === "cached_path") {
        const url = resolveIconSrc(item.icon.path);
        if (url && !brokenIcons[url]) {
          return (
            <span className="palex-row-icon palex-row-icon--native">
              <img src={url} alt="" onError={() => markIconBroken(url)} />
            </span>
          );
        }
      } else if (item.icon.kind === "data_url") {
        return (
          <span className="palex-row-icon palex-row-icon--native">
            <img src={item.icon.url} alt="" />
          </span>
        );
      } else if (item.icon.kind === "ext_badge") {
        const tone: PastelTone = item.icon.tone ?? "teal";
        return (
          <span className={`palex-row-icon palex-tile--${tone} palex-row-ext-badge`}>
            {item.icon.ext.slice(0, 4).toUpperCase()}
          </span>
        );
      } else if (item.icon.kind === "builtin") {
        const tone: PastelTone = item.icon.tone ?? "sand";
        const isColorSwatch =
          item.icon.name === "swatch" ||
          item.icon.name === "palette" ||
          item.preview?.kind === "color_swatch";
        return (
          <span
            className={`palex-row-icon palex-tile--${tone}`}
            data-icon={isColorSwatch ? "swatch" : item.icon.name}
          >
            {isColorSwatch ? (
              <SwatchIcon size={16} />
            ) : (
              renderBuiltinGlyph(item.icon.name)
            )}
          </span>
        );
      }
    }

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

    if (item.preview?.kind === "color_swatch") {
      return (
        <span className="palex-row-icon palex-tile--peach" data-icon="swatch">
          <SwatchIcon size={16} />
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
      if (item.commandId === "cmd:send_files") {
        return (
          <span className="palex-row-icon palex-tile--peach">
            <SendIcon size={16} />
          </span>
        );
      }
      return (
        <span className="palex-row-icon palex-tile--gray">
          <TerminalIcon size={16} />
        </span>
      );
    }
    if (item.category === "file") {
      return (
        <span className="palex-row-icon palex-tile--teal">
          <FileIcon size={16} />
        </span>
      );
    }
    if (item.category === "plugin") {
      return (
        <span className="palex-row-icon palex-tile--lilac">
          <PuzzleIcon size={16} />
        </span>
      );
    }
    if (item.clip?.kind === "image") {
      const thumbSrc =
        resolveIconSrc(item.clip.thumbPath) ?? item.clip.thumbDataUrl ?? null;
      if (thumbSrc && !brokenIcons[thumbSrc]) {
        return (
          <span className="palex-row-icon palex-tile--teal">
            <img
              src={thumbSrc}
              alt=""
              decoding="async"
              onError={() => markIconBroken(thumbSrc)}
            />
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
        <span className="palex-row-icon palex-tile--peach">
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
    const shortcut = readShortcutPayload(item);
    if (shortcut?.sourceKind) {
      const tone = item.badge?.tone ?? "sand";
      return (
        <span className={`palex-tag palex-tag--${tone}`}>
          {t(`palette.shortcuts.sources.${shortcut.sourceKind}`)}
        </span>
      );
    }
    if (item.badge) {
      return (
        <span className={`palex-tag palex-tag--${item.badge.tone}`}>
          {item.badge.label}
        </span>
      );
    }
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
    if (item.category === "file") {
      return (
        <span className="palex-tag palex-tag--teal">
          {t("palette.categories.file")}
        </span>
      );
    }
    if (item.category === "plugin") {
      return (
        <span className="palex-tag palex-tag--lilac">
          {t("palette.categories.plugin")}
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
    if (query.trim().length > 0 || lockedScope) {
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

    if (tab === "commands") {
      return (
        <div className="palex-state-box" role="status">
          <span className="palex-state-icon palex-tile--lilac">
            <PuzzleIcon size={18} />
          </span>
          <p className="palex-state-title">{t("palette.emptyCommands")}</p>
          <p className="palex-state-desc">{t("palette.emptyCommandsHint")}</p>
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
    if (tabId === "pinned") {
      return globalPinnedCount;
    }
    if (tabId === "commands") {
      return commandCount;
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
  const secondaryAction = selectedItem?.actions?.find((a) => !a.isDefault) ?? null;

  const selectedItemForDetail = useMemo(() => {
    if (!selectedItem) return null;
    const shortcut = readShortcutPayload(selectedItem);
    if (!shortcut || selectedItem.preview?.kind !== "rich_text") {
      return selectedItem;
    }
    const localizedTitle = shortcut.shortcutKey
      ? t(`palette.shortcuts.${shortcut.shortcutKey}.title`)
      : selectedItem.title;
    const localizedSubtitle = shortcut.shortcutKey
      ? t(`palette.shortcuts.${shortcut.shortcutKey}.subtitle`, {
          trigger: shortcut.trigger ?? "",
        })
      : selectedItem.subtitle;
    const sourceBadgeLabel = shortcut.sourceKind
      ? t(`palette.shortcuts.sources.${shortcut.sourceKind}`)
      : null;
    const localizedNoteKey = shortcut.shortcutKey
      ? `palette.shortcuts.${shortcut.shortcutKey}.note`
      : null;
    const localizedNote = localizedNoteKey ? t(localizedNoteKey) : null;
    const hasLocalizedNote = Boolean(
      localizedNoteKey && localizedNote && localizedNote !== localizedNoteKey,
    );

    let localizedBody = selectedItem.preview.body;
    if (shortcut.trigger && hasLocalizedNote) {
      const lines: string[] = [
        `${t("palette.shortcuts.labels.trigger")}: ${shortcut.trigger}`,
      ];
      if (shortcut.aliases && shortcut.aliases.length > 0) {
        lines.push(
          `${t("palette.shortcuts.labels.aliases")}: ${shortcut.aliases.join(", ")}`,
        );
      }
      if (shortcut.examples && shortcut.examples.length > 0) {
        lines.push("", `${t("palette.shortcuts.labels.examples")}:`);
        for (const example of shortcut.examples) {
          lines.push(`  ${example}`);
        }
      }
      lines.push("", localizedNote!);
      localizedBody = lines.join("\n");
    }

    return {
      ...selectedItem,
      preview: {
        ...selectedItem.preview,
        title:
          shortcut.shortcutKey &&
          localizedTitle !== `palette.shortcuts.${shortcut.shortcutKey}.title`
            ? localizedTitle
            : selectedItem.preview.title,
        subtitle:
          shortcut.shortcutKey &&
          localizedSubtitle !== `palette.shortcuts.${shortcut.shortcutKey}.subtitle`
            ? localizedSubtitle
            : selectedItem.preview.subtitle,
        body: localizedBody,
        badges: selectedItem.preview.badges.map((badge, badgeIdx) =>
          badgeIdx === 1 && sourceBadgeLabel ? { ...badge, label: sourceBadgeLabel } : badge,
        ),
      },
    };
  }, [selectedItem, t]);

  const effectiveTotalCount = Math.max(totalCount, items.length);
  const canLoadMore = hasMore && canPaginateCurrentView;
  const shouldVirtualize = items.length > VIRTUALIZE_THRESHOLD;
  const effectiveViewportHeight =
    listViewportHeight > 0 ? listViewportHeight : DEFAULT_LIST_VIEWPORT_HEIGHT_PX;
  let virtualStart = 0;
  let virtualEnd = items.length;
  if (shouldVirtualize) {
    const adjustedScrollTop = Math.max(0, listScrollTop - LIST_PADDING_Y_PX);
    const visibleStart = Math.floor(adjustedScrollTop / ROW_STRIDE_PX);
    const visibleCount = Math.ceil(effectiveViewportHeight / ROW_STRIDE_PX) + 1;
    virtualStart = Math.max(0, visibleStart - VIRTUAL_OVERSCAN_ROWS);
    virtualEnd = Math.min(items.length, visibleStart + visibleCount + VIRTUAL_OVERSCAN_ROWS);
  }
  const topSpacerPx = shouldVirtualize ? virtualStart * ROW_STRIDE_PX : 0;
  const bottomSpacerPx = shouldVirtualize
    ? Math.max(0, items.length - virtualEnd) * ROW_STRIDE_PX
    : 0;
  const visibleItems = shouldVirtualize ? items.slice(virtualStart, virtualEnd) : items;
  const isSelectedInWindow =
    !shouldVirtualize || (selectedIndex >= virtualStart && selectedIndex < virtualEnd);
  const showListFooter =
    loadingMore ||
    canLoadMore ||
    ((tab === "clipboard" || tab === "pinned") &&
      items.length > PALETTE_PAGE_SIZE &&
      !hasMore);

  const activeTransferCount = transfers.filter(
    (item) =>
      item.status === "queued" ||
      item.status === "offering" ||
      item.status === "transferring",
  ).length;
  const pullableTransferCount = transfers.filter(
    (item) => item.status === "available_to_pull",
  ).length;

  const handleUpsertTransfer = useCallback((dto: FileTransferDto) => {
    setTransfers((prev) => {
      const idx = prev.findIndex((item) => item.transferId === dto.transferId);
      if (idx >= 0) {
        const next = [...prev];
        next[idx] = dto;
        return next;
      }
      return [dto, ...prev];
    });
  }, []);

  const handlePullFileRefFromPreview = useCallback(
    async (transferId: string) => {
      try {
        const dto = await pullTransferFile(transferId);
        handleUpsertTransfer(dto);
        setTransferPanelOpen(true);
        onNotify(t("transfer.toasts.pullStarted"));
      } catch (err) {
        const detail =
          typeof err === "string"
            ? err
            : err instanceof Error
              ? err.message
              : t("transfer.errors.pullFailed");
        onNotify(detail);
      }
    },
    [handleUpsertTransfer, onNotify, t],
  );

  const handleOpenFileRefFromPreview = useCallback(
    async (transferId: string) => {
      try {
        await openTransferFile(transferId, 0);
      } catch (err) {
        onNotify(
          typeof err === "string"
            ? err
            : err instanceof Error
              ? err.message
              : t("transfer.errors.openFailed"),
        );
      }
    },
    [onNotify, t],
  );

  const handleRevealFileRefFromPreview = useCallback(
    async (transferId: string) => {
      try {
        await revealTransferFile(transferId, 0);
      } catch (err) {
        onNotify(
          typeof err === "string"
            ? err
            : err instanceof Error
              ? err.message
              : t("transfer.errors.revealFailed"),
        );
      }
    },
    [onNotify, t],
  );

  const handleCopyFileRefFromPreview = useCallback(
    async (transferId: string) => {
      try {
        const count = await copyTransferFilesToClipboard(transferId);
        onNotify(t("transfer.toasts.copiedFiles", { count }));
      } catch (err) {
        onNotify(
          typeof err === "string"
            ? err
            : err instanceof Error
              ? err.message
              : t("transfer.errors.copyFailed"),
        );
      }
    },
    [onNotify, t],
  );

  return (
    <main className="palex-viewport palex-viewport--palette">
      <section
        className="palex-shell"
        aria-label={t("app.name")}
        onDragOver={(e) => {
          if (!isTauriRuntime() && e.dataTransfer?.types?.includes("Files")) {
            e.preventDefault();
            if (!dropHover.active) {
              setDropHover({ active: true, count: e.dataTransfer.items?.length || 1 });
            }
          }
        }}
        onDragLeave={(e) => {
          if (!isTauriRuntime() && e.currentTarget === e.target) {
            setDropHover({ active: false, count: 0 });
          }
        }}
        onDrop={(e) => {
          if (!isTauriRuntime()) {
            e.preventDefault();
            setDropHover({ active: false, count: 0 });
            const droppedNames = Array.from(e.dataTransfer?.files ?? []).map((f) => f.name);
            if (droppedNames.length > 0) {
              setStagedSendPaths((prev) => Array.from(new Set([...prev, ...droppedNames])));
              setTransferPanelOpen(true);
            }
          }
        }}
      >
        {dropHover.active && (
          <div className="palex-drop-overlay" role="status" aria-live="polite">
            <div className="palex-drop-card">
              <span className="palex-drop-icon palex-tile--peach">
                <UploadIcon size={22} />
              </span>
              <span className="palex-drop-title">{t("transfer.dropOverlayTitle")}</span>
              <span className="palex-drop-desc">
                {dropHover.count > 0
                  ? t("transfer.dropOverlayCount", { count: dropHover.count })
                  : t("transfer.dropOverlayDesc")}
              </span>
            </div>
          </div>
        )}
        <header
          className="palex-search-header"
          onMouseDown={handleChromeMouseDown}
          onDoubleClick={handleChromeDoubleClick}
        >
          <span className="palex-search-icon">
            <SearchIcon size={17} />
          </span>

          {displayedScope && (
            <span
              className={`palex-scope-pill palex-tag--${displayedScope.tone}`}
              data-testid="palex-scope-pill"
            >
              <span className="palex-scope-trigger">{displayedScope.trigger}</span>
              <span className="palex-scope-label">{displayedScope.label}</span>
              <button
                type="button"
                className="palex-chip-remove"
                aria-label={t("palette.scope.exit")}
                title={t("palette.scope.exit")}
                onClick={handleExitScope}
              >
                <CloseIcon size={11} />
              </button>
            </span>
          )}

          <input
            ref={inputRef}
            type="text"
            className="palex-search-input"
            value={query}
            onChange={(e) => applyInputValue(e.target.value, true)}
            onKeyDown={handleInputKeyDown}
            placeholder={
              lockedScope
                ? t("palette.scope.placeholder", { scope: lockedScope.label })
                : t("palette.searchPlaceholder")
            }
            aria-label={t("palette.searchAriaLabel")}
            role="combobox"
            aria-expanded="true"
            aria-controls="palex-results-listbox"
            aria-activedescendant={
              selectedItem && isSelectedInWindow ? `palex-row-${selectedItem.id}` : undefined
            }
            autoComplete="off"
            spellCheck={false}
          />

          {pendingProviders.length > 0 && (
            <span
              className="palex-search-pending"
              aria-label={t("palette.loading")}
              title={t("palette.loading")}
            >
              <span className="palex-status-dot palex-status-dot--warn" />
            </span>
          )}

          {query.length > 0 || lockedScope ? (
            <button
              type="button"
              className="palex-icon-btn"
              aria-label={t("palette.clearSearch")}
              onClick={() => {
                setQuery("");
                setLockedScope(null);
                setResponseScope(null);
                setPendingConfirm(null);
                setActiveDetail(null);
                resetSelectionToFirst();
                inputRef.current?.focus();
              }}
            >
              <CloseIcon size={14} />
            </button>
          ) : (
            <kbd className="palex-kbd palex-search-kbd">/</kbd>
          )}
        </header>

        <div
          className="palex-tabs-bar"
          onMouseDown={handleChromeMouseDown}
          onDoubleClick={handleChromeDoubleClick}
        >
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
                    justCopiedRef.current = false;
                    setLockedScope(null);
                    setTab(tabId);
                    resetSelectionToFirst();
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
          {((tab === "all" &&
            !(query.trim().length === 0 && homeScreenMode === "apps_only")) ||
            tab === "clipboard" ||
            tab === "pinned" ||
            isMergeActive) && (
            <button
              type="button"
              aria-pressed={isMergeActive}
              aria-label={t("palette.merge.toggleAria")}
              className={`palex-multiselect-toggle${
                isMergeActive ? " palex-multiselect-toggle--active" : ""
              }`}
              onClick={handleToggleMultiSelectMode}
            >
              <ListChecksIcon size={13} />
              <span className="ui-tabular">
                {selectedClipIds.length > 0
                  ? t("palette.merge.toggleActive", { count: selectedClipIds.length })
                  : t("palette.merge.toggle")}
              </span>
            </button>
          )}
        </div>

        {pendingConfirm && (
          <div
            className="palex-confirm-bar"
            role="alertdialog"
            aria-label={t("palette.confirm.title")}
          >
            <div className="palex-confirm-main">
              <span className="palex-confirm-icon">
                <AlertTriangleIcon size={15} />
              </span>
              <div className="palex-confirm-text">
                <span className="palex-confirm-prompt">{pendingConfirm.prompt}</span>
                {pendingConfirm.commandPreview && (
                  <code className="palex-confirm-cmd">{pendingConfirm.commandPreview}</code>
                )}
              </div>
            </div>
            <div className="palex-confirm-actions">
              <button
                type="button"
                className="palex-btn palex-btn--sm"
                onClick={() => {
                  setPendingConfirm(null);
                  inputRef.current?.focus();
                }}
              >
                {t("palette.confirm.cancel")}
              </button>
              <button
                type="button"
                className="palex-btn palex-btn--sm palex-btn--primary"
                onClick={() =>
                  void handleExecute(
                    pendingConfirm.item,
                    pendingConfirm.mode,
                    pendingConfirm.actionId,
                    true,
                  )
                }
              >
                {t("palette.confirm.confirm")}
              </button>
            </div>
          </div>
        )}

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

        {transferPanelOpen ? (
          <div className="palex-body palex-body--transfer">
            <FileTransferPanel
              transfers={transfers}
              stagedPaths={stagedSendPaths}
              syncStatus={syncStatus}
              onUpdateStagedPaths={setStagedSendPaths}
              onTransfersChanged={setTransfers}
              onUpsertTransfer={handleUpsertTransfer}
              onClose={() => {
                setTransferPanelOpen(false);
                inputRef.current?.focus();
              }}
              onOpenSyncSettings={() => onOpenSettings("sync")}
              onNotify={onNotify}
            />
          </div>
        ) : (
        <div className="palex-body">
          <div
            ref={listPaneRef}
            id="palex-results-listbox"
            className="palex-list-pane"
            role="listbox"
            aria-label={t("palette.resultsLabel")}
            onScroll={handleListScroll}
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
              <>
                <div
                  className="palex-virtual-list"
                  style={
                    shouldVirtualize
                      ? {
                          paddingTop: `${topSpacerPx}px`,
                          paddingBottom: `${bottomSpacerPx}px`,
                        }
                      : undefined
                  }
                >
                  {visibleItems.map((item, localIdx) => {
                    const idx = virtualStart + localIdx;
                    const isSelected = idx === selectedIndex;
                    const isHighlight = item.category === "calculator" || Boolean(item.highlightCard);
                    const displayTitle = renderDisplayTitle(item);
                    const displaySubtitle = renderDisplaySubtitle(item);
                    const useMatchHighlight =
                      item.matchIndices.length > 0 && displayTitle === item.title;
                    const isTextClip =
                      item.category === "clipboard" && item.clip?.kind === "text";
                    const mergeOrder =
                      isTextClip && item.clip
                        ? selectedOrderByClipId.get(item.clip.id)
                        : undefined;
                    const isMergeSelected = mergeOrder !== undefined;

                    return (
                      <div
                        key={item.id}
                        id={`palex-row-${item.id}`}
                        ref={(el) => {
                          rowRefs.current[idx] = el;
                        }}
                        role="option"
                        aria-selected={isSelected}
                        aria-setsize={effectiveTotalCount}
                        aria-posinset={idx + 1}
                        className={`palex-row${isSelected ? " palex-row--selected" : ""}${
                          isMergeSelected ? " palex-row--merge-selected" : ""
                        }${isHighlight ? " palex-row--calc" : ""}${
                          item.risk === "destructive" ? " palex-row--destructive" : ""
                        }`}
                    onMouseEnter={() => handleRowMouseEnter(idx)}
                    onMouseMove={(e) => handleRowMouseMove(idx, e)}
                    onClick={(e) => {
                      userMovedSelectionRef.current = true;
                      setSelectedIndex(idx);
                      if (
                        isTextClip &&
                        item.clip &&
                        (isMergeActive || e.metaKey || e.ctrlKey || e.shiftKey)
                      ) {
                        handleToggleClipSelection(item.clip);
                        return;
                      }
                      if (isMergeActive && item.clip && item.clip.kind !== "text") {
                        onNotify(t("toast.mergeNonTextIgnored"));
                        return;
                      }
                      const defaultAction = item.actions?.find((a) => a.isDefault);
                      void handleExecute(item, "default", defaultAction?.id);
                      inputRef.current?.focus();
                    }}
                  >
                    {isMergeActive && isTextClip && item.clip && (
                      <button
                        type="button"
                        aria-pressed={isMergeSelected}
                        aria-label={
                          isMergeSelected
                            ? t("palette.merge.selectedItemAria", {
                                order: mergeOrder,
                                title: displayTitle,
                              })
                            : t("palette.merge.selectItemAria", {
                                title: displayTitle,
                              })
                        }
                        className={`palex-row-order-btn ui-tabular${
                          isMergeSelected ? " palex-row-order-btn--selected" : ""
                        }`}
                        onClick={(e) => {
                          e.stopPropagation();
                          setSelectedIndex(idx);
                          handleToggleClipSelection(item.clip!);
                        }}
                      >
                        <span className="palex-row-order-pill">
                          {isMergeSelected ? mergeOrder : ""}
                        </span>
                      </button>
                    )}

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
                            isHighlight ? " palex-row-title--calc ui-tabular" : ""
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
                          {isTextClip && (
                            <button
                              type="button"
                              className={`palex-icon-btn${
                                isMergeSelected ? " palex-icon-btn--active" : ""
                              }`}
                              aria-label={
                                isMergeSelected
                                  ? t("palette.actions.removeFromMerge")
                                  : t("palette.actions.selectForMerge")
                              }
                              title={
                                isMergeSelected
                                  ? t("palette.actions.removeFromMerge")
                                  : t("palette.actions.selectForMerge")
                              }
                              onClick={(e) => {
                                e.stopPropagation();
                                handleToggleClipSelection(item.clip!);
                              }}
                            >
                              <ListChecksIcon size={13} />
                            </button>
                          )}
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

                      {readShortcutPayload(item)?.trigger && (
                        <kbd className="palex-kbd palex-row-trigger">
                          {readShortcutPayload(item)!.trigger}
                        </kbd>
                      )}

                      {isTextClip && item.clip?.isTextComplete === false && (
                        <span className="palex-tag palex-tag--rose">
                          {t("palette.merge.truncatedBadge")}
                        </span>
                      )}

                      {item.category === "calculator" && !item.badge ? (
                        <kbd className="palex-kbd">Enter</kbd>
                      ) : (
                        renderCategoryTag(item)
                      )}
                    </div>
                  </div>
                    );
                  })}
                </div>
                {showListFooter && (
                  <div className="palex-list-footer">
                    {loadingMore ? (
                      <span
                        className="palex-list-footer-text"
                        role="progressbar"
                        aria-busy="true"
                      >
                        {t("palette.pagination.loadingMore")}
                      </span>
                    ) : canLoadMore ? (
                      <button
                        type="button"
                        className="palex-list-more-btn ui-tabular"
                        onClick={() => void loadMoreItems()}
                      >
                        {t("palette.pagination.loadMore", {
                          loaded: items.length,
                          total: effectiveTotalCount,
                        })}
                      </button>
                    ) : (
                      <span className="palex-list-footer-text ui-tabular">
                        {t("palette.pagination.allLoaded", {
                          total: effectiveTotalCount,
                        })}
                      </span>
                    )}
                  </div>
                )}
              </>
            )}
          </div>

          {!activeDetail && isMergeActive ? (
            <ClipboardMergePane
              selectedIds={selectedClipIds}
              clipMetaById={clipMetaById}
              separatorPreset={separatorPreset}
              customSeparator={customSeparator}
              preview={mergePreview}
              loading={mergeLoading}
              copying={mergeCopying}
              errorMsg={mergeError}
              onMoveItem={handleMoveSelectedClip}
              onRemoveItem={handleRemoveSelectedClip}
              onChangeSeparatorPreset={setSeparatorPreset}
              onChangeCustomSeparator={setCustomSeparator}
              onCopyMerged={() => void handleCopyMerged()}
              onCancel={handleCancelMultiSelect}
            />
          ) : (
            <PaletteDetailPane
              item={selectedItemForDetail}
              overrideDetail={activeDetail}
              onPinClip={(id) => void handleTogglePin(id)}
              onCopyClip={(id) => void handleCopyClip(id)}
              onDeleteClip={(id) => void handleDeleteClip(id)}
              onPullFileRef={(tid) => void handlePullFileRefFromPreview(tid)}
              onOpenFileRef={(tid) => void handleOpenFileRefFromPreview(tid)}
              onRevealFileRef={(tid) => void handleRevealFileRefFromPreview(tid)}
              onCopyFileRef={(tid) => void handleCopyFileRefFromPreview(tid)}
              onExecuteAction={(item, actionId) => void handleExecute(item, "default", actionId)}
              onCopyText={(text, label) => void handleCopyTextDirect(text, label)}
              onCancelTask={(taskId) => void handleCancelTask(taskId)}
              onOpenInTerminal={handleOpenInTerminal}
            />
          )}
        </div>
        )}

        <footer
          className="palex-footer"
          onMouseDown={handleChromeMouseDown}
          onDoubleClick={handleChromeDoubleClick}
        >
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
            {!(secondaryAction && !selectedClip) && (
              <span className="palex-footer-counts ui-tabular">
                {t("palette.status.counts", {
                  apps: indexedAppCount,
                  clips: clipboardCount,
                })}
              </span>
            )}
          </div>

          <div className="palex-footer-right">
            <div className="palex-hints" aria-hidden="true">
              {isMergeActive ? (
                <>
                  <span className="palex-hint">
                    <kbd className="palex-kbd">Shift+Space</kbd>
                    <span>{t("palette.hints.select")}</span>
                  </span>
                  <span className="palex-hint">
                    <kbd className="palex-kbd">Enter</kbd>
                    <span>{t("palette.hints.copyMerged")}</span>
                  </span>
                  <span className="palex-hint">
                    <kbd className="palex-kbd">Esc</kbd>
                    <span>{t("palette.hints.cancelMerge")}</span>
                  </span>
                </>
              ) : (
                <>
                  <span className="palex-hint">
                    <kbd className="palex-kbd">Enter</kbd>
                    <span>{t("palette.hints.open")}</span>
                  </span>
                  {secondaryAction && !selectedClip && (
                    <span
                      className="palex-hint palex-hint--secondary"
                      title={
                        secondaryAction.id === "open_settings"
                          ? t("palette.detail.configure")
                          : secondaryAction.label
                      }
                    >
                      <kbd className="palex-kbd">Shift+Enter</kbd>
                      <span className="palex-hint-label">
                        {secondaryAction.id === "open_settings"
                          ? t("palette.detail.configure")
                          : secondaryAction.label}
                      </span>
                    </span>
                  )}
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
                  {!(secondaryAction && !selectedClip) && (
                    <span className="palex-hint">
                      <kbd className="palex-kbd">Esc</kbd>
                      <span>{t("palette.hints.dismiss")}</span>
                    </span>
                  )}
                </>
              )}
            </div>

            <div className="palex-footer-controls">
              <button
                type="button"
                className={`palex-icon-btn palex-transfer-footer-btn${
                  transferPanelOpen ? " palex-icon-btn--active" : ""
                }`}
                aria-label={t("transfer.openPanelAria")}
                title={t("transfer.panelTitle")}
                onClick={() => {
                  setTransferPanelOpen((prev) => !prev);
                  void listFileTransfers()
                    .then((loaded) => setTransfers(loaded))
                    .catch(() => {});
                }}
              >
                <SendIcon size={14} />
                {(activeTransferCount > 0 || pullableTransferCount > 0) && (
                  <span
                    className={`palex-transfer-badge-dot${
                      activeTransferCount > 0 ? " palex-transfer-badge-dot--active" : ""
                    }`}
                    aria-hidden="true"
                  />
                )}
              </button>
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
