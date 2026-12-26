import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "../App";
import zhCnMessages from "../locales/zh-CN.json";
import { mockBackend } from "../lib/mockBackend";

function withMockedPlatform(
  platform: string,
  userAgent: string,
  run: () => Promise<void>,
): Promise<void> {
  const originalPlatform = Object.getOwnPropertyDescriptor(
    window.navigator,
    "platform",
  );
  const originalUserAgent = Object.getOwnPropertyDescriptor(
    window.navigator,
    "userAgent",
  );
  Object.defineProperty(window.navigator, "platform", {
    configurable: true,
    value: platform,
  });
  Object.defineProperty(window.navigator, "userAgent", {
    configurable: true,
    value: userAgent,
  });

  return run().finally(() => {
    if (originalPlatform) {
      Object.defineProperty(window.navigator, "platform", originalPlatform);
    } else {
      Reflect.deleteProperty(window.navigator, "platform");
    }
    if (originalUserAgent) {
      Object.defineProperty(window.navigator, "userAgent", originalUserAgent);
    } else {
      Reflect.deleteProperty(window.navigator, "userAgent");
    }
  });
}

describe("Palex Phase 1 UI", () => {
  it("supports keyboard navigation and renders clipboard preview for selected clips", async () => {
    const user = userEvent.setup();
    render(<App />);

    const listbox = await screen.findByRole("listbox");
    const options = await within(listbox).findAllByRole("option");
    expect(options.length).toBeGreaterThan(2);
    expect(options[0]).toHaveAttribute("aria-selected", "true");

    // First item is a pinned clipboard entry, so preview pane is visible
    expect(screen.getByLabelText("Clipboard Preview")).toBeInTheDocument();

    const searchInput = screen.getByRole("combobox");
    await user.type(searchInput, "{ArrowDown}");
    expect(options[1]).toHaveAttribute("aria-selected", "true");

    await user.type(searchInput, "{ArrowUp}");
    expect(options[0]).toHaveAttribute("aria-selected", "true");
  });

  it("filters results accurately across All, Apps, Clipboard, and Pinned tabs", async () => {
    const user = userEvent.setup();
    render(<App />);

    await screen.findByRole("listbox");

    await user.click(screen.getByRole("tab", { name: /Apps/i }));
    await waitFor(() => {
      expect(screen.getByText("Visual Studio Code")).toBeInTheDocument();
      expect(screen.queryByLabelText("Clipboard Preview")).not.toBeInTheDocument();
    });

    await user.click(screen.getByRole("tab", { name: /Pinned/i }));
    await waitFor(() => {
      const options = screen.getAllByRole("option");
      expect(options).toHaveLength(2);
    });

    await user.click(screen.getByRole("tab", { name: /Clipboard/i }));
    await waitFor(() => {
      const options = screen.getAllByRole("option");
      expect(options).toHaveLength(6);
    });
  });

  it("pins, unpins, and deletes clipboard items with immediate state updates", async () => {
    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole("tab", { name: /Clipboard/i }));
    await waitFor(() => {
      expect(screen.getAllByRole("option")).toHaveLength(6);
    });

    // Unpin the currently selected pinned clip via preview pane button
    const preview = screen.getByLabelText("Clipboard Preview");
    await user.click(within(preview).getByRole("button", { name: "Unpin" }));
    expect(await screen.findByText("Unpinned clip")).toBeInTheDocument();

    // Check Pinned tab now has 1 pinned item instead of 2
    await user.click(screen.getByRole("tab", { name: /Pinned/i }));
    await waitFor(() => {
      expect(screen.getAllByRole("option")).toHaveLength(1);
    });

    // Delete the remaining pinned item to exercise the explicit empty pinned state
    const pinnedPreview = screen.getByLabelText("Clipboard Preview");
    await user.click(within(pinnedPreview).getByRole("button", { name: "Delete" }));
    expect(await screen.findByText("Removed clipboard item")).toBeInTheDocument();
    expect(await screen.findByText("No pinned clips yet")).toBeInTheDocument();
  });

  it("evaluates inline calculator expressions and copies the result on Enter", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    render(<App />);
    const input = await screen.findByRole("combobox");
    await user.type(input, "48 * 12");

    expect(await screen.findByText("576")).toBeInTheDocument();
    expect(
      screen.getByText("48 * 12 = 576 - Press Enter to copy value"),
    ).toBeInTheDocument();
    await user.keyboard("{Enter}");

    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("576");
      expect(screen.getByText("Copied 576")).toBeInTheDocument();
    });
  });

  it("renders explicit empty state when search has no matches", async () => {
    const user = userEvent.setup();
    render(<App />);

    const input = await screen.findByRole("combobox");
    await user.type(input, "zzzz-nonexistent-item-999");

    expect(await screen.findByText("No matching items")).toBeInTheDocument();
  });

  it("switches theme between Light and Dark and updates document root attribute", async () => {
    const user = userEvent.setup();
    render(<App />);

    expect(document.documentElement.getAttribute("data-theme")).toBe("light");

    const toggleBtn = await screen.findByRole("button", { name: "Switch theme" });
    await user.click(toggleBtn);

    await waitFor(() => {
      expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
      expect(document.documentElement.classList.contains("dark")).toBe(true);
    });

    await user.click(toggleBtn);
    await waitFor(() => {
      expect(document.documentElement.getAttribute("data-theme")).toBe("light");
      expect(document.documentElement.classList.contains("dark")).toBe(false);
    });
  });

  it("opens Settings, switches locale EN <-> zh-CN, and manages Privacy Denylist", async () => {
    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole("button", { name: "Settings" }));
    expect(await screen.findByRole("heading", { name: "General" })).toBeInTheDocument();

    // Navigate to Privacy and add/remove/restore denylist entries
    await user.click(screen.getByRole("button", { name: "Privacy" }));
    expect(screen.getByText("1Password")).toBeInTheDocument();

    const denylistInput = screen.getByPlaceholderText(/Add application name/i);
    await user.type(denylistInput, "Proton Pass");
    await user.click(screen.getByRole("button", { name: "Add App" }));
    expect(await screen.findByText("Proton Pass")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Remove Bitwarden" }));
    await waitFor(() => {
      expect(screen.queryByText("Bitwarden")).not.toBeInTheDocument();
    });

    await user.click(screen.getByRole("button", { name: "Restore Defaults" }));
    expect(await screen.findByText("Bitwarden")).toBeInTheDocument();
    expect(screen.getByText("com.1password")).toBeInTheDocument();
    expect(screen.getByText("LastPass")).toBeInTheDocument();
    expect(screen.getByText("Dashlane")).toBeInTheDocument();
    expect(screen.getByText("Secrets")).toBeInTheDocument();

    // Navigate to Appearance and switch locale to zh-CN
    await user.click(screen.getByRole("button", { name: "Appearance" }));
    const zhLabel = zhCnMessages.settings.languageChinese;
    await user.click(screen.getByRole("button", { name: zhLabel }));

    await waitFor(() => {
      expect(document.documentElement.lang).toBe("zh-CN");
      expect(
        screen.getByRole("heading", { name: zhCnMessages.settings.appearance }),
      ).toBeInTheDocument();
    });

    // Switch back to palette and confirm Chinese copy propagates
    await user.click(
      screen.getByRole("button", { name: zhCnMessages.settings.backToPalette }),
    );
    expect(
      await screen.findByPlaceholderText(zhCnMessages.palette.searchPlaceholder),
    ).toBeInTheDocument();
  });

  it("loads directly into Settings when URL query specifies ?view=settings", async () => {
    window.history.replaceState(null, "", "/?view=settings");
    mockBackend.reset({ settings: { theme: "dark", locale: "en" } });

    render(<App />);

    expect(await screen.findByRole("heading", { name: "General" })).toBeInTheDocument();
    await waitFor(() => {
      expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
    });
  });

  it("opens Cross-Device Sync from footer pill, manages Keychain token, tests connection, and updates footer states", async () => {
    const user = userEvent.setup();
    render(<App />);

    // Clicking the live footer status pill jumps directly to Settings -> Cross-Device Sync.
    const statusPill = await screen.findByRole("button", {
      name: "Open Cross-Device Sync settings",
    });
    expect(statusPill).toHaveTextContent("Local ready");
    await user.click(statusPill);

    expect(await screen.findByRole("heading", { name: "Cross-Device Sync" })).toBeInTheDocument();
    expect(screen.getByText("Not configured")).toBeInTheDocument();

    // Enter relay URL and save Bearer token to Keychain (never persisted to localStorage).
    const relayInput = screen.getByLabelText("Relay Server URL");
    await user.type(relayInput, "https://relay.example.com");

    const tokenInput = screen.getByLabelText("Relay Bearer Token");
    await user.type(tokenInput, "palex-secret-token-xyz");
    await user.click(screen.getByRole("button", { name: "Save Token" }));

    expect(await screen.findByText("Saved securely")).toBeInTheDocument();
    expect(tokenInput).toHaveValue("");
    const rawStored = window.localStorage.getItem("palex:settings:v1") ?? "";
    expect(rawStored).not.toContain("palex-secret-token-xyz");
    expect(rawStored).not.toContain("hasSyncToken");
    expect(rawStored).not.toContain("hasLanSecret");

    // Test connection succeeds using saved Keychain token.
    await user.click(screen.getByRole("button", { name: "Test Connection" }));
    expect(
      await screen.findByText("Connected | v0.1.0 | 4 ms | 1 device(s)"),
    ).toBeInTheDocument();

    // Testing with an explicit bad token renders an inline unauthorized error.
    await user.type(tokenInput, "wrong-token");
    await user.click(screen.getByRole("button", { name: "Test Connection" }));
    expect(
      await screen.findByText(/unauthorized/i),
    ).toBeInTheDocument();
    await user.clear(tokenInput);

    // Enable cross-device sync and confirm live Synced state propagates to Palette footer.
    await user.click(screen.getByRole("switch", { name: "Enable Cross-Device Sync" }));
    await waitFor(() => {
      expect(screen.getAllByText("Synced").length).toBeGreaterThan(0);
    });

    await user.click(screen.getByRole("button", { name: "Back to Palette" }));
    const syncedPill = await screen.findByRole("button", {
      name: "Open Cross-Device Sync settings",
    });
    expect(syncedPill).toHaveTextContent("Relay");
    expect(syncedPill).toHaveTextContent("Synced");
    expect(syncedPill).toHaveTextContent("4 ms");

    // Live footer pill reacts to reconnecting and auth_error states cleanly.
    act(() => {
      mockBackend.setSyncStatusForTest({
        mode: "relay",
        state: "reconnecting",
        latestSeq: 12,
        latencyMs: null,
        pendingCount: 1,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: "network timeout",
      });
    });
    expect(syncedPill).toHaveTextContent("Reconnecting...");

    act(() => {
      mockBackend.setSyncStatusForTest({
        mode: "relay",
        state: "auth_error",
        latestSeq: 12,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: "unauthorized",
      });
    });
    expect(syncedPill).toHaveTextContent("Sync error");

    // Jump back to Cross-Device Sync and clear token cleanly.
    await user.click(syncedPill);
    await user.click(await screen.findByRole("button", { name: "Clear Token" }));
    expect(await screen.findByText("Not configured")).toBeInTheDocument();
  });

  it("switches freely between Private Relay and LAN P2P, manages pairing key, manual peers, and peer list", async () => {
    window.history.replaceState(null, "", "/?view=settings&section=sync");
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    render(<App />);
    expect(await screen.findByRole("heading", { name: "Cross-Device Sync" })).toBeInTheDocument();

    // Switch from Private Relay to LAN P2P immediately with toast feedback.
    const lanModeBtn = screen.getByRole("button", { name: "LAN P2P" });
    await user.click(lanModeBtn);
    expect(await screen.findByText("Switched to LAN P2P sync")).toBeInTheDocument();
    expect(lanModeBtn).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText("LAN P2P Sync Status")).toBeInTheDocument();
    expect(screen.getByText("Stopped")).toBeInTheDocument();

    // Generate strong pairing key, verify visible draft + one-click Copy, then Save to Keychain.
    await user.click(screen.getByRole("button", { name: "Generate Key" }));
    const secretInput = screen.getByLabelText("Pairing Key") as HTMLInputElement;
    expect(secretInput.type).toBe("text");
    expect(secretInput.value).toMatch(/^palex-[a-z2-9]{4}-[a-z2-9]{4}-[a-z2-9]{4}$/);
    const generatedKey = secretInput.value;

    await user.click(screen.getByRole("button", { name: "Copy" }));
    expect(writeText).toHaveBeenCalledWith(generatedKey);

    await user.click(screen.getByRole("button", { name: "Save Key" }));
    expect(await screen.findByText("Saved securely")).toBeInTheDocument();
    // Saved Keychain secret is cleared from input and never exposed or persisted in localStorage.
    expect(secretInput).toHaveValue("");
    expect(secretInput.type).toBe("password");
    const rawStored = window.localStorage.getItem("palex:settings:v1") ?? "";
    expect(rawStored).not.toContain(generatedKey);
    expect(rawStored).not.toContain("hasLanSecret");

    // Enable Cross-Device Sync -> LAN P2P connects to discovered peers and shows metrics.
    await user.click(screen.getByRole("switch", { name: "Enable Cross-Device Sync" }));
    expect(await screen.findByText("Listening :48787")).toBeInTheDocument();
    expect(screen.getByText("macbook-air-m3")).toBeInTheDocument();
    expect(screen.getByText("workstation-win")).toBeInTheDocument();
    expect(screen.getByText("192.168.1.42:48787")).toBeInTheDocument();

    // Update Listen Port and add/remove a manual static peer.
    const portInput = screen.getByLabelText("Listen Port");
    await user.clear(portInput);
    await user.type(portInput, "49100");
    const portRow = portInput.closest("form")!;
    await user.click(within(portRow).getByRole("button", { name: "Save" }));
    expect(await screen.findByText("Listening :49100")).toBeInTheDocument();

    const manualPeerInput = screen.getByLabelText("Manual Static Peers");
    await user.type(manualPeerInput, "invalid-peer");
    await user.click(screen.getByRole("button", { name: "Add" }));
    expect(await screen.findByText(/valid host:port/i)).toBeInTheDocument();

    await user.clear(manualPeerInput);
    await user.type(manualPeerInput, "192.168.1.25:48787");
    await user.click(screen.getByRole("button", { name: "Add" }));
    expect(await screen.findByText("Added manual peer 192.168.1.25:48787")).toBeInTheDocument();
    expect(screen.getAllByText("192.168.1.25:48787").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText("Manual")).toBeInTheDocument();

    // Remove the manual peer chip cleanly.
    await user.click(screen.getByRole("button", { name: "Remove 192.168.1.25:48787" }));
    expect(await screen.findByText("Removed manual peer 192.168.1.25:48787")).toBeInTheDocument();

    // Back to Palette shows LAN peer count in footer pill.
    await user.click(screen.getByRole("button", { name: "Back to Palette" }));
    const footerPill = await screen.findByRole("button", {
      name: "Open Cross-Device Sync settings",
    });
    expect(footerPill).toHaveTextContent("LAN");
    expect(footerPill).toHaveTextContent("2 peers");

    // Verify LAN Listening (0 peers) and singular 1 peer states in Palette footer.
    act(() => {
      mockBackend.setSyncStatusForTest({
        mode: "lan_p2p",
        state: "connecting",
        latestSeq: 0,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: 49100,
        peers: [],
        message: null,
      });
    });
    expect(footerPill).toHaveTextContent("Listening");

    act(() => {
      mockBackend.setSyncStatusForTest({
        mode: "lan_p2p",
        state: "connected",
        latestSeq: 0,
        latencyMs: 1,
        pendingCount: 0,
        connectedPeers: 1,
        listenPort: 49100,
        peers: [
          {
            deviceId: "macbook-air-m3",
            platform: "macos",
            address: "192.168.1.18:49100",
            connected: true,
            latencyMs: 1,
            lastSeenMs: Date.now(),
            discoveredVia: "multicast",
          },
        ],
        message: null,
      });
    });
    expect(footerPill).toHaveTextContent("1 peer");

    // Re-open Sync settings, disable auto-discovery to verify calm listening empty state, then clear key.
    await user.click(footerPill);
    await user.click(await screen.findByRole("switch", { name: "Auto-Discover LAN Peers" }));
    expect(
      await screen.findByText(/Listening on port 49100\.\.\. Open Palex on another device/i),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Clear Key" }));
    expect(await screen.findByText("Not configured")).toBeInTheDocument();

    // Switch back to Private Relay freely.
    await user.click(screen.getByRole("button", { name: "Private Relay" }));
    expect(await screen.findByText("Switched to Private Relay sync")).toBeInTheDocument();
    expect(screen.getByLabelText("Relay Server URL")).toBeInTheDocument();
  });

  it("renders complete zh-CN Dark LAN P2P copy in Sync settings and palette footer", async () => {
    window.history.replaceState(null, "", "/?view=settings&section=sync");
    mockBackend.reset({
      settings: {
        locale: "zh-CN",
        theme: "dark",
        syncMode: "lan_p2p",
        syncEnabled: true,
        lanPort: 48787,
        lanDiscoveryEnabled: true,
        lanPeers: ["192.168.1.25:48787"],
      },
      lanSecret: "palex-zh88-key9-demo",
      syncStatus: {
        mode: "lan_p2p",
        state: "connected",
        latestSeq: 0,
        latencyMs: 2,
        pendingCount: 0,
        connectedPeers: 2,
        listenPort: 48787,
        peers: [
          {
            deviceId: "macbook-air-m3",
            platform: "macos",
            address: "192.168.1.18:48787",
            connected: true,
            latencyMs: 1,
            lastSeenMs: Date.now(),
            discoveredVia: "multicast",
          },
          {
            deviceId: "workstation-win",
            platform: "windows",
            address: "192.168.1.42:48787",
            connected: true,
            latencyMs: 2,
            lastSeenMs: Date.now(),
            discoveredVia: "multicast",
          },
        ],
        message: null,
      },
    });

    const user = userEvent.setup();
    render(<App />);

    await waitFor(() => {
      expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
      expect(document.documentElement.lang).toBe("zh-CN");
    });

    expect(
      await screen.findByRole("heading", { name: zhCnMessages.settings.sync }),
    ).toBeInTheDocument();
    expect(
      screen.getByText(zhCnMessages.settings.syncFields.tokenSaved),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: zhCnMessages.settings.syncFields.lanSecretGenerateButton }),
    ).toBeInTheDocument();
    expect(screen.getByText("macbook-air-m3")).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: zhCnMessages.settings.backToPalette }),
    );
    const zhFooterPill = await screen.findByRole("button", {
      name: zhCnMessages.sync.openSettings,
    });
    expect(zhFooterPill).toHaveTextContent(
      zhCnMessages.sync.footerLanPeers.replace("{count}", "2"),
    );

    // Check zh-CN listening state in Palette footer.
    act(() => {
      mockBackend.setSyncStatusForTest({
        mode: "lan_p2p",
        state: "connecting",
        latestSeq: 0,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: 48787,
        peers: [],
        message: null,
      });
    });
    expect(zhFooterPill).toHaveTextContent(zhCnMessages.sync.footerLanListening);

    // Check zh-CN auth error state in Palette footer.
    act(() => {
      mockBackend.setSyncStatusForTest({
        mode: "lan_p2p",
        state: "auth_error",
        latestSeq: 0,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: 48787,
        peers: [],
        message: "auth failed",
      });
    });
    expect(zhFooterPill).toHaveTextContent(zhCnMessages.sync.footerAuthError);
  });

  it("adapts shortcut hints and handles Windows Ctrl+C, Ctrl+P, Ctrl+Backspace, Ctrl+Delete, and Ctrl+, cleanly", async () => {
    await withMockedPlatform(
      "Win32",
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
      async () => {
        const user = userEvent.setup();
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, "clipboard", {
          configurable: true,
          value: { writeText },
        });

        const { container } = render(<App />);

        await screen.findByRole("listbox");
        const footer = container.querySelector(".palex-footer");
        expect(footer).not.toBeNull();
        expect(within(footer as HTMLElement).getByText("Ctrl+C")).toBeInTheDocument();
        expect(within(footer as HTMLElement).getByText("Ctrl+P")).toBeInTheDocument();
        expect(within(footer as HTMLElement).queryByText("Cmd+C")).not.toBeInTheDocument();
        expect(within(footer as HTMLElement).queryByText("Cmd+P")).not.toBeInTheDocument();

        const searchInput = screen.getByRole("combobox") as HTMLInputElement;

        // Ctrl+C copies the selected clip when search input has no text selection.
        fireEvent.keyDown(searchInput, { key: "c", ctrlKey: true });
        await waitFor(() => {
          expect(writeText).toHaveBeenCalledTimes(1);
          expect(screen.getByText("Copied to clipboard")).toBeInTheDocument();
        });

        // Ctrl+C does NOT hijack native text copy when the user selects text inside the search input.
        await user.type(searchInput, "clip");
        searchInput.setSelectionRange(0, 4);
        writeText.mockClear();
        fireEvent.keyDown(searchInput, { key: "c", ctrlKey: true });
        expect(writeText).not.toHaveBeenCalled();

        await user.clear(searchInput);

        // Switch to Pinned tab (2 pinned clips initially).
        await user.click(screen.getByRole("tab", { name: /Pinned/i }));
        await waitFor(() => {
          expect(screen.getAllByRole("option")).toHaveLength(2);
        });

        // Ctrl+P unpins the first pinned clip.
        fireEvent.keyDown(searchInput, { key: "p", ctrlKey: true });
        expect(await screen.findByText("Unpinned clip")).toBeInTheDocument();
        await waitFor(() => {
          expect(screen.getAllByRole("option")).toHaveLength(1);
        });

        // Ctrl+Backspace deletes the remaining pinned clip, showing the Windows Ctrl+P empty hint.
        fireEvent.keyDown(searchInput, { key: "Backspace", ctrlKey: true });
        expect(await screen.findByText("Removed clipboard item")).toBeInTheDocument();
        expect(
          await screen.findByText(
            "Press Ctrl+P or click Pin on any clipboard item to keep it handy.",
          ),
        ).toBeInTheDocument();

        // Switch to Clipboard tab and verify Ctrl+Delete also deletes the selected clip.
        await user.click(screen.getByRole("tab", { name: /Clipboard/i }));
        await waitFor(() => {
          expect(screen.getAllByRole("option")).toHaveLength(5);
        });
        fireEvent.keyDown(searchInput, { key: "Delete", ctrlKey: true });
        await waitFor(() => {
          expect(screen.getAllByRole("option")).toHaveLength(4);
        });

        // Ctrl+, opens Settings -> General and formats CmdOrCtrl+Shift+Space as Ctrl+Shift+Space.
        fireEvent.keyDown(window, { key: ",", ctrlKey: true });
        expect(await screen.findByRole("heading", { name: "General" })).toBeInTheDocument();
        expect(screen.getByText("Ctrl+Shift+Space")).toBeInTheDocument();
      },
    );
  });

  it("renders macOS Cmd+C, Cmd+P, Cmd+P empty pinned hint, and Cmd+Shift+Space hotkey badge on MacIntel", async () => {
    await withMockedPlatform(
      "MacIntel",
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
      async () => {
        const user = userEvent.setup();
        const { container } = render(<App />);

        await screen.findByRole("listbox");
        const footer = container.querySelector(".palex-footer");
        expect(footer).not.toBeNull();
        expect(within(footer as HTMLElement).getByText("Cmd+C")).toBeInTheDocument();
        expect(within(footer as HTMLElement).getByText("Cmd+P")).toBeInTheDocument();
        expect(within(footer as HTMLElement).queryByText("Ctrl+C")).not.toBeInTheDocument();
        expect(within(footer as HTMLElement).queryByText("Ctrl+P")).not.toBeInTheDocument();

        const searchInput = screen.getByRole("combobox");
        await user.click(screen.getByRole("tab", { name: /Pinned/i }));
        await waitFor(() => {
          expect(screen.getAllByRole("option")).toHaveLength(2);
        });

        // Cmd+P unpins both pinned clips to verify macOS empty pinned hint.
        fireEvent.keyDown(searchInput, { key: "p", metaKey: true });
        await waitFor(() => {
          expect(screen.getAllByRole("option")).toHaveLength(1);
        });
        fireEvent.keyDown(searchInput, { key: "p", metaKey: true });
        expect(
          await screen.findByText(
            "Press Cmd+P or click Pin on any clipboard item to keep it handy.",
          ),
        ).toBeInTheDocument();

        // Cmd+, opens Settings -> General and formats CmdOrCtrl+Shift+Space as Cmd+Shift+Space.
        fireEvent.keyDown(window, { key: ",", metaKey: true });
        expect(await screen.findByRole("heading", { name: "General" })).toBeInTheDocument();
        expect(screen.getByText("Cmd+Shift+Space")).toBeInTheDocument();
      },
    );
  });

  it("runs Check for Updates from the command palette and supports in-app download progress in Settings", async () => {
    const user = userEvent.setup();
    render(<App />);

    const searchInput = await screen.findByRole("combobox");
    await user.type(searchInput, "updates");

    const checkOption = await screen.findByRole("option", { name: /Check for Updates/i });
    await user.click(checkOption);

    expect(await screen.findByRole("heading", { name: "General" })).toBeInTheDocument();
    expect(await screen.findByText("v0.1.2 available")).toBeInTheDocument();
    expect(screen.getByText("Palex v0.1.2")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Download & Restart" }));
    expect(await screen.findByText("Restarting...")).toBeInTheDocument();
  });

  it("configures seamless clipboard replacement mode, image size cap, reconnect catch-up, and paused resume CTA", async () => {
    window.history.replaceState(null, "", "/?view=settings&section=sync");
    mockBackend.reset({
      settings: {
        locale: "en",
        theme: "light",
        syncEnabled: true,
        autoReplaceMode: "text_and_images",
        autoReplaceMaxImageMb: 4,
        autoReplaceCatchup: false,
      },
      syncStatus: {
        mode: "relay",
        state: "connected",
        latestSeq: 20,
        latencyMs: 6,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: null,
        autoReplacePaused: true,
      },
    });

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText("Seamless Clipboard Replacement")).toBeInTheDocument();
    expect(screen.getByText("Paused in tray")).toBeInTheDocument();

    // Resume directly from Settings when paused in tray.
    await user.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => {
      expect(screen.queryByText("Paused in tray")).not.toBeInTheDocument();
    });

    // Change image auto-replace limit from 4 MB to 10 MB.
    await user.click(screen.getByRole("button", { name: "10 MB" }));
    await waitFor(() => {
      expect(mockBackend.getSettings().autoReplaceMaxImageMb).toBe(10);
    });

    // Toggle reconnect catch-up replace switch.
    const catchupSwitch = screen.getByRole("switch", {
      name: "Replace Latest Clip on Reconnect",
    });
    expect(catchupSwitch).toHaveAttribute("aria-checked", "false");
    await user.click(catchupSwitch);
    await waitFor(() => {
      expect(catchupSwitch).toHaveAttribute("aria-checked", "true");
      expect(mockBackend.getSettings().autoReplaceCatchup).toBe(true);
    });

    // Switching to Text Only hides the image size cap row but keeps reconnect catch-up.
    await user.click(screen.getByRole("button", { name: "Text Only" }));
    await waitFor(() => {
      expect(mockBackend.getSettings().autoReplaceMode).toBe("text_only");
      expect(mockBackend.getSettings().autoCopyRemoteText).toBe(true);
    });
    expect(screen.queryByText("Auto-Replace Image Size Limit")).not.toBeInTheDocument();
    expect(screen.getByText("Replace Latest Clip on Reconnect")).toBeInTheDocument();

    // Switching to History Only hides both dependent rows and sets legacy flag false.
    await user.click(screen.getByRole("button", { name: "History Only" }));
    await waitFor(() => {
      expect(mockBackend.getSettings().autoReplaceMode).toBe("off");
      expect(mockBackend.getSettings().autoCopyRemoteText).toBe(false);
    });
    expect(screen.queryByText("Replace Latest Clip on Reconnect")).not.toBeInTheDocument();
  });

  it("promotes launched apps to top under Frequent First and switches Home Screen Ordering in Settings", async () => {
    const user = userEvent.setup();
    render(<App />);

    // 1. Launch Visual Studio Code from Apps tab and verify it rises to slot #1 on All home screen.
    await user.click(await screen.findByRole("tab", { name: /Apps/i }));
    const vscodeOption = await screen.findByRole("option", { name: /Visual Studio Code/i });
    await user.click(vscodeOption);

    await user.click(screen.getByRole("tab", { name: /^All$/i }));
    await waitFor(() => {
      const options = screen.getAllByRole("option");
      expect(options[0]).toHaveTextContent("Visual Studio Code");
    });

    // 2. Open Settings -> General and switch Home Screen Ordering to Apps Only.
    await user.click(screen.getByRole("button", { name: "Settings" }));
    expect(await screen.findByText("Home Screen Ordering")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Apps Only" }));
    await waitFor(() => {
      expect(mockBackend.getSettings().homeScreenMode).toBe("apps_only");
    });

    await user.click(screen.getByRole("button", { name: /Back to Palette/i }));
    await waitFor(() => {
      const options = screen.getAllByRole("option");
      expect(options.length).toBeGreaterThan(0);
      expect(options[0]).toHaveTextContent("Visual Studio Code");
      expect(screen.queryByLabelText("Clipboard Preview")).not.toBeInTheDocument();
      expect(
        screen.queryByRole("button", { name: /multi-select/i }),
      ).not.toBeInTheDocument();
    });

    // 3. Switch to Clipboard First and confirm pinned clipboard returns to slot #1.
    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("button", { name: "Clipboard First" }));
    await waitFor(() => {
      expect(mockBackend.getSettings().homeScreenMode).toBe("clipboard_first");
    });

    await user.click(screen.getByRole("button", { name: /Back to Palette/i }));
    await waitFor(() => {
      expect(screen.getByLabelText("Clipboard Preview")).toBeInTheDocument();
    });
  });
});
