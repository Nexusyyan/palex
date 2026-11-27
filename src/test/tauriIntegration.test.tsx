import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_DENYLIST_APPS } from "../lib/mockBackend";

const invokeMock = vi.fn();
const listenMock = vi.fn().mockResolvedValue(() => {});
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

describe("Tauri runtime integration", () => {
  afterEach(() => {
    setTauriRuntime(false);
    invokeMock.mockReset();
    listenMock.mockClear();
    closeWindowMock.mockClear();
  });

  it("closes the secondary Settings window on Escape and Close click in Tauri runtime", async () => {
    const user = userEvent.setup();
    setTauriRuntime(true);
    window.history.replaceState(null, "", "/?view=settings");

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "get_settings") {
        return {
          theme: "light",
          locale: "en",
          hotkey: "CmdOrCtrl+Shift+Space",
          maxClipboardItems: 500,
          clipboardRetentionDays: 30,
          denylistApps: [...DEFAULT_DENYLIST_APPS],
          launchAtLogin: true,
        };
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
        return {
          theme: "light",
          locale: "en",
          hotkey: "CmdOrCtrl+Shift+Space",
          maxClipboardItems: 500,
          clipboardRetentionDays: 30,
          denylistApps: [...DEFAULT_DENYLIST_APPS],
          launchAtLogin: true,
        };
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
});
