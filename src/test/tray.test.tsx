import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { App } from "../App";
import { mockBackend } from "../lib/mockBackend";

describe("Custom Warm Paper Tray Popover", () => {
  beforeEach(() => {
    window.localStorage.clear();
    window.history.replaceState(null, "", "/?view=tray&theme=light&locale=en");
    mockBackend.reset({
      settings: {
        theme: "light",
        locale: "en",
        hotkey: "Alt+Space",
        syncEnabled: false,
        syncMode: "relay",
      },
    });
  });

  it("renders tray summary, sync controls, workspace stats, latest clip, and footer actions", async () => {
    render(<App initialView="tray" />);

    expect(await screen.findByLabelText("Palex system tray controls")).toBeInTheDocument();
    expect(await screen.findByText("8 apps")).toBeInTheDocument();
    expect(screen.getByText("6 clips")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Palette" })).toBeInTheDocument();
    expect(screen.getByRole("switch", { name: "Toggle Cross-Device Sync" })).toHaveAttribute(
      "aria-checked",
      "false",
    );
    expect(screen.getByText("Recent")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Settings\.\.\./i })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Extensions & Plugins/i })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Quit Palex" })).toBeInTheDocument();
  });

  it("toggles sync switch, switches sync mode, copies latest clip, and switches locale/theme", async () => {
    const user = userEvent.setup();
    render(<App initialView="tray" />);

    const syncSwitch = await screen.findByRole("switch", {
      name: "Toggle Cross-Device Sync",
    });
    await user.click(syncSwitch);
    await waitFor(() => {
      expect(syncSwitch).toHaveAttribute("aria-checked", "true");
    });

    await user.click(screen.getByRole("button", { name: "LAN P2P" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "LAN P2P" })).toHaveAttribute(
        "aria-pressed",
        "true",
      );
    });

    const latestClipBtn = screen.getByText("Recent").closest("button");
    expect(latestClipBtn).not.toBeNull();
    await user.click(latestClipBtn!);
    expect(await screen.findByText("Copied latest clip")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Dark" }));
    await waitFor(() => {
      expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
    });

    await user.click(screen.getByRole("button", { name: "Language" }));
    expect(await screen.findByText("\u8de8\u8bbe\u5907\u540c\u6b65")).toBeInTheDocument();
  });

  it("shows clickable auth error warning banner and opens Settings -> Extensions", async () => {
    const user = userEvent.setup();
    mockBackend.reset({
      settings: {
        theme: "light",
        locale: "en",
        syncEnabled: true,
        syncMode: "relay",
      },
      syncStatus: {
        mode: "relay",
        state: "auth_error",
        latestSeq: 0,
        latencyMs: null,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: "Relay rejected Bearer token",
      },
    });

    render(<App initialView="tray" />);

    expect(
      await screen.findByText("Auth failed - open Sync settings"),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Extensions & Plugins/i }));
    expect(await screen.findByText("Native File Search")).toBeInTheDocument();
  });

  it("shows a compact update version pill on Settings row when an update is available", async () => {
    mockBackend.reset({
      settings: {
        theme: "light",
        locale: "en",
      },
      updateStatus: {
        phase: "available",
        currentVersion: "0.1.1",
        latestVersion: "0.1.2",
        releaseTag: "v0.1.2",
        releaseNotes: "- Auto-update support",
        releaseUrl: "https://github.com/Nexusyyan/palex/releases/tag/v0.1.2",
        publishedAt: "2026-11-29T09:00:00Z",
        assetName: "palex-v0.1.2-aarch64-macos.zip",
        assetSize: 4_920_000,
        downloadedBytes: 0,
        totalBytes: 4_920_000,
        canSelfInstall: true,
        checkedAtMs: Date.now(),
        message: null,
      },
    });

    render(<App initialView="tray" />);
    expect(await screen.findByText("v0.1.2")).toBeInTheDocument();
  });

  it("toggles runtime seamless auto-replace pause in tray when sync and auto-replace are active", async () => {
    const user = userEvent.setup();
    mockBackend.reset({
      settings: {
        theme: "light",
        locale: "en",
        syncEnabled: true,
        syncMode: "relay",
        autoReplaceMode: "text_and_images",
      },
      syncStatus: {
        mode: "relay",
        state: "connected",
        latestSeq: 12,
        latencyMs: 5,
        pendingCount: 0,
        connectedPeers: 0,
        listenPort: null,
        peers: [],
        message: null,
        autoReplacePaused: false,
      },
    });

    render(<App initialView="tray" />);

    const pauseSwitch = await screen.findByRole("switch", {
      name: "Toggle seamless clipboard replacement",
    });
    expect(pauseSwitch).toHaveAttribute("aria-checked", "true");
    expect(screen.getByText("Active")).toBeInTheDocument();

    await user.click(pauseSwitch);
    await waitFor(() => {
      expect(pauseSwitch).toHaveAttribute("aria-checked", "false");
      expect(screen.getByText("Paused")).toBeInTheDocument();
    });

    await user.click(pauseSwitch);
    await waitFor(() => {
      expect(pauseSwitch).toHaveAttribute("aria-checked", "true");
      expect(screen.getByText("Active")).toBeInTheDocument();
    });
  });

  it("hides seamless auto-replace toggle in tray when autoReplaceMode is off", async () => {
    mockBackend.reset({
      settings: {
        theme: "light",
        locale: "en",
        syncEnabled: true,
        syncMode: "relay",
        autoReplaceMode: "off",
      },
    });

    render(<App initialView="tray" />);
    expect(await screen.findByLabelText("Palex system tray controls")).toBeInTheDocument();
    expect(
      screen.queryByRole("switch", { name: "Toggle seamless clipboard replacement" }),
    ).not.toBeInTheDocument();
  });
});
