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
    relayUrl: "",
    deviceId: "mac-a1b2c3d4",
    autoCopyRemoteText: false,
    hasSyncToken: false,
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
        return { state: "disabled", latestSeq: 0, latencyMs: null, pendingCount: 0, message: null };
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
        return { state: "disabled", latestSeq: 0, latencyMs: null, pendingCount: 0, message: null };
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

  it("wires live sync status events and Sync & Relay IPC commands in Tauri runtime", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);

    let savedHasToken = false;
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "get_settings") {
        return makeDefaultTauriSettings({
          relayUrl: "https://relay.example.com",
          hasSyncToken: savedHasToken,
        });
      }
      if (cmd === "get_sync_status") {
        return { state: "disabled", latestSeq: 0, latencyMs: null, pendingCount: 0, message: null };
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
        return args?.settings;
      }
      return undefined;
    });

    const { unmount } = render(<App />);

    const footerPill = await screen.findByRole("button", {
      name: "Open Sync & Relay settings",
    });
    expect(footerPill).toHaveTextContent("Local ready");

    // Simulate live palex://sync-status event from Rust backend.
    const syncHandler = listenHandlers.get("palex://sync-status");
    expect(syncHandler).toBeDefined();
    act(() => {
      const payload: SyncStatusDto = {
        state: "connected",
        latestSeq: 9,
        latencyMs: 7,
        pendingCount: 0,
        message: null,
      };
      syncHandler!({ payload });
    });
    expect(footerPill).toHaveTextContent("Synced");
    expect(footerPill).toHaveTextContent("7 ms");

    // Clicking footer pill asks Tauri to open Settings directly on section="sync".
    await user.click(footerPill);
    expect(invokeMock).toHaveBeenCalledWith("open_settings_window", { section: "sync" });
    unmount();

    // Open Settings directly on ?view=settings&section=sync and verify token + diagnostics IPC.
    window.history.replaceState(null, "", "/?view=settings&section=sync");
    render(<App />);
    expect(await screen.findByRole("heading", { name: "Sync & Relay" })).toBeInTheDocument();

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
  });
});
