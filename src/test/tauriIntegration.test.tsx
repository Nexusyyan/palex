import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_DENYLIST_APPS } from "../lib/mockBackend";
import type { SyncStatusDto } from "../types/ipc";

const invokeMock = vi.fn();
const listenHandlers = new Map<string, (event: { payload: unknown }) => void>();
const listenMock = vi.fn().mockImplementation(
  async (eventName: string, handler: (event: { payload: unknown }) => void) => {
    listenHandlers.set(eventName, handler);
    return () => {
      listenHandlers.delete(eventName);
    };
  },
);
const closeWindowMock = vi.fn().mockResolvedValue(undefined);
const startDraggingMock = vi.fn().mockResolvedValue(undefined);

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
  convertFileSrc: (path: string) => `asset://localhost/${path}`,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: (...args: unknown[]) => listenMock(...args),
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    close: closeWindowMock,
    startDragging: startDraggingMock,
  }),
}));

import { App } from "../App";

function setTauriRuntime(enabled: boolean): void {
  const win = window as unknown as Record<string, unknown>;
  if (enabled) {
    win.__TAURI_INTERNALS__ = {};
  } else {
    delete win.__TAURI_INTERNALS__;
  }
}

function makeDefaultTauriSettings(overrides: Record<string, unknown> = {}) {
  return {
    theme: "light",
    locale: "en",
    hotkey: "CmdOrCtrl+Shift+Space",
    autoClearSearch: "immediately",
    idleMemoryReclaim: "after_15m",
    maxClipboardItems: 500,
    clipboardRetentionDays: 30,
    denylistApps: [...DEFAULT_DENYLIST_APPS],
    launchAtLogin: true,
    autoCheckUpdates: true,
    syncEnabled: false,
    syncMode: "relay",
    relayUrl: "",
    deviceId: "mac-a1b2c3d4",
    autoCopyRemoteText: true,
    autoReplaceMode: "text_and_images",
    autoReplaceMaxImageMb: 4,
    autoReplaceCatchup: false,
    hasSyncToken: false,
    lanPort: 48787,
    lanDiscoveryEnabled: true,
    lanPeers: [],
    hasLanSecret: false,
    ...overrides,
  };
}

function makeDefaultTauriSyncStatus(overrides: Partial<SyncStatusDto> = {}): SyncStatusDto {
  return {
    mode: "relay",
    state: "disabled",
    latestSeq: 0,
    latencyMs: null,
    pendingCount: 0,
    connectedPeers: 0,
    listenPort: null,
    peers: [],
    message: null,
    autoReplacePaused: false,
    ...overrides,
  };
}

describe("Tauri runtime integration", () => {
  afterEach(() => {
    setTauriRuntime(false);
    invokeMock.mockReset();
    listenMock.mockClear();
    listenHandlers.clear();
    closeWindowMock.mockClear();
    startDraggingMock.mockClear();
    closeWindowMock.mockClear();
  });

  it("closes the secondary Settings window on Escape and Close click in Tauri runtime", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/?view=settings");

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings();
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus();
      }
      return undefined;
    });

    render(<App />);
    expect(await screen.findByRole("heading", { name: "General" })).toBeInTheDocument();

    const closeBtn = screen.getByRole("button", { name: "Close" });
    await user.click(closeBtn);
    expect(closeWindowMock).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("heading", { name: "General" })).toBeInTheDocument();

    await user.keyboard("{Escape}");
    expect(closeWindowMock).toHaveBeenCalledTimes(2);
  });

  it("copies prefixed clip items from preview pane and falls back when app icon fails to load", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings();
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus();
      }
      if (cmd === "search_palette") {
        return {
          items: [
            {
              id: "clip:uuid-42",
              title: "Prefixed clip payload",
              subtitle: "Notes - macbook",
              category: "clipboard",
              score: 900,
              matchIndices: [],
              clip: {
                id: "uuid-42",
                kind: "text",
                mime: "text/plain",
                sha256: "abcdef0123456789",
                byteSize: 21,
                previewText: "Prefixed clip payload",
                inlineText: "Prefixed clip payload",
                originDeviceId: "macbook",
                originPlatform: "macos",
                sourceApp: "Notes",
                createdAtMs: Date.now() - 60_000,
                pinned: false,
              },
            },
            {
              id: "app:evicted",
              title: "Evicted Icon App",
              subtitle: "/Applications/Evicted.app",
              category: "app",
              score: 500,
              matchIndices: [],
              iconPath: "/tmp/missing-icon.png",
              appPath: "/Applications/Evicted.app",
            },
          ],
          totalCount: 2,
          indexedAppCount: 1,
          clipboardCount: 1,
        };
      }
      if (cmd === "execute_palette_item") {
        return { action: "copied_plain", message: "Prefixed clip payload" };
      }
      return undefined;
    });

    const { container } = render(<App />);

    const preview = await screen.findByLabelText("Clipboard Preview");
    await user.click(within(preview).getByRole("button", { name: "Copy" }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("execute_palette_item", {
        id: "clip:uuid-42",
        category: "clipboard",
        mode: "copy_plain",
      });
    });

    const brokenImg = container.querySelector('img[src="asset://localhost//tmp/missing-icon.png"]');
    expect(brokenImg).not.toBeNull();
    fireEvent.error(brokenImg!);

    await waitFor(() => {
      expect(
        container.querySelector('img[src="asset://localhost//tmp/missing-icon.png"]'),
      ).toBeNull();
    });
  });

  it("wires live sync status events and dual-mode Relay + LAN P2P IPC commands in Tauri runtime", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);

    let savedHasToken = false;
    let savedHasLanSecret = false;
    let currentMode: "relay" | "lan_p2p" = "relay";
    const mockPeers = [
      {
        deviceId: "win-studio",
        platform: "windows" as const,
        address: "192.168.1.42:48787",
        connected: true,
        latencyMs: 2,
        lastSeenMs: Date.now(),
        discoveredVia: "multicast" as const,
      },
    ];

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings({
          syncMode: currentMode,
          relayUrl: "https://relay.example.com",
          hasSyncToken: savedHasToken,
          hasLanSecret: savedHasLanSecret,
        });
      }
      if (cmd === "get_sync_status") {
        if (currentMode === "lan_p2p") {
          return makeDefaultTauriSyncStatus({
            mode: "lan_p2p",
            state: savedHasLanSecret ? "connected" : "disabled",
            connectedPeers: savedHasLanSecret ? mockPeers.length : 0,
            listenPort: savedHasLanSecret ? 48787 : null,
            latencyMs: savedHasLanSecret ? 2 : null,
            peers: savedHasLanSecret ? mockPeers : [],
          });
        }
        return makeDefaultTauriSyncStatus();
      }
      if (cmd === "search_palette") {
        return { items: [], totalCount: 0, indexedAppCount: 5, clipboardCount: 0 };
      }
      if (cmd === "save_sync_token") {
        savedHasToken = true;
        return { hasSyncToken: true };
      }
      if (cmd === "clear_sync_token") {
        savedHasToken = false;
        return { hasSyncToken: false };
      }
      if (cmd === "save_lan_secret") {
        savedHasLanSecret = true;
        return { hasLanSecret: true };
      }
      if (cmd === "clear_lan_secret") {
        savedHasLanSecret = false;
        return { hasLanSecret: false };
      }
      if (cmd === "get_lan_peers") {
        return savedHasLanSecret ? mockPeers : [];
      }
      if (cmd === "test_sync_connection") {
        return {
          ok: true,
          version: "0.1.0",
          latestSeq: 9,
          connectedDevices: 2,
          latencyMs: 7,
          errorCode: null,
          message: "Connected | v0.1.0 | 7 ms | 2 device(s)",
        };
      }
      if (cmd === "update_settings") {
        const nextSettings = args?.settings as Record<string, unknown> | undefined;
        if (nextSettings?.syncMode === "lan_p2p" || nextSettings?.syncMode === "relay") {
          currentMode = nextSettings.syncMode;
        }
        return nextSettings;
      }
      return undefined;
    });

    const { unmount } = render(<App />);

    const footerPill = await screen.findByRole("button", {
      name: "Open Cross-Device Sync settings",
    });
    expect(footerPill).toHaveTextContent("Local ready");

    // Simulate live palex://sync-status event from Rust backend for Relay and LAN P2P.
    const syncHandler = listenHandlers.get("palex://sync-status");
    expect(syncHandler).toBeDefined();
    act(() => {
      const payload: SyncStatusDto = makeDefaultTauriSyncStatus({
        mode: "relay",
        state: "connected",
        latestSeq: 9,
        latencyMs: 7,
      });
      syncHandler!({ payload });
    });
    expect(footerPill).toHaveTextContent("Relay");
    expect(footerPill).toHaveTextContent("Synced");
    expect(footerPill).toHaveTextContent("7 ms");

    act(() => {
      const payload: SyncStatusDto = makeDefaultTauriSyncStatus({
        mode: "lan_p2p",
        state: "connected",
        latencyMs: 2,
        connectedPeers: 2,
        listenPort: 48787,
        peers: mockPeers,
      });
      syncHandler!({ payload });
    });
    expect(footerPill).toHaveTextContent("LAN");
    expect(footerPill).toHaveTextContent("2 peers");

    // Clicking footer pill asks Tauri to open Settings directly on section="sync".
    await user.click(footerPill);
    expect(invokeMock).toHaveBeenCalledWith("open_settings_window", { section: "sync" });
    unmount();

    // Open Settings directly on ?view=settings&section=sync and verify Relay + LAN P2P IPC commands.
    window.history.replaceState(null, "", "/?view=settings&section=sync");
    render(<App />);
    expect(await screen.findByRole("heading", { name: "Cross-Device Sync" })).toBeInTheDocument();

    const tokenInput = screen.getByLabelText("Relay Bearer Token");
    await user.type(tokenInput, "keychain-secret-token");
    await user.click(screen.getByRole("button", { name: "Save Token" }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("save_sync_token", {
        token: "keychain-secret-token",
      });
    });
    expect(await screen.findByText("Saved securely")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Test Connection" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("test_sync_connection", {
        relayUrl: "https://relay.example.com",
        token: null,
      });
    });
    expect(
      await screen.findByText("Connected | v0.1.0 | 7 ms | 2 device(s)"),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Clear Token" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("clear_sync_token", {});
    });

    // Switch to LAN P2P mode and verify save_lan_secret, get_lan_peers, and clear_lan_secret IPC calls.
    await user.click(screen.getByRole("button", { name: "LAN P2P" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        "update_settings",
        expect.objectContaining({
          settings: expect.objectContaining({ syncMode: "lan_p2p" }),
        }),
      );
    });

    const lanSecretInput = screen.getByLabelText("Pairing Key");
    await user.type(lanSecretInput, "lan-keychain-secret-1234");
    await user.click(screen.getByRole("button", { name: "Save Key" }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("save_lan_secret", {
        secret: "lan-keychain-secret-1234",
      });
    });
    expect(await screen.findByText("win-studio")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("get_lan_peers", {});
    });

    await user.click(screen.getByRole("button", { name: "Clear Key" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("clear_lan_secret", {});
    });
  });

  it("handles palex://search-patch, palex://task-stream, cancel_stream_task, and Extensions IPC commands in Tauri runtime", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);

    let lastSearchQueryId = 0;

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings();
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus();
      }
      if (cmd === "search_palette") {
        lastSearchQueryId = Number(args?.queryId ?? 1);
        return {
          items: [
            {
              id: "shell:run:echo hi",
              providerId: "shell",
              title: "echo hi",
              subtitle: "Run command in Palex",
              category: "command",
              score: 900,
              matchIndices: [],
              actions: [{ id: "run", label: "Run", isDefault: true }],
              payload: { command: "echo hi" },
            },
          ],
          totalCount: 1,
          indexedAppCount: 5,
          clipboardCount: 0,
          queryId: lastSearchQueryId,
          activeScope: null,
          pendingProviders: ["file_search"],
        };
      }
      if (cmd === "execute_palette_item") {
        return {
          action: "stream_started",
          message: "Running echo hi",
          keepOpen: true,
          taskId: "tauri-task-7",
          detail: {
            kind: "terminal_stream",
            taskId: "tauri-task-7",
            command: "echo hi",
            cwd: "/workspace",
            stdout: "",
            stderr: "",
            running: true,
            exitCode: null,
            durationMs: null,
          },
        };
      }
      if (cmd === "cancel_stream_task") {
        return { cancelled: true };
      }
      if (cmd === "list_extensions" || cmd === "refresh_extensions") {
        return [
          {
            id: "ext.demo",
            name: "Demo External Plugin",
            description: "JSON-RPC demo plugin",
            version: "1.0.0",
            tier: "external",
            enabled: true,
            triggers: ["demo"],
            health: "ready",
            healthMessage: "Idle",
            permissions: ["filesystem.read"],
            settingsSchema: [],
          },
        ];
      }
      if (cmd === "test_file_search_backend") {
        return {
          ok: true,
          backendName: "Everything IPC",
          version: "v1.5 pipe",
          message: "Connected in 3 ms",
          latencyMs: 3,
        };
      }
      if (cmd === "refresh_currency_rates") {
        return {
          ok: true,
          source: "open.er-api.com",
          currencyCount: 32,
          updatedAtMs: Date.now(),
          message: "Updated 32 rates",
        };
      }
      if (cmd === "save_provider_secret") {
        return { saved: true };
      }
      if (cmd === "clear_provider_secret") {
        return { saved: false };
      }
      return undefined;
    });

    const { unmount } = render(<App />);
    expect(await screen.findByText("echo hi")).toBeInTheDocument();

    // Verify stale palex://search-patch is ignored and fresh queryId merges cleanly
    const patchHandler = listenHandlers.get("palex://search-patch");
    expect(patchHandler).toBeDefined();
    act(() => {
      patchHandler!({
        payload: {
          queryId: lastSearchQueryId + 10,
          providerId: "file_search",
          items: [
            {
              id: "stale:1",
              providerId: "file_search",
              title: "stale.rs",
              subtitle: "/stale.rs",
              category: "file",
              score: 9999,
              matchIndices: [],
            },
          ],
          done: true,
        },
      });
    });
    expect(screen.queryByText("stale.rs")).not.toBeInTheDocument();

    act(() => {
      patchHandler!({
        payload: {
          queryId: lastSearchQueryId,
          providerId: "file_search",
          items: [
            {
              id: "fresh:1",
              providerId: "file_search",
              title: "fresh-hit.rs",
              subtitle: "/fresh-hit.rs",
              category: "file",
              score: 500,
              matchIndices: [],
            },
          ],
          done: true,
        },
      });
    });
    expect(await screen.findByText("fresh-hit.rs")).toBeInTheDocument();

    // Execute command -> streams via palex://task-stream -> Stop calls cancel_stream_task
    const searchInput = screen.getByRole("combobox");
    await user.keyboard("{Enter}");
    expect(searchInput).toBeInTheDocument();
    const termPane = await screen.findByLabelText("Terminal Output");

    const taskHandler = listenHandlers.get("palex://task-stream");
    expect(taskHandler).toBeDefined();
    act(() => {
      taskHandler!({
        payload: {
          taskId: "tauri-task-7",
          command: "echo hi",
          cwd: "/workspace",
          chunk: "hi from tauri\n",
          stream: "stdout",
          done: false,
          exitCode: null,
          durationMs: null,
        },
      });
    });
    expect(within(termPane).getByText(/hi from tauri/)).toBeInTheDocument();

    await user.click(within(termPane).getByRole("button", { name: "Stop" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("cancel_stream_task", {
        taskId: "tauri-task-7",
      });
    });
    unmount();

    // Open Settings -> Extensions in Tauri runtime and verify new IPC commands
    window.history.replaceState(null, "", "/?view=settings&section=extensions");
    render(<App />);
    expect(await screen.findByText("Demo External Plugin")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Test Backend" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("test_file_search_backend", {});
    });

    await user.click(screen.getByRole("button", { name: "Refresh Rates" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("refresh_currency_rates", {});
    });

    await user.click(screen.getByRole("button", { name: "Reload Plugins" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("refresh_extensions", {});
    });
  });

  it("maps Rust color swatch palette icon to SwatchIcon and deduplicates Spotlight test output in Tauri runtime", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings();
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus();
      }
      if (cmd === "search_palette") {
        return {
          items: [
            {
              id: "smart_eval:color:#CF4529",
              providerId: "builtin.smart_eval",
              title: "#CF4529",
              subtitle: "rgb(207, 69, 41) | hsl(10, 67%, 49%)",
              category: "calculator",
              score: 1000,
              matchIndices: [],
              highlightCard: true,
              badge: { label: "Color", tone: "peach" },
              icon: { kind: "builtin", name: "palette", tone: "peach" },
              preview: {
                kind: "color_swatch",
                hex: "#CF4529",
                rgb: "rgb(207, 69, 41)",
                hsl: "hsl(10, 67%, 49%)",
              },
            },
          ],
          totalCount: 1,
          indexedAppCount: 5,
          clipboardCount: 0,
          queryId: 1,
          activeScope: null,
          pendingProviders: [],
        };
      }
      if (cmd === "list_extensions") {
        return [];
      }
      if (cmd === "test_file_search_backend") {
        return {
          ok: true,
          backendName: "macOS Spotlight (mdfind)",
          version: "Spotlight",
          message: "macOS Spotlight (mdfind) ready (1 sample match(es))",
          latencyMs: 9,
        };
      }
      return undefined;
    });

    const { unmount } = render(<App />);
    const colorOption = (await screen.findAllByRole("option"))[0];
    const swatchTile = colorOption.querySelector('[data-icon="swatch"]');
    expect(swatchTile).not.toBeNull();
    expect(swatchTile!.querySelectorAll("circle")).toHaveLength(3);
    unmount();

    window.history.replaceState(null, "", "/?view=settings&section=extensions");
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Test Backend" }));

    expect(
      await screen.findByText("macOS Spotlight (mdfind) ready (1 sample match(es))"),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("macOS Spotlight (mdfind) (Spotlight)"),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText(
        "macOS Spotlight (mdfind): macOS Spotlight (mdfind) ready (1 sample match(es))",
      ),
    ).not.toBeInTheDocument();
    expect(screen.getByText("macOS Spotlight (mdfind)")).toBeInTheDocument();
  });

  it("wires custom tray popover IPC commands and refreshes live state on palex://tray-opened", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/?view=tray");

    let latestClipCount = 4;
    let latestSyncState: SyncStatusDto = makeDefaultTauriSyncStatus({
      mode: "relay",
      state: "connected",
      latestSeq: 12,
    });

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings({ syncEnabled: true, syncMode: "relay" });
      }
      if (cmd === "get_sync_status") {
        return latestSyncState;
      }
      if (cmd === "search_palette") {
        return {
          items: [
            {
              id: "clip:99",
              category: "clipboard",
              title: "cargo test --workspace",
              subtitle: "Terminal",
              clip: {
                id: 99,
                kind: "text",
                previewText: "cargo test --workspace",
                fullText: "cargo test --workspace",
                pinned: false,
                sourceApp: "Terminal",
                createdAt: Date.now(),
              },
            },
          ],
          totalCount: 1,
          indexedAppCount: 11,
          clipboardCount: latestClipCount,
          queryId: 1,
          activeScope: null,
          pendingProviders: [],
        };
      }
      return undefined;
    });

    render(<App />);
    expect(await screen.findByText("11 apps")).toBeInTheDocument();
    expect(screen.getByText("4 clips")).toBeInTheDocument();
    expect(await screen.findByText("Synced")).toBeInTheDocument();

    // Simulate backend reopening tray after sync fault & new clip arrival.
    latestClipCount = 7;
    latestSyncState = makeDefaultTauriSyncStatus({
      mode: "relay",
      state: "auth_error",
      message: "Token rejected",
    });
    const trayOpenedHandler = listenHandlers.get("palex://tray-opened");
    expect(trayOpenedHandler).toBeDefined();
    await act(async () => {
      trayOpenedHandler?.({ payload: null });
    });

    expect(await screen.findByText("7 clips")).toBeInTheDocument();
    expect(
      await screen.findByText("Auth failed - open Sync settings"),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Palette" }));
    expect(invokeMock).toHaveBeenCalledWith("show_palette_window_cmd", {});

    await user.click(screen.getByRole("button", { name: /Extensions & Plugins/i }));
    expect(invokeMock).toHaveBeenCalledWith("open_settings_window", { section: "extensions" });

    fireEvent.keyDown(window, { key: "Escape" });
    expect(invokeMock).toHaveBeenCalledWith("hide_tray_popup", {});

    await user.click(screen.getByRole("button", { name: "Quit Palex" }));
    expect(invokeMock).toHaveBeenCalledWith("quit_app", {});
  });

  it("hides the palette window on global Escape even when search input is blurred and refocuses on palex://palette-opened", async () => {
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/");

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings();
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus();
      }
      if (cmd === "search_palette") {
        return {
          items: [],
          totalCount: 0,
          indexedAppCount: 2,
          clipboardCount: 0,
          commandCount: 15,
        };
      }
      return undefined;
    });

    render(<App />);
    const input = (await screen.findByRole("combobox")) as HTMLInputElement;

    // Blur focus away from the search input (simulating click on empty state or drag region).
    input.blur();
    expect(document.activeElement).not.toBe(input);

    // Pressing Escape on window must still hide the palette without requiring clicking the input first.
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("hide_palette_window", {});
    });

    // Backend palex://palette-opened event restores focus directly to the search input.
    const openedHandler = listenHandlers.get("palex://palette-opened");
    expect(openedHandler).toBeDefined();
    act(() => {
      openedHandler?.({ payload: null });
    });
    expect(document.activeElement).toBe(input);
  });

  it("hides the Command Palette immediately on Escape after copying (even when query is active or focus left the input)", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/");

    const clipItem = {
      id: "clip:esc-test-1",
      category: "clipboard",
      title: "cargo clippy --workspace",
      subtitle: "Text - Terminal",
      score: 100,
      matchIndices: [],
      clip: {
        id: "esc-test-1",
        kind: "text",
        previewText: "cargo clippy --workspace",
        inlineText: "cargo clippy --workspace",
        byteSize: 24,
        sha256: "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
        sourceApp: "Terminal",
        originDeviceId: "mac-local",
        originPlatform: "macos",
        createdAtMs: Date.now(),
        pinned: false,
      },
    };

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings();
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus();
      }
      if (cmd === "search_palette") {
        return {
          items: [clipItem],
          totalCount: 1,
          indexedAppCount: 5,
          clipboardCount: 1,
          commandCount: 15,
          queryId: 1,
          activeScope: null,
          pendingProviders: [],
        };
      }
      if (cmd === "execute_palette_item") {
        return {
          action: "copied_clip",
          message: "cargo clippy --workspace",
        };
      }
      return undefined;
    });

    render(<App />);
    const row = await screen.findByRole("option", { name: /cargo clippy --workspace/i });
    const searchInput = screen.getByRole("combobox") as HTMLInputElement;

    // 1. Clicking a result row copies the item and pressing Escape immediately hides the palette.
    await user.click(row);
    expect(await screen.findByText("Copied to clipboard")).toBeInTheDocument();
    await act(async () => {
      fireEvent.keyDown(window, { key: "Escape" });
    });
    expect(invokeMock).toHaveBeenCalledWith("hide_palette_window", {});

    // 2. Typing a query, copying via Enter, then pressing Escape hides immediately on 1st press.
    invokeMock.mockClear();
    await user.type(searchInput, "cargo");
    expect(searchInput.value).toBe("cargo");
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        "search_palette",
        expect.objectContaining({ query: "cargo" }),
      );
    });
    await act(async () => {
      fireEvent.keyDown(searchInput, { key: "Enter" });
    });
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        "execute_palette_item",
        expect.objectContaining({ id: "clip:esc-test-1" }),
      );
    });
    await act(async () => {
      searchInput.blur();
    });
    expect(document.activeElement).toBe(document.body);
    await act(async () => {
      fireEvent.keyDown(window, { key: "Escape" });
    });
    expect(invokeMock).toHaveBeenCalledWith("hide_palette_window", {});

    // 3. Typing without copying keeps progressive Escape: 1st clears query, 2nd hides.
    invokeMock.mockClear();
    await user.clear(searchInput);
    await user.type(searchInput, "clippy");
    expect(searchInput.value).toBe("clippy");
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        "search_palette",
        expect.objectContaining({ query: "clippy" }),
      );
    });
    await act(async () => {
      fireEvent.keyDown(window, { key: "Escape", isComposing: true });
    });
    expect(searchInput.value).toBe("clippy");
    expect(invokeMock).not.toHaveBeenCalledWith("hide_palette_window", {});

    await act(async () => {
      fireEvent.keyDown(window, { key: "Escape" });
    });
    expect(searchInput.value).toBe("");
    expect(invokeMock).not.toHaveBeenCalledWith("hide_palette_window", {});
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        "search_palette",
        expect.objectContaining({ query: "" }),
      );
    });

    await act(async () => {
      searchInput.blur();
      fireEvent.keyDown(window, { key: "Escape" });
    });
    expect(invokeMock).toHaveBeenCalledWith("hide_palette_window", {});
  });

  it("wires updater IPC commands, live progress events, and manual-download fallback in Tauri runtime", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/?view=settings&section=general");

    let currentSettings = makeDefaultTauriSettings({ autoCheckUpdates: true });
    let currentUpdateStatus = {
      phase: "idle",
      currentVersion: "0.1.1",
      latestVersion: null as string | null,
      releaseTag: null as string | null,
      releaseNotes: null as string | null,
      releaseUrl: null as string | null,
      publishedAt: null as string | null,
      assetName: null as string | null,
      assetSize: null as number | null,
      downloadedBytes: 0,
      totalBytes: null as number | null,
      canSelfInstall: true,
      checkedAtMs: null as number | null,
      message: null as string | null,
    };

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") return currentSettings;
      if (cmd === "get_sync_status") return makeDefaultTauriSyncStatus();
      if (cmd === "get_update_status") return currentUpdateStatus;
      if (cmd === "update_settings") {
        currentSettings = {
          ...currentSettings,
          ...((args?.settings as Record<string, unknown>) ?? {}),
        };
        return currentSettings;
      }
      if (cmd === "check_for_updates") {
        currentUpdateStatus = {
          ...currentUpdateStatus,
          phase: "available",
          latestVersion: "0.1.2",
          releaseTag: "v0.1.2",
          releaseNotes: "- Faster clipboard thumbnails\n- Auto-update support",
          releaseUrl: "https://github.com/Nexusyyan/palex/releases/tag/v0.1.2",
          publishedAt: "2026-11-29T09:00:00Z",
          assetName: "palex-v0.1.2-aarch64-macos.zip",
          assetSize: 5_000_000,
          totalBytes: 5_000_000,
          canSelfInstall: true,
        };
        return currentUpdateStatus;
      }
      if (cmd === "install_update") {
        currentUpdateStatus = {
          ...currentUpdateStatus,
          phase: "installing",
          downloadedBytes: 5_000_000,
        };
        return currentUpdateStatus;
      }
      if (cmd === "open_release_page") {
        return undefined;
      }
      return {};
    });

    render(<App initialView="settings" />);

    expect(await screen.findByText("Software Updates")).toBeInTheDocument();
    expect(await screen.findByText("v0.1.1")).toBeInTheDocument();

    // Toggle automatic update checks and verify update_settings IPC payload.
    const autoSwitch = screen.getByRole("switch", {
      name: "Check for Updates Automatically",
    });
    expect(autoSwitch).toHaveAttribute("aria-checked", "true");
    await user.click(autoSwitch);
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        "update_settings",
        expect.objectContaining({
          settings: expect.objectContaining({ autoCheckUpdates: false }),
        }),
      );
    });

    // Click Check for Updates -> renders available release details and Download & Restart CTA.
    await user.click(screen.getByRole("button", { name: "Check for Updates" }));
    expect(await screen.findByText("v0.1.2 available")).toBeInTheDocument();
    expect(screen.getByText("Palex v0.1.2")).toBeInTheDocument();

    // Live download progress event from Rust backend updates the progress bar smoothly.
    const updateListener = listenHandlers.get("palex://update-status");
    expect(updateListener).toBeDefined();
    await act(async () => {
      updateListener?.({
        payload: {
          ...currentUpdateStatus,
          phase: "downloading",
          downloadedBytes: 2_500_000,
          totalBytes: 5_000_000,
        },
      });
    });
    expect(await screen.findByText("Downloading 50%")).toBeInTheDocument();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "50");

    // Return to available state, click Download & Restart -> calls install_update IPC.
    await act(async () => {
      updateListener?.({ payload: currentUpdateStatus });
    });
    await user.click(screen.getByRole("button", { name: "Download & Restart" }));
    expect(invokeMock).toHaveBeenCalledWith("install_update", {});
    expect(await screen.findByText("Restarting...")).toBeInTheDocument();

    // Verify Release Notes button opens the GitHub release URL via open_release_page IPC.
    await user.click(screen.getByRole("button", { name: "Release Notes" }));
    expect(invokeMock).toHaveBeenCalledWith("open_release_page", {});

    // When canSelfInstall is false, primary CTA falls back to Download from GitHub.
    await act(async () => {
      updateListener?.({
        payload: {
          ...currentUpdateStatus,
          phase: "available",
          canSelfInstall: false,
        },
      });
    });
    expect(
      await screen.findByRole("button", { name: "Download from GitHub" }),
    ).toBeInTheDocument();
  });

  it("auto-clears query, scope, and tab according to palette-hidden/palette-opened policy and persists Settings -> General selector", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/");

    let currentSettings = makeDefaultTauriSettings({ autoClearSearch: "immediately" });

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") return currentSettings;
      if (cmd === "get_sync_status") return makeDefaultTauriSyncStatus();
      if (cmd === "search_palette") {
        return {
          items: [],
          totalCount: 0,
          indexedAppCount: 4,
          clipboardCount: 2,
          commandCount: 15,
          queryId: Number(args?.queryId ?? 1),
          activeScope: null,
          pendingProviders: [],
        };
      }
      if (cmd === "update_settings") {
        currentSettings = {
          ...currentSettings,
          ...((args?.settings as Record<string, unknown>) ?? {}),
        };
        return currentSettings;
      }
      return undefined;
    });

    const { unmount } = render(<App />);
    const input = (await screen.findByRole("combobox")) as HTMLInputElement;

    // 1. Default "immediately": typing a prefixed scope query and switching tabs clears immediately on palex://palette-hidden.
    await user.type(input, "tr hello world");
    expect(screen.getByTestId("palex-scope-pill")).toHaveTextContent("Translate");
    expect(input.value).toBe("hello world");

    const hiddenHandler = listenHandlers.get("palex://palette-hidden");
    const openedHandler = listenHandlers.get("palex://palette-opened");
    const settingsHandler = listenHandlers.get("palex://settings-updated");
    expect(hiddenHandler).toBeDefined();
    expect(openedHandler).toBeDefined();
    expect(settingsHandler).toBeDefined();

    act(() => {
      hiddenHandler?.({ payload: null });
    });
    expect(input.value).toBe("");
    expect(screen.queryByTestId("palex-scope-pill")).not.toBeInTheDocument();

    // 2. Switch live policy to "after_30s": hiding keeps query/tab; reopening within window (shouldClear=false) preserves them.
    act(() => {
      currentSettings = makeDefaultTauriSettings({ autoClearSearch: "after_30s" });
      settingsHandler?.({ payload: currentSettings });
    });

    await user.click(screen.getByRole("tab", { name: /Apps/i }));
    expect(screen.getByRole("tab", { name: /Apps/i })).toHaveAttribute("aria-selected", "true");
    await user.type(input, "notes");
    expect(input.value).toBe("notes");

    act(() => {
      hiddenHandler?.({ payload: null });
    });
    expect(input.value).toBe("notes");

    act(() => {
      openedHandler?.({ payload: { shouldClear: false } });
    });
    expect(input.value).toBe("notes");
    expect(screen.getByRole("tab", { name: /Apps/i })).toHaveAttribute("aria-selected", "true");
    expect(document.activeElement).toBe(input);

    // 3. Reopening after threshold expires (shouldClear=true) clears query and resets tab back to All.
    act(() => {
      openedHandler?.({ payload: { shouldClear: true } });
    });
    expect(input.value).toBe("");
    expect(screen.getByRole("tab", { name: /All/i })).toHaveAttribute("aria-selected", "true");
    expect(document.activeElement).toBe(input);
    unmount();

    // 4. Settings -> General segmented control reads current mode and persists updates via update_settings IPC.
    window.history.replaceState(null, "", "/?view=settings&section=general");
    render(<App initialView="settings" />);
    const autoClearGroup = await screen.findByRole("group", {
      name: "Auto-Clear Search on Reopen",
    });
    expect(within(autoClearGroup).getByRole("button", { name: "30s" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );

    await user.click(within(autoClearGroup).getByRole("button", { name: "1m" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        "update_settings",
        expect.objectContaining({
          settings: expect.objectContaining({ autoClearSearch: "after_1m" }),
        }),
      );
    });
    expect(within(autoClearGroup).getByRole("button", { name: "1m" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });

  it("keeps the first result selected after opening, typing, and async patches while ignoring stationary mouse hover until physical movement", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/");

    let lastSearchQueryId = 0;

    const baseResults = [
      {
        id: "app:alpha",
        title: "Alpha App",
        subtitle: "/Applications/Alpha.app",
        category: "app",
        score: 900,
        matchIndices: [],
        appPath: "/Applications/Alpha.app",
      },
      {
        id: "app:beta",
        title: "Beta App",
        subtitle: "/Applications/Beta.app",
        category: "app",
        score: 800,
        matchIndices: [],
        appPath: "/Applications/Beta.app",
      },
      {
        id: "app:gamma",
        title: "Gamma App",
        subtitle: "/Applications/Gamma.app",
        category: "app",
        score: 700,
        matchIndices: [],
        appPath: "/Applications/Gamma.app",
      },
    ];

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") return makeDefaultTauriSettings();
      if (cmd === "get_sync_status") return makeDefaultTauriSyncStatus();
      if (cmd === "search_palette") {
        lastSearchQueryId = Number(args?.queryId ?? 1);
        return {
          items: baseResults,
          totalCount: baseResults.length,
          indexedAppCount: 3,
          clipboardCount: 0,
          commandCount: 0,
          queryId: lastSearchQueryId,
          activeScope: null,
          pendingProviders: ["file_search"],
        };
      }
      if (cmd === "execute_palette_item") {
        return { action: "launched_app", message: String(args?.id ?? "") };
      }
      return undefined;
    });

    render(<App />);
    const input = (await screen.findByRole("combobox")) as HTMLInputElement;
    const options = await screen.findAllByRole("option");
    expect(options).toHaveLength(3);
    expect(options[0]).toHaveAttribute("aria-selected", "true");

    // 1. Stationary mouseEnter right after mount/open must NOT steal selection from the first row.
    fireEvent.mouseEnter(options[2]);
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    expect(options[2]).toHaveAttribute("aria-selected", "false");

    // 2. Deliberate physical pointer movement (>= 4px) unlocks hover selection smoothly.
    fireEvent.mouseMove(options[2], { clientX: 200, clientY: 220 });
    fireEvent.mouseMove(options[2], { clientX: 210, clientY: 220 });
    expect(options[2]).toHaveAttribute("aria-selected", "true");
    expect(options[0]).toHaveAttribute("aria-selected", "false");

    // 3. Typing immediately snaps selection back to row 0 and ignores stationary pointer events.
    await user.type(input, "a");
    await waitFor(() => {
      const currentOptions = screen.getAllByRole("option");
      expect(currentOptions[0]).toHaveAttribute("aria-selected", "true");
    });

    const afterTypeOptions = screen.getAllByRole("option");
    fireEvent.mouseEnter(afterTypeOptions[2]);
    fireEvent.mouseMove(afterTypeOptions[2], { clientX: 210, clientY: 220 });
    expect(afterTypeOptions[0]).toHaveAttribute("aria-selected", "true");
    expect(afterTypeOptions[2]).toHaveAttribute("aria-selected", "false");

    // 4. Async Phase 2 patch inserting a higher-scoring item at index 0 keeps index 0 selected
    //    because the user has not manually moved selection since typing.
    const patchHandler = listenHandlers.get("palex://search-patch");
    expect(patchHandler).toBeDefined();
    act(() => {
      patchHandler?.({
        payload: {
          queryId: lastSearchQueryId,
          providerId: "file_search",
          items: [
            {
              id: "file:top-hit",
              providerId: "file_search",
              title: "a-top-match.md",
              subtitle: "/workspace/a-top-match.md",
              category: "file",
              score: 1200,
              matchIndices: [0],
            },
          ],
          done: true,
        },
      });
    });

    const patchedOptions = await screen.findAllByRole("option");
    expect(patchedOptions[0]).toHaveTextContent("a-top-match.md");
    expect(patchedOptions[0]).toHaveAttribute("aria-selected", "true");

    // 5. ArrowDown locks pointer hover so stationary mouseEnter cannot hijack keyboard selection.
    fireEvent.keyDown(window, { key: "ArrowDown" });
    expect(patchedOptions[1]).toHaveAttribute("aria-selected", "true");
    fireEvent.mouseEnter(patchedOptions[3]);
    expect(patchedOptions[1]).toHaveAttribute("aria-selected", "true");
    expect(patchedOptions[3]).toHaveAttribute("aria-selected", "false");
  });

  it("invokes preview_merged_clips and copy_merged_clips with ordered IDs and separator in Tauri runtime", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/");

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings();
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus();
      }
      if (cmd === "search_palette") {
        return {
          items: [
            {
              id: "clip:t1",
              title: "First Tauri clip",
              subtitle: "Notes - win",
              category: "clipboard",
              score: 900,
              matchIndices: [],
              clip: {
                id: "t1",
                kind: "text",
                mime: "text/plain",
                sha256: "sha1",
                byteSize: 16,
                previewText: "First Tauri clip",
                inlineText: "First Tauri clip",
                originDeviceId: "win",
                originPlatform: "windows",
                sourceApp: "Notes",
                createdAtMs: Date.now() - 10_000,
                pinned: false,
                isTextComplete: true,
              },
            },
            {
              id: "clip:t2",
              title: "Second Tauri clip",
              subtitle: "Code - win",
              category: "clipboard",
              score: 890,
              matchIndices: [],
              clip: {
                id: "t2",
                kind: "text",
                mime: "text/plain",
                sha256: "sha2",
                byteSize: 17,
                previewText: "Second Tauri clip",
                inlineText: "Second Tauri clip",
                originDeviceId: "win",
                originPlatform: "windows",
                sourceApp: "Code",
                createdAtMs: Date.now() - 20_000,
                pinned: false,
                isTextComplete: true,
              },
            },
          ],
          totalCount: 2,
          indexedAppCount: 0,
          clipboardCount: 2,
          commandCount: 0,
        };
      }
      if (cmd === "preview_merged_clips") {
        const ids = (args?.ids as string[]) ?? [];
        const separator = String(args?.separator ?? "\n");
        const textMap: Record<string, string> = {
          t1: "First Tauri clip",
          t2: "Second Tauri clip",
        };
        const mergedText = ids.map((id) => textMap[id] ?? id).join(separator);
        return {
          entries: ids.map((id) => ({
            id,
            previewText: textMap[id] ?? id,
            byteSize: (textMap[id] ?? id).length,
            complete: true,
            sourceApp: "Notes",
          })),
          separator,
          mergedText,
          totalBytes: mergedText.length,
          totalChars: mergedText.length,
          complete: true,
          issues: [],
        };
      }
      if (cmd === "copy_merged_clips") {
        const ids = (args?.ids as string[]) ?? [];
        return {
          itemCount: ids.length,
          byteSize: 35,
          charCount: 35,
          sha256: "merged-sha",
        };
      }
      return undefined;
    });

    render(<App />);
    const listbox = await screen.findByRole("listbox");
    await within(listbox).findByText("First Tauri clip");

    await user.click(
      screen.getByRole("button", { name: "Toggle multi-select merge mode" }),
    );
    await user.click(within(listbox).getByText("First Tauri clip"));
    await user.click(within(listbox).getByText("Second Tauri clip"));

    const mergePane = await screen.findByLabelText("Ordered Merge & Copy");
    await user.click(within(mergePane).getByRole("button", { name: "Move item 2 up" }));
    await user.click(within(mergePane).getByRole("button", { name: /Blank line/i }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("preview_merged_clips", {
        ids: ["t2", "t1"],
        separator: "\n\n",
      });
    });

    await user.click(within(mergePane).getByRole("button", { name: "Copy Merged" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("copy_merged_clips", {
        ids: ["t2", "t1"],
        separator: "\n\n",
      });
    });
  });

  it("supports threshold-guarded dragging and double-click centering on palette top and bottom bars without hijacking interactive controls", async () => {
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/");

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings();
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus();
      }
      if (cmd === "search_palette") {
        return {
          items: [],
          totalCount: 0,
          indexedAppCount: 4,
          clipboardCount: 2,
          commandCount: 15,
        };
      }
      return undefined;
    });

    const { container } = render(<App />);
    const input = (await screen.findByRole("combobox")) as HTMLInputElement;
    const header = container.querySelector(".palex-search-header") as HTMLElement;
    const tabsBar = container.querySelector(".palex-tabs-bar") as HTMLElement;
    const footer = container.querySelector(".palex-footer") as HTMLElement;
    const searchIcon = container.querySelector(".palex-search-icon") as HTMLElement;
    const appsTab = screen.getByRole("tab", { name: /Apps/i });
    const settingsBtn = screen.getByRole("button", { name: "Settings" });

    // Palette bars intentionally avoid Tauri's built-in data-tauri-drag-region so
    // single clicks never enter OS move loops prematurely and double-clicks center instead of maximizing.
    expect(tabsBar.hasAttribute("data-tauri-drag-region")).toBe(false);
    expect(footer.hasAttribute("data-tauri-drag-region")).toBe(false);

    // 1. Sub-threshold jitter (< 4px) on the tabs bar does not trigger native dragging.
    fireEvent.mouseDown(tabsBar, { button: 0, detail: 1, clientX: 200, clientY: 56 });
    fireEvent.mouseMove(window, { buttons: 1, clientX: 202, clientY: 58 });
    fireEvent.mouseUp(window);
    expect(startDraggingMock).not.toHaveBeenCalled();

    // 2. Dragging >= 4px on blank top/bottom chrome invokes native startDragging().
    fireEvent.mouseDown(tabsBar, { button: 0, detail: 1, clientX: 200, clientY: 56 });
    fireEvent.mouseMove(window, { buttons: 1, clientX: 208, clientY: 56 });
    expect(startDraggingMock).toHaveBeenCalledTimes(1);
    fireEvent.mouseUp(window);

    fireEvent.mouseDown(footer, { button: 0, detail: 1, clientX: 300, clientY: 440 });
    fireEvent.mouseMove(window, { buttons: 1, clientX: 300, clientY: 448 });
    expect(startDraggingMock).toHaveBeenCalledTimes(2);
    fireEvent.mouseUp(window);

    // 3. Interactive controls (input, tab buttons, footer buttons) never start dragging or center.
    fireEvent.mouseDown(input, { button: 0, detail: 1, clientX: 120, clientY: 20 });
    fireEvent.mouseMove(window, { buttons: 1, clientX: 160, clientY: 20 });
    fireEvent.mouseUp(window);
    fireEvent.doubleClick(input);
    fireEvent.mouseDown(appsTab, { button: 0, detail: 2, clientX: 90, clientY: 56 });
    fireEvent.doubleClick(appsTab);
    fireEvent.doubleClick(settingsBtn);
    expect(startDraggingMock).toHaveBeenCalledTimes(2);
    expect(invokeMock).not.toHaveBeenCalledWith("center_palette_window", {});

    // 4. Double-clicking blank tabs bar (mousedown detail=2 + dblclick) centers once and refocuses input.
    input.blur();
    fireEvent.mouseDown(tabsBar, { button: 0, detail: 2, clientX: 260, clientY: 56 });
    fireEvent.doubleClick(tabsBar);
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("center_palette_window", {});
    });
    const centerCallsAfterTabs = invokeMock.mock.calls.filter(
      ([cmd]) => cmd === "center_palette_window",
    ).length;
    expect(centerCallsAfterTabs).toBe(1);
    expect(document.activeElement).toBe(input);
    expect(await screen.findByText("Palette centered")).toBeInTheDocument();

    // 5. Double-clicking the bottom bar or header icon after dedupe window also centers cleanly.
    const nowSpy = vi.spyOn(Date, "now").mockReturnValue(Date.now() + 1000);
    try {
      fireEvent.doubleClick(footer);
      await waitFor(() => {
        const count = invokeMock.mock.calls.filter(
          ([cmd]) => cmd === "center_palette_window",
        ).length;
        expect(count).toBe(2);
      });

      nowSpy.mockReturnValue(Date.now() + 2000);
      fireEvent.mouseDown(searchIcon, { button: 0, detail: 2, clientX: 16, clientY: 20 });
      await waitFor(() => {
        const count = invokeMock.mock.calls.filter(
          ([cmd]) => cmd === "center_palette_window",
        ).length;
        expect(count).toBe(3);
      });
      expect(header).toBeInTheDocument();
    } finally {
      nowSpy.mockRestore();
    }
  });

  it("preserves plain string Tauri IPC errors in updater check and install failure UI", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/?view=settings&section=general");

    const availableStatus = {
      phase: "available",
      currentVersion: "0.1.8",
      latestVersion: "0.1.9",
      releaseTag: "v0.1.9",
      releaseNotes: "Proxy update fix",
      releaseUrl: "https://github.com/Nexusyyan/palex/releases/tag/v0.1.9",
      publishedAt: "2026-12-05T12:00:00Z",
      assetName: "palex-v0.1.9-x86_64-windows.exe",
      assetSize: 10_000_000,
      downloadedBytes: 0,
      totalBytes: 10_000_000,
      canSelfInstall: true,
      checkedAtMs: Date.now(),
      message: null as string | null,
    };

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") return makeDefaultTauriSettings();
      if (cmd === "get_sync_status") return makeDefaultTauriSyncStatus();
      if (cmd === "get_update_status") return availableStatus;
      if (cmd === "check_for_updates") {
        throw "failed to contact update server: connection timed out";
      }
      if (cmd === "install_update") {
        throw "download stream interrupted: unexpected EOF";
      }
      return undefined;
    });

    render(<App initialView="settings" />);
    expect(await screen.findByText("Palex v0.1.9")).toBeInTheDocument();

    // 1. Plain string rejection from install_update must surface verbatim (not generic fallback).
    await user.click(screen.getByRole("button", { name: "Download & Restart" }));
    const installAlert = await screen.findByRole("alert");
    expect(installAlert).toHaveTextContent("download stream interrupted: unexpected EOF");

    // 2. Plain string rejection from check_for_updates must also surface verbatim.
    await user.click(screen.getByRole("button", { name: "Check for Updates" }));
    await waitFor(() => {
      expect(screen.getByRole("alert")).toHaveTextContent(
        "failed to contact update server: connection timed out",
      );
    });
  });

  it("paginates large clipboard histories with virtualized DOM rows and exact pinned counts", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);

    const TOTAL_CLIPS = 180;
    const PINNED_CLIPS = 65;
    const allClips = Array.from({ length: TOTAL_CLIPS }, (_, idx) => {
      const id = `paged-${String(idx + 1).padStart(3, "0")}`;
      const title = `Clipboard item #${String(idx + 1).padStart(3, "0")}`;
      return {
        id: `clip:${id}`,
        title,
        subtitle: "Notes - mac-studio01",
        category: "clipboard" as const,
        score: 1_000_000 - idx,
        matchIndices: [],
        clip: {
          id,
          kind: "text" as const,
          mime: "text/plain",
          sha256: String(idx + 1).padStart(64, "0"),
          byteSize: title.length,
          previewText: title,
          inlineText: title,
          originDeviceId: "mac-studio01",
          originPlatform: "macos" as const,
          sourceApp: "Notes",
          createdAtMs: Date.now() - idx * 60_000,
          pinned: idx < PINNED_CLIPS,
          isTextComplete: true,
        },
      };
    });

    const seenOffsets: number[] = [];
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") return makeDefaultTauriSettings({ locale: "en" });
      if (cmd === "get_sync_status") return makeDefaultTauriSyncStatus();
      if (cmd === "search_palette") {
        const tab = String(args?.tab ?? "all");
        const limit = typeof args?.limit === "number" ? args.limit : 50;
        const offset = typeof args?.offset === "number" ? args.offset : 0;
        if (tab === "clipboard") {
          seenOffsets.push(offset);
        }
        const source =
          tab === "pinned" ? allClips.filter((entry) => entry.clip.pinned) : allClips;
        const page = source.slice(offset, offset + limit);
        return {
          items: page,
          totalCount: source.length,
          indexedAppCount: 4,
          clipboardCount: TOTAL_CLIPS,
          pinnedCount: PINNED_CLIPS,
          hasMore: offset + page.length < source.length,
          commandCount: 8,
        };
      }
      return undefined;
    });

    render(<App />);

    // Exact pinnedCount (65) shows in Pinned tab badge even though first page only fetched 50 items.
    const pinnedTab = await screen.findByRole("tab", { name: /Pinned/i });
    await waitFor(() => {
      expect(pinnedTab).toHaveTextContent("65");
    });

    // Switch to Clipboard tab: initial page loads 50 of 180, virtualizer keeps DOM rows bounded.
    const clipboardTab = screen.getByRole("tab", { name: /Clipboard/i });
    await user.click(clipboardTab);

    const loadMoreBtn = await screen.findByRole("button", { name: /Load more \(50 \/ 180\)/i });
    expect(loadMoreBtn).toBeInTheDocument();

    const initialOptions = screen.getAllByRole("option");
    expect(initialOptions.length).toBeGreaterThan(0);
    expect(initialOptions.length).toBeLessThan(30);
    expect(initialOptions[0]).toHaveAttribute("aria-setsize", "180");
    expect(initialOptions[0]).toHaveAttribute("aria-posinset", "1");

    // Load remaining pages sequentially until all 180 entries are fetched.
    await user.click(loadMoreBtn);
    await user.click(await screen.findByRole("button", { name: /Load more \(100 \/ 180\)/i }));
    await user.click(await screen.findByRole("button", { name: /Load more \(150 \/ 180\)/i }));

    expect(await screen.findByText("Showing all 180 items")).toBeInTheDocument();
    expect(seenOffsets).toEqual([0, 50, 100, 150]);

    // Even with all 180 items loaded, the virtualized listbox keeps DOM row count bounded.
    const loadedOptions = screen.getAllByRole("option");
    expect(loadedOptions.length).toBeLessThan(30);

    // Hide palette with autoClearSearch=immediately resets back to All tab and drops extra pages.
    const hiddenHandler = listenHandlers.get("palex://palette-hidden");
    expect(hiddenHandler).toBeDefined();
    act(() => {
      hiddenHandler?.({ payload: null });
    });
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /^All$/i })).toHaveAttribute("aria-selected", "true");
    });
  });

  it("invokes set_auto_replace_paused from TrayPopup and allows resuming from Settings", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/?view=tray&locale=en");

    let pausedState = false;
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings({
          syncEnabled: true,
          autoReplaceMode: "text_and_images",
        });
      }
      if (cmd === "get_sync_status") {
        return makeDefaultTauriSyncStatus({
          state: "connected",
          autoReplacePaused: pausedState,
        });
      }
      if (cmd === "set_auto_replace_paused") {
        pausedState = Boolean(args?.paused);
        return makeDefaultTauriSyncStatus({
          state: "connected",
          autoReplacePaused: pausedState,
        });
      }
      if (cmd === "search_palette") {
        return {
          items: [],
          totalCount: 0,
          indexedAppCount: 4,
          clipboardCount: 2,
          pinnedCount: 0,
          hasMore: false,
          commandCount: 0,
        };
      }
      return undefined;
    });

    const { unmount } = render(<App initialView="tray" />);
    const toggle = await screen.findByRole("switch", {
      name: "Toggle seamless clipboard replacement",
    });
    expect(toggle).toHaveAttribute("aria-checked", "true");
    expect(screen.getByText("Active")).toBeInTheDocument();

    await user.click(toggle);
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("set_auto_replace_paused", { paused: true });
      expect(toggle).toHaveAttribute("aria-checked", "false");
      expect(screen.getByText("Paused")).toBeInTheDocument();
    });
    unmount();

    // Open Settings -> Sync and verify paused badge + Resume button unpauses via IPC.
    window.history.replaceState(null, "", "/?view=settings&section=sync&locale=en");
    render(<App initialView="settings" />);
    expect(await screen.findByText("Paused in tray")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("set_auto_replace_paused", { paused: false });
      expect(screen.queryByText("Paused in tray")).not.toBeInTheDocument();
    });
  });

  it("freezes hidden palette IPC/animations, uses disk thumbPath via asset protocol, and persists idleMemoryReclaim", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/");

    let currentSettings = makeDefaultTauriSettings({
      autoClearSearch: "immediately",
      idleMemoryReclaim: "after_15m",
    });
    let syncCalls = 0;
    let searchCalls = 0;

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") return currentSettings;
      if (cmd === "get_sync_status") {
        syncCalls += 1;
        return makeDefaultTauriSyncStatus({
          state: "connected",
          mode: "lan_p2p",
          connectedPeers: syncCalls >= 2 ? 2 : 1,
        });
      }
      if (cmd === "search_palette") {
        searchCalls += 1;
        return {
          items: [
            {
              id: "clip:img-disk-1",
              title: "Image 640x480",
              subtitle: "48 KB",
              category: "clipboard",
              score: 900,
              matchIndices: [],
              clip: {
                id: "img-disk-1",
                kind: "image",
                mime: "image/png",
                sha256: "b".repeat(64),
                byteSize: 49152,
                previewText: "Image 640x480",
                inlineText: null,
                thumbDataUrl: null,
                thumbPath: "/tmp/palex-thumbs/sample.webp",
                blobPath: "/tmp/palex-blobs/sample.png",
                imageWidth: 640,
                imageHeight: 480,
                originDeviceId: "mac-local",
                originPlatform: "macos",
                sourceApp: "Preview",
                createdAtMs: Date.now(),
                pinned: false,
                isTextComplete: true,
              },
            },
          ],
          totalCount: 1,
          indexedAppCount: 4,
          clipboardCount: 1,
          pinnedCount: 0,
          hasMore: false,
          commandCount: 10,
          queryId: Number(args?.queryId ?? 1),
          activeScope: null,
          pendingProviders: [],
        };
      }
      if (cmd === "update_settings") {
        currentSettings = {
          ...currentSettings,
          ...((args?.settings as Record<string, unknown>) ?? {}),
        };
        return currentSettings;
      }
      return undefined;
    });

    const { unmount } = render(<App />);
    await screen.findByText("Image 640x480");

    // Disk thumbPath resolves via Tauri asset protocol without inline Base64.
    const imgs = document.querySelectorAll("img");
    expect(imgs.length).toBeGreaterThanOrEqual(2);
    expect(imgs[0].getAttribute("src")).toBe("asset://localhost//tmp/palex-thumbs/sample.webp");

    const searchesBeforeHide = searchCalls;
    const syncsBeforeHide = syncCalls;

    const hiddenHandler = listenHandlers.get("palex://palette-hidden");
    const openedHandler = listenHandlers.get("palex://palette-opened");
    const clipHandler = listenHandlers.get("palex://clipboard-updated");
    expect(hiddenHandler).toBeDefined();
    expect(openedHandler).toBeDefined();
    expect(clipHandler).toBeDefined();

    // Hiding pauses animations via data-window-hidden and suppresses background search IPC.
    act(() => {
      hiddenHandler?.({ payload: null });
    });
    expect(document.documentElement.dataset.windowHidden).toBe("true");
    expect(screen.queryAllByRole("option")).toHaveLength(0);

    act(() => {
      clipHandler?.({ payload: null });
      clipHandler?.({ payload: null });
    });
    expect(searchCalls).toBe(searchesBeforeHide);

    // Reopening clears data-window-hidden and refreshes both search results and sync status.
    act(() => {
      openedHandler?.({
        payload: {
          shouldClear: false,
          refreshNeeded: true,
          syncRefreshNeeded: true,
        },
      });
    });
    expect(document.documentElement.dataset.windowHidden).toBeUndefined();
    await waitFor(() => {
      expect(searchCalls).toBeGreaterThan(searchesBeforeHide);
      expect(syncCalls).toBeGreaterThan(syncsBeforeHide);
    });
    await screen.findByText("Image 640x480");
    unmount();

    // Settings -> General exposes the Idle WebView Memory Reclamation control and persists changes.
    window.history.replaceState(null, "", "/?view=settings&section=general");
    render(<App initialView="settings" />);
    const reclaimGroup = await screen.findByRole("group", {
      name: "Idle WebView Memory Reclamation",
    });
    expect(within(reclaimGroup).getByRole("button", { name: "15m" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );

    await user.click(within(reclaimGroup).getByRole("button", { name: "5m" }));
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        "update_settings",
        expect.objectContaining({
          settings: expect.objectContaining({ idleMemoryReclaim: "after_5m" }),
        }),
      );
    });
    expect(within(reclaimGroup).getByRole("button", { name: "5m" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });
});
