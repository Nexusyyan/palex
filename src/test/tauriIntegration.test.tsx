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
    maxClipboardItems: 500,
    clipboardRetentionDays: 30,
    denylistApps: [...DEFAULT_DENYLIST_APPS],
    launchAtLogin: true,
    syncEnabled: false,
    syncMode: "relay",
    relayUrl: "",
    deviceId: "mac-a1b2c3d4",
    autoCopyRemoteText: false,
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
    expect(await screen.findByText("Saved in Keychain")).toBeInTheDocument();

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
});
