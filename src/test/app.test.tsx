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

  it("opens Sync & Relay from footer pill, manages Keychain token, tests connection, and updates footer states", async () => {
    const user = userEvent.setup();
    render(<App />);

    // Clicking the live footer status pill jumps directly to Settings -> Sync & Relay.
    const statusPill = await screen.findByRole("button", {
      name: "Open Sync & Relay settings",
    });
    expect(statusPill).toHaveTextContent("Local ready");
    await user.click(statusPill);

    expect(await screen.findByRole("heading", { name: "Sync & Relay" })).toBeInTheDocument();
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
      name: "Open Sync & Relay settings",
    });
    expect(syncedPill).toHaveTextContent("Synced");
    expect(syncedPill).toHaveTextContent("4 ms");

    // Live footer pill reacts to reconnecting and auth_error states cleanly.
    act(() => {
      mockBackend.setSyncStatusForTest({
        state: "reconnecting",
        latestSeq: 12,
        latencyMs: null,
        pendingCount: 1,
        message: "network timeout",
      });
    });
    expect(syncedPill).toHaveTextContent("Reconnecting...");

    act(() => {
      mockBackend.setSyncStatusForTest({
        state: "auth_error",
        latestSeq: 12,
        latencyMs: null,
        pendingCount: 0,
        message: "unauthorized",
      });
    });
    expect(syncedPill).toHaveTextContent("Auth error");

    // Jump back to Sync & Relay and clear token cleanly.
    await user.click(syncedPill);
    await user.click(await screen.findByRole("button", { name: "Clear Token" }));
    expect(await screen.findByText("Not configured")).toBeInTheDocument();
  });

  it("renders complete zh-CN copy in Sync & Relay settings and palette footer", async () => {
    window.history.replaceState(null, "", "/?view=settings&section=sync");
    mockBackend.reset({
      settings: { locale: "zh-CN", theme: "light", syncEnabled: false },
      syncToken: "valid-zh-token",
    });

    const user = userEvent.setup();
    render(<App />);

    expect(
      await screen.findByRole("heading", { name: zhCnMessages.settings.sync }),
    ).toBeInTheDocument();
    expect(
      screen.getByText(zhCnMessages.settings.syncFields.tokenSaved),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: zhCnMessages.settings.syncFields.testButton }),
    ).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: zhCnMessages.settings.backToPalette }),
    );
    expect(
      await screen.findByText(zhCnMessages.palette.status.localReady),
    ).toBeInTheDocument();
  });
});
