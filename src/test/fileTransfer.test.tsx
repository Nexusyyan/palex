import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import { App } from "../App";
import { mockBackend } from "../lib/mockBackend";

describe("Palex Quick File Transfer UI", () => {
  beforeEach(() => {
    window.localStorage.clear();
    mockBackend.reset({
      settings: {
        locale: "en",
        theme: "light",
        syncEnabled: true,
        syncMode: "lan_p2p",
      },
      lanSecret: "palex-lan-test-key-2026",
      syncStatus: {
        mode: "lan_p2p",
        state: "connected",
        latestSeq: 0,
        latencyMs: 2,
        pendingCount: 0,
        connectedPeers: 1,
        listenPort: 48787,
        peers: [
          {
            deviceId: "macbook-air-m3",
            platform: "macos",
            address: "192.168.1.18:48787",
            connected: true,
            latencyMs: 2,
            lastSeenMs: Date.now(),
            discoveredVia: "multicast",
          },
        ],
        message: null,
        autoReplacePaused: false,
      },
    });
  });

  it("opens Quick File Transfer panel on pending --send files, sends, and pulls remote transfers", async () => {
    mockBackend.queueMockSendFiles(["C:\\Users\\Demo\\Desktop\\spec-v2.pdf"]);

    render(<App initialView="palette" />);

    expect(await screen.findByText("Quick File Transfer")).toBeInTheDocument();
    expect(await screen.findByText("spec-v2.pdf")).toBeInTheDocument();
    expect(screen.getByText("Ready to send (1)")).toBeInTheDocument();

    // Send queued file to connected LAN peer.
    fireEvent.click(screen.getByRole("button", { name: "Send Now" }));
    expect(await screen.findByText("Started transferring 1 file(s)")).toBeInTheDocument();

    // Pull an existing available_to_pull transfer from history.
    expect(screen.getByText("design-assets-bundle.zip")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Pull" }));
    expect(
      await screen.findByText("Pulling file(s) into receive folder"),
    ).toBeInTheDocument();

    // Escape closes the transfer panel back to normal search view.
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByText("Ready to send (1)")).not.toBeInTheDocument();
    });
  });

  it("renders structured Clipboard FileRef preview with Pull vs Open/Reveal/Copy actions", async () => {
    const fileRefPayload = JSON.stringify({
      version: 1,
      transferId: "xfer-demo-pull-2",
      sourceMode: "clipboard_pull",
      totalBytes: 82_208_000,
      files: [
        {
          fileName: "design-assets-bundle.zip",
          byteSize: 82_208_000,
          sha256: "c19e4a77f20b889c45210a33f90b12e471a98c02b114d55e820f31a7c99d0012",
          mime: "application/zip",
          relayAvailable: false,
        },
      ],
    });
    mockBackend.reset({
      settings: { locale: "en", theme: "light", syncEnabled: true, syncMode: "lan_p2p" },
      lanSecret: "palex-lan-test-key-2026",
      clips: [
        {
          id: "clip-fileref-remote",
          kind: "file_ref",
          mime: "application/vnd.palex.file-ref+json",
          sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
          byteSize: 82_208_000,
          previewText: "design-assets-bundle.zip (78.4 MB)",
          inlineText: fileRefPayload,
          originDeviceId: "macbook-air-m3",
          originPlatform: "macos",
          sourceApp: "Finder",
          createdAtMs: Date.now() - 5000,
          pinned: false,
          localFilePaths: null,
        },
      ],
    });

    render(<App initialView="palette" />);

    fireEvent.click(screen.getByRole("tab", { name: /Clipboard/i }));
    expect(await screen.findByText("design-assets-bundle.zip")).toBeInTheDocument();
    expect(screen.getByText("Ready to Pull")).toBeInTheDocument();

    const pullBtn = screen.getByRole("button", { name: "Pull" });
    fireEvent.click(pullBtn);
    expect(
      await screen.findByText("Pulling file(s) into receive folder"),
    ).toBeInTheDocument();
  });

  it("renders Tray Popover quick file transfer controls and triggers send flow", async () => {
    render(<App initialView="tray" />);

    const sendBtn = await screen.findByRole("button", { name: "Send Files..." });
    expect(sendBtn).toBeInTheDocument();
    expect(screen.getByText("Palex-Wireframes-v2.pdf")).toBeInTheDocument();

    fireEvent.click(sendBtn);
    expect(await screen.findByText("Started transferring 1 file(s)")).toBeInTheDocument();
  });

  it("manages Quick File Transfer preferences cleanly in Settings -> Sync", async () => {
    render(<App initialView="settings" />);

    fireEvent.click(screen.getByRole("button", { name: "Cross-Device Sync" }));

    expect(await screen.findByText("Quick File Transfer")).toBeInTheDocument();
    expect(screen.queryByText(/ShellDex/i)).not.toBeInTheDocument();

    // Default modify_clipboard_on_receive MUST be unchecked (false).
    const modifyClipboardSwitch = screen.getByRole("switch", {
      name: "Copy Received Files to System Clipboard",
    });
    expect(modifyClipboardSwitch).toHaveAttribute("aria-checked", "false");

    // Toggle modify_clipboard_on_receive on and adjust small-file auto-pull threshold.
    fireEvent.click(modifyClipboardSwitch);
    await waitFor(() => {
      expect(modifyClipboardSwitch).toHaveAttribute("aria-checked", "true");
    });

    const manualOnlyBtn = screen.getByRole("button", { name: "Manual only" });
    fireEvent.click(manualOnlyBtn);
    await waitFor(() => {
      expect(manualOnlyBtn).toHaveAttribute("aria-pressed", "true");
    });
  });
});
