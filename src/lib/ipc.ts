import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type {
  AppSettings,
  CancelStreamTaskParams,
  CancelStreamTaskResponse,
  ClearProviderSecretParams,
  ClearProviderSecretResponse,
  ClearUnpinnedClipsResponse,
  CopyMergedClipsResponse,
  CurrencyRatesRefreshDto,
  DeleteClipParams,
  DeleteClipResponse,
  ExecutePaletteItemParams,
  ExecutePaletteItemResponse,
  ExtensionSummaryDto,
  FileDropHoverEvent,
  FileSearchTestDto,
  FileTransferDto,
  LanPeerDto,
  MergeClipsParams,
  MergeClipsPreviewDto,
  PaletteOpenedEvent,
  PaletteSearchResponse,
  RefreshAppIndexResponse,
  SaveLanSecretParams,
  SaveLanSecretResponse,
  SaveProviderSecretParams,
  SaveProviderSecretResponse,
  SaveSyncTokenParams,
  SaveSyncTokenResponse,
  SearchPaletteParams,
  SearchPatchEvent,
  SettingsSectionId,
  SyncConnectionTestDto,
  SyncStatusDto,
  TaskStreamEvent,
  TestSyncConnectionParams,
  TogglePinClipParams,
  TogglePinClipResponse,
  UpdateApplyResultDto,
  UpdateSettingsParams,
  UpdateStatusDto,
} from "../types/ipc";

type MockBackendInstance = typeof import("./mockBackend")["mockBackend"];

let cachedMockBackendPromise: Promise<MockBackendInstance> | null = null;

async function getMockBackend(): Promise<MockBackendInstance> {
  if (import.meta.env.DEV || import.meta.env.MODE === "test") {
    if (!cachedMockBackendPromise) {
      cachedMockBackendPromise = import("./mockBackend").then((mod) => mod.mockBackend);
    }
    return cachedMockBackendPromise;
  }
  throw new Error("Mock backend is stripped from production bundles");
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function resolveIconSrc(iconPath?: string | null): string | null {
  if (!iconPath) return null;
  if (
    iconPath.startsWith("data:") ||
    iconPath.startsWith("http://") ||
    iconPath.startsWith("https://") ||
    iconPath.startsWith("blob:")
  ) {
    return iconPath;
  }
  if (isTauriRuntime()) {
    try {
      return convertFileSrc(iconPath);
    } catch {
      return null;
    }
  }
  return null;
}

export async function searchPalette(
  params: SearchPaletteParams,
): Promise<PaletteSearchResponse> {
  if (isTauriRuntime()) {
    const payload: Record<string, unknown> = {
      query: params.query,
      tab: params.tab,
      limit: params.limit,
    };
    if (typeof params.offset === "number" && params.offset > 0) {
      payload.offset = params.offset;
    }
    if (params.queryId !== undefined) {
      payload.queryId = params.queryId;
    }
    if (params.scope !== undefined && params.scope !== null) {
      payload.scope = params.scope;
    }
    return invoke<PaletteSearchResponse>("search_palette", payload);
  }
  return (await getMockBackend()).searchPalette(params);
}

export async function executePaletteItem(
  params: ExecutePaletteItemParams,
): Promise<ExecutePaletteItemResponse> {
  if (isTauriRuntime()) {
    const payload: Record<string, unknown> = {
      id: params.id,
      category: params.category,
      mode: params.mode,
    };
    if (params.actionId !== undefined && params.actionId !== null) {
      payload.actionId = params.actionId;
    }
    if (params.providerId !== undefined && params.providerId !== null) {
      payload.providerId = params.providerId;
    }
    if (params.payload !== undefined) {
      payload.payload = params.payload;
    }
    if (params.confirmed !== undefined) {
      payload.confirmed = params.confirmed;
    }
    return invoke<ExecutePaletteItemResponse>("execute_palette_item", payload);
  }
  return (await getMockBackend()).executePaletteItem(params);
}

export async function cancelStreamTask(
  params: CancelStreamTaskParams,
): Promise<CancelStreamTaskResponse> {
  if (isTauriRuntime()) {
    return invoke<CancelStreamTaskResponse>("cancel_stream_task", {
      taskId: params.taskId,
    });
  }
  return (await getMockBackend()).cancelStreamTask(params);
}

export async function listExtensions(): Promise<ExtensionSummaryDto[]> {
  if (isTauriRuntime()) {
    return invoke<ExtensionSummaryDto[]>("list_extensions", {});
  }
  return (await getMockBackend()).listExtensions();
}

export async function refreshExtensions(): Promise<ExtensionSummaryDto[]> {
  if (isTauriRuntime()) {
    return invoke<ExtensionSummaryDto[]>("refresh_extensions", {});
  }
  return (await getMockBackend()).refreshExtensions();
}

export async function saveProviderSecret(
  params: SaveProviderSecretParams,
): Promise<SaveProviderSecretResponse> {
  if (isTauriRuntime()) {
    return invoke<SaveProviderSecretResponse>("save_provider_secret", {
      providerId: params.providerId,
      key: params.key,
      value: params.value,
    });
  }
  return (await getMockBackend()).saveProviderSecret(params);
}

export async function clearProviderSecret(
  params: ClearProviderSecretParams,
): Promise<ClearProviderSecretResponse> {
  if (isTauriRuntime()) {
    return invoke<ClearProviderSecretResponse>("clear_provider_secret", {
      providerId: params.providerId,
      key: params.key,
    });
  }
  return (await getMockBackend()).clearProviderSecret(params);
}

export async function testFileSearchBackend(): Promise<FileSearchTestDto> {
  if (isTauriRuntime()) {
    return invoke<FileSearchTestDto>("test_file_search_backend", {});
  }
  return (await getMockBackend()).testFileSearchBackend();
}

export async function refreshCurrencyRates(): Promise<CurrencyRatesRefreshDto> {
  if (isTauriRuntime()) {
    return invoke<CurrencyRatesRefreshDto>("refresh_currency_rates", {});
  }
  return (await getMockBackend()).refreshCurrencyRates();
}

export async function togglePinClip(
  params: TogglePinClipParams,
): Promise<TogglePinClipResponse> {
  if (isTauriRuntime()) {
    return invoke<TogglePinClipResponse>("toggle_pin_clip", {
      id: params.id,
    });
  }
  return (await getMockBackend()).togglePinClip(params);
}

export async function deleteClip(
  params: DeleteClipParams,
): Promise<DeleteClipResponse> {
  if (isTauriRuntime()) {
    return invoke<DeleteClipResponse>("delete_clip", {
      id: params.id,
    });
  }
  return (await getMockBackend()).deleteClip(params);
}

export async function clearUnpinnedClips(): Promise<ClearUnpinnedClipsResponse> {
  if (isTauriRuntime()) {
    return invoke<ClearUnpinnedClipsResponse>("clear_unpinned_clips", {});
  }
  return (await getMockBackend()).clearUnpinnedClips();
}

export async function previewMergedClips(
  params: MergeClipsParams,
): Promise<MergeClipsPreviewDto> {
  if (isTauriRuntime()) {
    return invoke<MergeClipsPreviewDto>("preview_merged_clips", {
      ids: params.ids,
      separator: params.separator,
    });
  }
  return (await getMockBackend()).previewMergedClips(params);
}

export async function copyMergedClips(
  params: MergeClipsParams,
): Promise<CopyMergedClipsResponse> {
  if (isTauriRuntime()) {
    return invoke<CopyMergedClipsResponse>("copy_merged_clips", {
      ids: params.ids,
      separator: params.separator,
    });
  }
  return (await getMockBackend()).copyMergedClips(params);
}

export async function refreshAppIndex(): Promise<RefreshAppIndexResponse> {
  if (isTauriRuntime()) {
    return invoke<RefreshAppIndexResponse>("refresh_app_index", {});
  }
  return (await getMockBackend()).refreshAppIndex();
}

export async function getSettings(): Promise<AppSettings> {
  if (isTauriRuntime()) {
    return invoke<AppSettings>("get_settings", {});
  }
  return (await getMockBackend()).getSettings();
}

export async function updateSettings(
  params: UpdateSettingsParams,
): Promise<AppSettings> {
  if (isTauriRuntime()) {
    return invoke<AppSettings>("update_settings", {
      settings: params.settings,
    });
  }
  return (await getMockBackend()).updateSettings(params);
}

export async function getSyncStatus(): Promise<SyncStatusDto> {
  if (isTauriRuntime()) {
    return invoke<SyncStatusDto>("get_sync_status", {});
  }
  return (await getMockBackend()).getSyncStatus();
}

export async function setAutoReplacePaused(paused: boolean): Promise<SyncStatusDto> {
  if (isTauriRuntime()) {
    return invoke<SyncStatusDto>("set_auto_replace_paused", { paused });
  }
  return (await getMockBackend()).setAutoReplacePaused(paused);
}

export async function saveSyncToken(
  params: SaveSyncTokenParams,
): Promise<SaveSyncTokenResponse> {
  if (isTauriRuntime()) {
    return invoke<SaveSyncTokenResponse>("save_sync_token", {
      token: params.token,
    });
  }
  return (await getMockBackend()).saveSyncToken(params);
}

export async function clearSyncToken(): Promise<SaveSyncTokenResponse> {
  if (isTauriRuntime()) {
    return invoke<SaveSyncTokenResponse>("clear_sync_token", {});
  }
  return (await getMockBackend()).clearSyncToken();
}

export async function testSyncConnection(
  params: TestSyncConnectionParams,
): Promise<SyncConnectionTestDto> {
  if (isTauriRuntime()) {
    return invoke<SyncConnectionTestDto>("test_sync_connection", {
      relayUrl: params.relayUrl,
      token: params.token ?? null,
    });
  }
  return (await getMockBackend()).testSyncConnection(params);
}

export async function saveLanSecret(
  params: SaveLanSecretParams | string,
): Promise<SaveLanSecretResponse> {
  const payload: SaveLanSecretParams =
    typeof params === "string" ? { secret: params } : params;
  if (isTauriRuntime()) {
    return invoke<SaveLanSecretResponse>("save_lan_secret", {
      secret: payload.secret,
    });
  }
  return (await getMockBackend()).saveLanSecret(payload);
}

export async function clearLanSecret(): Promise<SaveLanSecretResponse> {
  if (isTauriRuntime()) {
    return invoke<SaveLanSecretResponse>("clear_lan_secret", {});
  }
  return (await getMockBackend()).clearLanSecret();
}

export async function getLanPeers(): Promise<LanPeerDto[]> {
  if (isTauriRuntime()) {
    return invoke<LanPeerDto[]>("get_lan_peers", {});
  }
  return (await getMockBackend()).getLanPeers();
}

export async function pickFilesToSend(): Promise<string[]> {
  if (isTauriRuntime()) {
    const res = await invoke<string[] | undefined>("pick_files_to_send", {});
    return Array.isArray(res) ? res : [];
  }
  return (await getMockBackend()).pickFilesToSend();
}

export async function takePendingSendFiles(): Promise<string[]> {
  if (isTauriRuntime()) {
    const res = await invoke<string[] | undefined>("take_pending_send_files", {});
    return Array.isArray(res) ? res : [];
  }
  return (await getMockBackend()).takePendingSendFiles();
}

export async function sendFiles(
  paths: string[],
  targetDeviceId?: string | null,
): Promise<FileTransferDto> {
  if (isTauriRuntime()) {
    return invoke<FileTransferDto>("send_files", {
      paths,
      targetDeviceId: targetDeviceId ?? null,
    });
  }
  return (await getMockBackend()).sendFiles(paths, targetDeviceId ?? null);
}

export async function pullTransferFile(transferId: string): Promise<FileTransferDto> {
  if (isTauriRuntime()) {
    return invoke<FileTransferDto>("pull_transfer_file", { transferId });
  }
  return (await getMockBackend()).pullTransferFile(transferId);
}

export async function cancelFileTransfer(transferId: string): Promise<FileTransferDto> {
  if (isTauriRuntime()) {
    return invoke<FileTransferDto>("cancel_file_transfer", { transferId });
  }
  return (await getMockBackend()).cancelFileTransfer(transferId);
}

export async function listFileTransfers(): Promise<FileTransferDto[]> {
  if (isTauriRuntime()) {
    const res = await invoke<FileTransferDto[] | undefined>("list_file_transfers", {});
    return Array.isArray(res) ? res : [];
  }
  return (await getMockBackend()).listFileTransfers();
}

export async function clearFinishedTransfers(): Promise<FileTransferDto[]> {
  if (isTauriRuntime()) {
    const res = await invoke<FileTransferDto[] | undefined>("clear_finished_transfers", {});
    return Array.isArray(res) ? res : [];
  }
  return (await getMockBackend()).clearFinishedTransfers();
}

export async function copyTransferFilesToClipboard(transferId: string): Promise<number> {
  if (isTauriRuntime()) {
    return invoke<number>("copy_transfer_files_to_clipboard", { transferId });
  }
  return (await getMockBackend()).copyTransferFilesToClipboard(transferId);
}

export async function openTransferFile(
  transferId: string,
  fileIndex?: number | null,
): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("open_transfer_file", {
      transferId,
      fileIndex: fileIndex ?? null,
    });
    return;
  }
  (await getMockBackend()).openTransferFile(transferId, fileIndex ?? null);
}

export async function revealTransferFile(
  transferId: string,
  fileIndex?: number | null,
): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("reveal_transfer_file", {
      transferId,
      fileIndex: fileIndex ?? null,
    });
    return;
  }
  (await getMockBackend()).revealTransferFile(transferId, fileIndex ?? null);
}

export async function openTransferReceiveDir(): Promise<string> {
  if (isTauriRuntime()) {
    return invoke<string>("open_transfer_receive_dir", {});
  }
  return (await getMockBackend()).openTransferReceiveDir();
}

export async function getUpdateStatus(): Promise<UpdateStatusDto> {
  if (isTauriRuntime()) {
    return invoke<UpdateStatusDto>("get_update_status", {});
  }
  return (await getMockBackend()).getUpdateStatus();
}

export async function checkForUpdates(): Promise<UpdateStatusDto> {
  if (isTauriRuntime()) {
    return invoke<UpdateStatusDto>("check_for_updates", {});
  }
  return (await getMockBackend()).checkForUpdates();
}

export async function installUpdate(): Promise<UpdateStatusDto> {
  if (isTauriRuntime()) {
    return invoke<UpdateStatusDto>("install_update", {});
  }
  return (await getMockBackend()).installUpdate();
}

export async function cancelUpdateDownload(): Promise<boolean> {
  if (isTauriRuntime()) {
    const res = await invoke<boolean | undefined>("cancel_update_download", {});
    return Boolean(res);
  }
  return (await getMockBackend()).cancelUpdateDownload();
}

export async function takeUpdateApplyResult(): Promise<UpdateApplyResultDto | null> {
  if (isTauriRuntime()) {
    try {
      const res = await invoke<UpdateApplyResultDto | null | undefined>(
        "take_update_apply_result",
        {},
      );
      if (res && typeof res === "object" && "success" in res) {
        return res;
      }
      return null;
    } catch {
      return null;
    }
  }
  return (await getMockBackend()).takeUpdateApplyResult();
}

export async function openReleasePage(): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("open_release_page", {});
    return;
  }
  (await getMockBackend()).openReleasePage();
}

export async function openSettingsWindow(section?: SettingsSectionId): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("open_settings_window", { section: section ?? null });
  }
}

export async function hidePaletteWindow(): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("hide_palette_window", {});
  }
}

export async function showPaletteWindow(): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("show_palette_window_cmd", {});
  }
}

export async function centerPaletteWindow(): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("center_palette_window", {});
  }
}

export async function startCurrentWindowDragging(): Promise<void> {
  if (isTauriRuntime()) {
    await getCurrentWindow().startDragging();
  }
}

export async function hideTrayPopup(): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("hide_tray_popup", {});
  }
}

export async function quitApp(): Promise<void> {
  if (isTauriRuntime()) {
    await invoke<void>("quit_app", {});
  }
}

export async function closeCurrentWindow(): Promise<void> {
  if (isTauriRuntime()) {
    await getCurrentWindow().close();
  }
}

export async function subscribeTrayOpened(
  handler: () => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen("palex://tray-opened", () => {
      handler();
    });
    return unlisten;
  }
  return () => {};
}

export async function subscribePaletteOpened(
  handler: (event: PaletteOpenedEvent) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<PaletteOpenedEvent | null>(
      "palex://palette-opened",
      (event) => {
        const payload = event.payload;
        if (payload && typeof payload === "object") {
          handler(payload);
        } else {
          handler({});
        }
      },
    );
    return unlisten;
  }
  return () => {};
}

export async function subscribePaletteHidden(
  handler: () => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen("palex://palette-hidden", () => {
      handler();
    });
    return unlisten;
  }
  return () => {};
}

export async function subscribeClipboardUpdated(
  handler: () => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen("palex://clipboard-updated", () => {
      handler();
    });
    return unlisten;
  }
  return (await getMockBackend()).onClipboardUpdated(handler);
}

export async function subscribeSettingsUpdated(
  handler: (settings: AppSettings) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<AppSettings>("palex://settings-updated", (event) => {
      if (event.payload) {
        handler(event.payload);
      }
    });
    return unlisten;
  }
  return (await getMockBackend()).onSettingsUpdated(handler);
}

export async function subscribeSyncStatus(
  handler: (status: SyncStatusDto) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<SyncStatusDto>("palex://sync-status", (event) => {
      if (event.payload) {
        handler(event.payload);
      }
    });
    return unlisten;
  }
  return (await getMockBackend()).onSyncStatus(handler);
}

export async function subscribeSettingsSection(
  handler: (section: SettingsSectionId) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<SettingsSectionId>(
      "palex://settings-section",
      (event) => {
        if (event.payload) {
          handler(event.payload);
        }
      },
    );
    return unlisten;
  }
  return () => {};
}

export async function subscribeSearchPatch(
  handler: (patch: SearchPatchEvent) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<SearchPatchEvent>("palex://search-patch", (event) => {
      if (event.payload) {
        handler(event.payload);
      }
    });
    return unlisten;
  }
  return (await getMockBackend()).onSearchPatch(handler);
}

export async function subscribeTaskStream(
  handler: (event: TaskStreamEvent) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<TaskStreamEvent>("palex://task-stream", (event) => {
      if (event.payload) {
        handler(event.payload);
      }
    });
    return unlisten;
  }
  return (await getMockBackend()).onTaskStream(handler);
}

export async function subscribeUpdateStatus(
  handler: (status: UpdateStatusDto) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<UpdateStatusDto>("palex://update-status", (event) => {
      if (event.payload) {
        handler(event.payload);
      }
    });
    return unlisten;
  }
  return (await getMockBackend()).onUpdateStatus(handler);
}

export async function subscribeTransferUpdated(
  handler: (transfer: FileTransferDto) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<FileTransferDto>("palex://transfer-updated", (event) => {
      if (event.payload) {
        handler(event.payload);
      }
    });
    return unlisten;
  }
  return (await getMockBackend()).onTransferUpdated(handler);
}

export async function subscribePendingSendFiles(
  handler: (paths: string[]) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<string[]>("palex://pending-send-files", (event) => {
      if (Array.isArray(event.payload) && event.payload.length > 0) {
        handler(event.payload);
      }
    });
    return unlisten;
  }
  return (await getMockBackend()).onPendingSendFiles(handler);
}

export async function subscribeFileDropHover(
  handler: (payload: FileDropHoverEvent) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    const unlisten = await listen<FileDropHoverEvent>("palex://file-drop-hover", (event) => {
      if (event.payload) {
        handler(event.payload);
      }
    });
    return unlisten;
  }
  return () => {};
}
