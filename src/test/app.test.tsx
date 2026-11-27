import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "../App";
import zhCnMessages from "../locales/zh-CN.json";
import { mockBackend } from "../lib/mockBackend";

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

    expect(await screen.findByText("Saved in Keychain")).toBeInTheDocument();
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
    expect(await screen.findByText("Saved in Keychain")).toBeInTheDocument();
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
});
