import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { mockBackend } from "../lib/mockBackend";
import type { ClipboardEntryDto } from "../types/ipc";

const UTF8_ENCODER = new TextEncoder();
const MAX_INLINE_BYTES = 65_536;

function utf8Bytes(text: string): number {
  return UTF8_ENCODER.encode(text).byteLength;
}

function buildLargeMultiByteText(): { fullText: string; truncatedInline: string } {
  // Position a 4-byte UTF-8 emoji across the 64 KiB boundary followed by 3-byte CJK chars.
  const prefix = "x".repeat(MAX_INLINE_BYTES - 2);
  const tail = "\u{4e2d}\u{6587}-block-".repeat(600) + "EXACT-TAIL-SENTINEL-\u{1F389}";
  const fullText = prefix + "\u{1F680}" + tail;
  const truncatedInline = prefix;
  return { fullText, truncatedInline };
}

function makeTextClip(
  id: string,
  text: string,
  overrides: Partial<ClipboardEntryDto> = {},
): ClipboardEntryDto {
  return {
    id,
    kind: "text",
    mime: "text/plain",
    sha256: `sha-${id}`,
    byteSize: utf8Bytes(text),
    previewText: text.slice(0, 80),
    inlineText: text,
    originDeviceId: "win-studio",
    originPlatform: "windows",
    sourceApp: "Notes",
    createdAtMs: Date.now() - 60_000,
    pinned: false,
    ...overrides,
  };
}

describe("Feature 05: Multi-Select History Texts, Ordered Merge & Copy", () => {
  it("selects 3 text entries including >64 KiB multi-byte UTF-8, reorders, chooses separators, and matches preview & clipboard byte-for-byte", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    const textA = "Alpha segment \u{4e00}\u{53f7}";
    const { fullText: textB, truncatedInline: inlineB } = buildLargeMultiByteText();
    const textC = "Gamma line 1\nGamma line 2";

    expect(utf8Bytes(textB)).toBeGreaterThan(MAX_INLINE_BYTES);
    expect(utf8Bytes(inlineB)).toBeLessThan(utf8Bytes(textB));

    const now = Date.now();
    mockBackend.reset({
      clips: [
        makeTextClip("clip:a", textA, {
          previewText: "Alpha segment header",
          createdAtMs: now - 10_000,
        }),
        {
          id: "clip:img-skip",
          kind: "image",
          mime: "image/webp",
          sha256: "sha-img",
          byteSize: 4096,
          previewText: "Diagram Screenshot (640 x 400)",
          blobPath: "blobs/diagram.webp",
          originDeviceId: "win-studio",
          originPlatform: "windows",
          sourceApp: "Snipping Tool",
          createdAtMs: now - 20_000,
          pinned: false,
        },
        makeTextClip("clip:b-large", textB, {
          previewText: "Large UTF-8 document over 64 KiB",
          inlineText: inlineB,
          blobPath: "blobs/b-large.txt",
          createdAtMs: now - 30_000,
        }),
        makeTextClip("clip:c", textC, {
          previewText: "Gamma multiline note",
          createdAtMs: now - 40_000,
        }),
      ],
      fullTexts: {
        "clip:b-large": textB,
      },
    });

    render(<App />);
    await user.click(await screen.findByRole("tab", { name: /Clipboard/i }));

    await waitFor(() => {
      expect(screen.getByText("Alpha segment header")).toBeInTheDocument();
      expect(screen.getByText("Large UTF-8 document over 64 KiB")).toBeInTheDocument();
      expect(screen.getByText("Gamma multiline note")).toBeInTheDocument();
    });

    // 1. Select first text entry via keyboard (Shift+Space).
    fireEvent.keyDown(window, { key: " ", code: "Space", shiftKey: true });

    const mergePane = await screen.findByLabelText("Ordered Merge & Copy");
    expect(within(mergePane).getByText("1 selected")).toBeInTheDocument();

    // 2. Move down to image row and verify attempting to select non-text shows calm warning.
    fireEvent.keyDown(window, { key: "ArrowDown" });
    fireEvent.keyDown(window, { key: " ", code: "Space", shiftKey: true });
    expect(
      await screen.findByText("Only plain text clipboard entries can be merged"),
    ).toBeInTheDocument();
    expect(within(mergePane).getByText("1 selected")).toBeInTheDocument();

    // 3. Move down to >64 KiB text entry and select via keyboard Space (multi-select active).
    fireEvent.keyDown(window, { key: "ArrowDown" });
    fireEvent.keyDown(window, { key: " ", code: "Space" });
    await waitFor(() => {
      expect(within(mergePane).getByText("2 selected")).toBeInTheDocument();
    });

    // 4. Select third text entry via click on its row while in multi-select mode.
    await user.click(screen.getByText("Gamma multiline note"));
    await waitFor(() => {
      expect(within(mergePane).getByText("3 selected")).toBeInTheDocument();
    });

    // Verify order badges 1, 2, 3 appear on the selected rows and in the merge panel.
    expect(
      screen.getByRole("button", { name: "Selected #1 for merge: Alpha segment header" }),
    ).toHaveTextContent("1");
    expect(
      screen.getByRole("button", {
        name: "Selected #2 for merge: Large UTF-8 document over 64 KiB",
      }),
    ).toHaveTextContent("2");
    expect(
      screen.getByRole("button", { name: "Selected #3 for merge: Gamma multiline note" }),
    ).toHaveTextContent("3");

    // 5. Reorder selected items: move #3 (Gamma) up twice -> [Gamma, Alpha, Large B].
    await user.click(within(mergePane).getByRole("button", { name: "Move item 3 up" }));
    await user.click(within(mergePane).getByRole("button", { name: "Move item 2 up" }));

    await waitFor(() => {
      expect(
        screen.getByRole("button", { name: "Selected #1 for merge: Gamma multiline note" }),
      ).toHaveTextContent("1");
      expect(
        screen.getByRole("button", { name: "Selected #2 for merge: Alpha segment header" }),
      ).toHaveTextContent("2");
      expect(
        screen.getByRole("button", {
          name: "Selected #3 for merge: Large UTF-8 document over 64 KiB",
        }),
      ).toHaveTextContent("3");
    });

    // 6. Verify Blank line preset preview matches byte-for-byte.
    await user.click(within(mergePane).getByRole("button", { name: /Blank line/i }));
    const expectedBlankLine = `${textC}\n\n${textA}\n\n${textB}`;
    await waitFor(() => {
      expect(screen.getByTestId("palex-merge-preview").textContent).toBe(expectedBlankLine);
    });

    // 7. Verify Space preset preview matches byte-for-byte.
    await user.click(within(mergePane).getByRole("button", { name: /^Space$/i }));
    const expectedSpace = `${textC} ${textA} ${textB}`;
    await waitFor(() => {
      expect(screen.getByTestId("palex-merge-preview").textContent).toBe(expectedSpace);
    });

    // 8. Verify Custom delimiter preview and final clipboard write match byte-for-byte.
    await user.click(within(mergePane).getByRole("button", { name: /^Custom$/i }));
    const customInput = within(mergePane).getByLabelText("Custom delimiter");
    await user.clear(customInput);
    await user.type(customInput, " || ");

    const expectedCustom = `${textC} || ${textA} || ${textB}`;
    await waitFor(() => {
      expect(screen.getByTestId("palex-merge-preview").textContent).toBe(expectedCustom);
    });
    expect(writeText).not.toHaveBeenCalled();

    await user.click(within(mergePane).getByRole("button", { name: "Copy Merged" }));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledTimes(1);
      expect(writeText).toHaveBeenCalledWith(expectedCustom);
      expect(screen.getByText("Copied 3 merged text entries")).toBeInTheDocument();
    });
    expect(screen.queryByLabelText("Ordered Merge & Copy")).not.toBeInTheDocument();
  });

  it("preserves original clipboard untouched when cancelling via Escape or Cancel button", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    mockBackend.reset();
    render(<App />);
    await user.click(await screen.findByRole("tab", { name: /Clipboard/i }));

    // Enter multi-select via header toggle button, select two entries, then press Escape.
    await user.click(
      screen.getByRole("button", { name: "Toggle multi-select merge mode" }),
    );
    const mergePane = await screen.findByLabelText("Ordered Merge & Copy");
    await user.click(screen.getByText(/cargo clippy --workspace/i));
    await user.click(screen.getByText(/https:\/\/v2\.tauri\.app/i));

    await waitFor(() => {
      expect(within(mergePane).getByText("2 selected")).toBeInTheDocument();
    });

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByLabelText("Ordered Merge & Copy")).not.toBeInTheDocument();
    });
    expect(writeText).not.toHaveBeenCalled();

    // Re-enter multi-select, select two entries, change separator, then click Cancel button.
    await user.click(
      screen.getByRole("button", { name: "Toggle multi-select merge mode" }),
    );
    const mergePaneAgain = await screen.findByLabelText("Ordered Merge & Copy");
    await user.click(screen.getByText(/cargo clippy --workspace/i));
    await user.click(screen.getByText(/Warm Paper Studio accents/i));
    await user.click(within(mergePaneAgain).getByRole("button", { name: /Blank line/i }));

    await user.click(within(mergePaneAgain).getByRole("button", { name: "Cancel" }));
    await waitFor(() => {
      expect(screen.queryByLabelText("Ordered Merge & Copy")).not.toBeInTheDocument();
    });
    expect(writeText).not.toHaveBeenCalled();
  });

  it("displays an explicit alert and blocks silent copy when selecting a truncated legacy entry", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    const completeText = "Complete note text";
    const truncatedSnippet = "Legacy clipped body only first 64 KiB...";
    const now = Date.now();

    mockBackend.reset({
      clips: [
        makeTextClip("clip:complete", completeText, {
          previewText: "Complete note text",
          createdAtMs: now - 10_000,
        }),
        makeTextClip("clip:legacy-trunc", truncatedSnippet, {
          previewText: "Legacy truncated entry",
          inlineText: truncatedSnippet,
          byteSize: 92_160,
          blobPath: null,
          createdAtMs: now - 20_000,
        }),
      ],
    });

    render(<App />);
    await user.click(await screen.findByRole("tab", { name: /Clipboard/i }));

    // Incomplete badge appears directly on the truncated legacy row.
    expect(await screen.findByText("Incomplete")).toBeInTheDocument();

    // Enter multi-select and pick both the complete clip and the truncated legacy clip.
    await user.click(
      screen.getByRole("button", { name: "Toggle multi-select merge mode" }),
    );
    await user.click(screen.getByText("Complete note text"));
    await user.click(screen.getByText("Legacy truncated entry"));

    const mergePane = await screen.findByLabelText("Ordered Merge & Copy");
    const alert = await within(mergePane).findByRole("alert");
    expect(alert).toHaveTextContent("Cannot merge incomplete or restricted entries");
    expect(alert).toHaveTextContent(/truncated/i);

    const copyBtn = within(mergePane).getByRole("button", { name: "Copy Merged" });
    expect(copyBtn).toBeDisabled();

    // Pressing Enter while blocked must NOT write truncated text to clipboard.
    fireEvent.keyDown(window, { key: "Enter" });
    expect(writeText).not.toHaveBeenCalled();

    // Removing the incomplete item clears the alert and restores safe copy.
    await user.click(within(mergePane).getByRole("button", { name: "Remove item 2 from merge" }));
    await waitFor(() => {
      expect(within(mergePane).queryByRole("alert")).not.toBeInTheDocument();
      expect(copyBtn).not.toBeDisabled();
    });

    await user.click(copyBtn);
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledTimes(1);
      expect(writeText).toHaveBeenCalledWith(completeText);
    });
  });
});
