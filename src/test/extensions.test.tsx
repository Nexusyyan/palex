import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "../App";
import {
  formatFileSearchBadge,
  formatFileSearchBanner,
} from "../components/ExtensionsSettingsSection";
import { PaletteDetailPane } from "../components/PaletteDetailPane";
import { SegmentedControl } from "../components/SegmentedControl";
import { I18nProvider } from "../lib/i18n";
import zhCnMessages from "../locales/zh-CN.json";
import { mockBackend } from "../lib/mockBackend";
import type { DetailView } from "../types/ipc";

describe("Palex Extensible Providers & Detail Pane UI", () => {
  it("activates Scoped Trigger Pill for file search (f ), displays FileMeta detail, and exits on Backspace or close chip", async () => {
    const user = userEvent.setup();
    render(<App />);

    const input = await screen.findByRole("combobox");
    await user.type(input, "f report");

    const pill = await screen.findByTestId("palex-scope-pill");
    expect(pill).toHaveTextContent("Files");
    expect(input).toHaveValue("report");

    expect(await screen.findByText("quarterly-report-2026.pdf")).toBeInTheDocument();
    const detailPane = screen.getByLabelText("File Details");
    expect(within(detailPane).getByText("~/Documents/Finance/quarterly-report-2026.pdf")).toBeInTheDocument();
    expect(within(detailPane).getByRole("button", { name: "Reveal" })).toBeInTheDocument();

    // Shift+Enter triggers secondary Reveal action
    await user.keyboard("{Shift>}{Enter}{/Shift}");
    expect(
      await screen.findByText(/Revealed ~\/Documents\/Finance\/quarterly-report-2026\.pdf/i),
    ).toBeInTheDocument();

    // Clear query then press Backspace on empty input to exit scope cleanly
    await user.clear(input);
    expect(screen.getByTestId("palex-scope-pill")).toBeInTheDocument();
    await user.keyboard("{Backspace}");
    await waitFor(() => {
      expect(screen.queryByTestId("palex-scope-pill")).not.toBeInTheDocument();
    });

    // Re-enter scope and exit via close chip button
    await user.type(input, "ssh ");
    const sshPill = await screen.findByTestId("palex-scope-pill");
    expect(sshPill).toHaveTextContent("SSH");
    expect(await screen.findByText("dev-gateway")).toBeInTheDocument();
    await user.click(within(sshPill).getByRole("button", { name: "Exit scope" }));
    await waitFor(() => {
      expect(screen.queryByTestId("palex-scope-pill")).not.toBeInTheDocument();
    });
  });

  it("renders Smart Eval highlight cards for currency, ColorSwatch detail pane, Translation detail pane, Dev utils, and Quicklinks", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    render(<App />);
    const input = await screen.findByRole("combobox");

    // Currency conversion highlight card
    await user.type(input, "100 usd to cny");
    expect(await screen.findByText("724.50 CNY")).toBeInTheDocument();
    const currencyOption = screen.getAllByRole("option")[0];
    expect(currencyOption.className).toContain("palex-row--calc");
    await user.keyboard("{Enter}");
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("724.50");
    });

    // Color swatch detail pane with clickable HEX/RGB/HSL rows and SwatchIcon row tile
    await user.clear(input);
    await user.type(input, "#cf4529");
    const colorPane = await screen.findByLabelText("Color Swatch Preview");
    expect(within(colorPane).getByText("rgb(207, 69, 41)")).toBeInTheDocument();
    const colorRow = screen.getAllByRole("option")[0];
    const swatchIconWrap = colorRow.querySelector('[data-icon="swatch"]');
    expect(swatchIconWrap).not.toBeNull();
    expect(swatchIconWrap!.querySelectorAll("circle")).toHaveLength(3);
    await user.click(within(colorPane).getByRole("button", { name: /RGB/i }));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("rgb(207, 69, 41)");
    });

    // Translation scope + detail pane
    await user.clear(input);
    await user.type(input, "tr hello");
    const trPane = await screen.findByLabelText("Translation Preview");
    expect(within(trPane).getByText(/EN -> ZH-CN/i)).toBeInTheDocument();
    expect(within(trPane).getByText("MyMemory Free")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Exit scope" }));

    // Dev utils: jwt RichText detail pane & uuid highlight card
    await user.clear(input);
    await user.type(input, "jwt");
    const richPane = await screen.findByLabelText("Detail Preview");
    expect(within(richPane).getByText("JWT Inspector (Offline)")).toBeInTheDocument();

    await user.clear(input);
    await user.type(input, "uuid");
    expect(await screen.findByText(/UUID v4/i)).toBeInTheDocument();

    // Web Quicklinks: g tauri
    await user.clear(input);
    await user.type(input, "g tauri");
    expect(await screen.findByText('Search Google for "tauri"')).toBeInTheDocument();
  });

  it("streams Quick Shell output on submit and enforces inline 2-step confirmation for destructive commands", async () => {
    const user = userEvent.setup();
    render(<App />);
    const input = await screen.findByRole("combobox");

    // Non-destructive command streams live output on Enter (never runs while typing)
    await user.type(input, "> git status");
    expect(screen.queryByLabelText("Terminal Output")).not.toBeInTheDocument();
    await user.keyboard("{Enter}");

    const termPane = await screen.findByLabelText("Terminal Output");
    expect(within(termPane).getByText("$ git status")).toBeInTheDocument();
    await waitFor(() => {
      expect(within(termPane).getByText(/Exit 0/i)).toBeInTheDocument();
      expect(within(termPane).getByText(/CommandPalette\.tsx/i)).toBeInTheDocument();
    });

    // Destructive command triggers inline Warm Paper 2-step confirmation bar (never window.confirm)
    const confirmSpy = vi.spyOn(window, "confirm");
    await user.clear(input);
    await user.type(input, "rm -rf /tmp/demo");
    expect(await screen.findByText("Destructive")).toBeInTheDocument();

    await user.keyboard("{Enter}");
    const confirmBar = await screen.findByRole("alertdialog", {
      name: "Destructive action confirmation",
    });
    expect(confirmSpy).not.toHaveBeenCalled();
    expect(within(confirmBar).getByText("rm -rf /tmp/demo")).toBeInTheDocument();

    // Cancel dismisses without executing
    await user.click(within(confirmBar).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();

    // Re-trigger and confirm runs the command and streams output
    await user.keyboard("{Enter}");
    const confirmBarAgain = await screen.findByRole("alertdialog", {
      name: "Destructive action confirmation",
    });
    await user.click(within(confirmBarAgain).getByRole("button", { name: "Confirm Run" }));
    await waitFor(() => {
      expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
      expect(screen.getByLabelText("Terminal Output")).toBeInTheDocument();
    });
    confirmSpy.mockRestore();
  });

  it("ignores stale search-patch events and preserves selection stability on valid incremental patches", async () => {
    render(<App />);
    const listbox = await screen.findByRole("listbox");
    const initialOptions = await within(listbox).findAllByRole("option");
    expect(initialOptions.length).toBeGreaterThan(2);

    // Move selection to the second item
    const input = screen.getByRole("combobox");
    fireEvent.keyDown(input, { key: "ArrowDown" });
    const selectedBefore = screen
      .getAllByRole("option")
      .find((opt) => opt.getAttribute("aria-selected") === "true");
    expect(selectedBefore).toBeDefined();
    const selectedIdBefore = selectedBefore!.id;

    // Emit stale search-patch with wrong queryId (must be ignored)
    act(() => {
      mockBackend.emitSearchPatchForTest({
        queryId: 99999,
        providerId: "file_search",
        items: [
          {
            id: "stale:file-ghost",
            providerId: "file_search",
            title: "stale-ghost.txt",
            subtitle: "/tmp/stale-ghost.txt",
            category: "file",
            score: 99999,
            matchIndices: [],
          },
        ],
        done: true,
      });
    });
    expect(screen.queryByText("stale-ghost.txt")).not.toBeInTheDocument();

    // Emit valid search-patch for current queryId=1 with a top-scored async file item
    act(() => {
      mockBackend.emitSearchPatchForTest({
        queryId: 1,
        providerId: "file_search",
        items: [
          {
            id: "async:top-file",
            providerId: "file_search",
            title: "async-spotlight-hit.md",
            subtitle: "~/Notes/async-spotlight-hit.md",
            category: "file",
            score: 50000,
            matchIndices: [],
          },
        ],
        done: true,
      });
    });

    expect(await screen.findByText("async-spotlight-hit.md")).toBeInTheDocument();
    // Previously selected item remains selected even though a higher-scored item arrived above it
    const selectedAfter = screen
      .getAllByRole("option")
      .find((opt) => opt.getAttribute("aria-selected") === "true");
    expect(selectedAfter?.id).toBe(selectedIdBefore);
  });

  it("manages Settings -> Extensions cards: File Search test, Currency refresh, Translator Keychain secret, Quicklinks, and External Plugins", async () => {
    window.history.replaceState(null, "", "/?view=settings&section=extensions");
    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByRole("heading", { name: "Extensions" })).toBeInTheDocument();

    // 1. Test File Search backend
    await user.click(screen.getByRole("button", { name: "Test Backend" }));
    expect(await screen.findByText(/responded cleanly|Connected to Everything/i)).toBeInTheDocument();

    // 2. Refresh Currency Rates
    await user.click(screen.getByRole("button", { name: "Refresh Rates" }));
    expect(await screen.findByText(/open\.er-api\.com/i)).toBeInTheDocument();

    // 3. Switch Translator to OpenAI-Compatible and save/clear API key in Keychain
    await user.click(screen.getByRole("button", { name: "OpenAI-Compatible" }));
    const trKeyInput = await screen.findByLabelText("Translator API Key");
    await user.type(trKeyInput, "sk-palex-test-key-999");
    const trKeyForm = trKeyInput.closest("form")!;
    await user.click(within(trKeyForm).getByRole("button", { name: "Save Key" }));

    expect(await screen.findByText("Saved in Keychain")).toBeInTheDocument();
    expect(trKeyInput).toHaveValue("");
    const rawStored = window.localStorage.getItem("palex:settings:v1") ?? "";
    expect(rawStored).not.toContain("sk-palex-test-key-999");
    expect(rawStored).not.toContain("hasOpenaiKey");
    expect(rawStored).not.toContain("hasDeeplKey");

    await user.click(within(trKeyForm).getByRole("button", { name: "Clear Key" }));
    expect(await screen.findByText("Not configured")).toBeInTheDocument();

    // 4. Add & remove a Web Quicklink (with validation check)
    const kwInput = screen.getByPlaceholderText("Keyword");
    const titleInput = screen.getByPlaceholderText("Title");
    const urlInput = screen.getByPlaceholderText("https://example.com/search?q={query}");

    await user.type(kwInput, "rust");
    await user.type(titleInput, "Rust Docs");
    await user.type(urlInput, "https://doc.rust-lang.org/std/");
    await user.click(screen.getByRole("button", { name: "Add" }));
    expect(await screen.findByText(/must start with http/i)).toBeInTheDocument();

    await user.clear(urlInput);
    fireEvent.change(urlInput, {
      target: { value: "https://doc.rust-lang.org/std/?search={query}" },
    });
    await user.click(screen.getByRole("button", { name: "Add" }));
    expect(await screen.findByText("Added quicklink rust")).toBeInTheDocument();
    expect(screen.getByText("Rust Docs")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Remove rust" }));
    expect(await screen.findByText("Removed quicklink rust")).toBeInTheDocument();

    // 5. External Plugins (Tier 2): declarative settingsSchema + toggle + Reload
    expect(await screen.findByText("Snippets Vault")).toBeInTheDocument();
    expect(screen.getByLabelText("Snippets Directory")).toBeInTheDocument();
    expect(screen.getByLabelText("Workspace Region")).toBeInTheDocument();

    await user.click(screen.getByRole("switch", { name: "Toggle Snippets Vault" }));
    await waitFor(() => {
      expect(screen.getByText("Disabled by user")).toBeInTheDocument();
    });

    await user.click(screen.getByRole("button", { name: "Reload Plugins" }));
    expect(await screen.findByText("Reloaded external plugins")).toBeInTheDocument();
  });

  it("renders zh-CN copy in Settings -> Extensions cleanly", async () => {
    window.history.replaceState(null, "", "/?view=settings&section=extensions");
    mockBackend.reset({ settings: { locale: "zh-CN", theme: "dark" } });

    render(<App />);
    expect(
      await screen.findByRole("heading", { name: zhCnMessages.settings.extensions }),
    ).toBeInTheDocument();
    expect(
      screen.getByText(zhCnMessages.settings.extensionsFields.fileSearchTitle),
    ).toBeInTheDocument();
    expect(
      screen.getByText(zhCnMessages.settings.extensionsFields.externalPluginsTitle),
    ).toBeInTheDocument();
  });

  it("keeps the Pinned tab badge stable while searching or scoped and trims redundant footer hints for secondary actions", async () => {
    const user = userEvent.setup();
    const { container } = render(<App />);

    await screen.findByRole("listbox");
    const pinnedTab = screen.getByRole("tab", { name: /Pinned/i });
    await waitFor(() => {
      expect(pinnedTab).toHaveTextContent("Pinned2");
    });

    const footer = container.querySelector(".palex-footer") as HTMLElement;
    expect(footer).not.toBeNull();
    expect(footer.querySelector(".palex-footer-counts")).not.toBeNull();

    // Scoped shell search keeps Pinned count at 2 and suppresses counts + Esc Dismiss while showing Shift+Enter secondary action
    const input = screen.getByRole("combobox");
    await user.type(input, "> git status");
    await screen.findByTestId("palex-scope-pill");

    await waitFor(() => {
      expect(pinnedTab).toHaveTextContent("Pinned2");
      expect(footer.querySelector(".palex-footer-counts")).toBeNull();
      expect(within(footer).getByText("Shift+Enter")).toBeInTheDocument();
      expect(within(footer).queryByText("Dismiss")).not.toBeInTheDocument();
      expect(within(footer).getByRole("button", { name: "Settings" })).toBeInTheDocument();
    });

    // Clearing scope restores counts and Esc Dismiss while preserving Pinned count
    await user.click(screen.getByRole("button", { name: "Clear search" }));
    await waitFor(() => {
      expect(pinnedTab).toHaveTextContent("Pinned2");
      expect(footer.querySelector(".palex-footer-counts")).not.toBeNull();
      expect(within(footer).getByText("Dismiss")).toBeInTheDocument();
    });

    // Switching to Apps tab keeps Pinned count stable instead of dropping to 0
    await user.click(screen.getByRole("tab", { name: /Apps/i }));
    await waitFor(() => {
      expect(pinnedTab).toHaveTextContent("Pinned2");
    });
  });

  it("measures active option bounds dynamically in SegmentedControl for variable-width labels", () => {
    const onChange = vi.fn();
    const { container, rerender } = render(
      <SegmentedControl
        ariaLabel="Translation Backend"
        value="openai_compatible"
        onChange={onChange}
        options={[
          { value: "free", label: "Free" },
          { value: "openai_compatible", label: "OpenAI-Compatible" },
          { value: "deepl", label: "DeepL" },
        ]}
      />,
    );

    const group = container.querySelector(".palex-segmented") as HTMLDivElement;
    const buttons = Array.from(
      container.querySelectorAll<HTMLButtonElement>(".palex-segmented-option"),
    );
    expect(buttons).toHaveLength(3);

    Object.defineProperty(group, "clientLeft", { configurable: true, value: 1 });
    vi.spyOn(group, "getBoundingClientRect").mockReturnValue({
      x: 20,
      y: 0,
      left: 20,
      top: 0,
      right: 348,
      bottom: 36,
      width: 328,
      height: 36,
      toJSON: () => ({}),
    });

    const mockRects = [
      { left: 24, width: 91 },
      { left: 115, width: 143 },
      { left: 258, width: 90 },
    ];
    buttons.forEach((btn, idx) => {
      vi.spyOn(btn, "getBoundingClientRect").mockReturnValue({
        x: mockRects[idx].left,
        y: 3,
        left: mockRects[idx].left,
        top: 3,
        right: mockRects[idx].left + mockRects[idx].width,
        bottom: 31,
        width: mockRects[idx].width,
        height: 28,
        toJSON: () => ({}),
      });
    });

    // Trigger measurement on resize and verify thumb matches middle 143px button
    act(() => {
      window.dispatchEvent(new Event("resize"));
    });

    const thumb = container.querySelector(".palex-segmented-thumb") as HTMLSpanElement;
    expect(thumb.style.width).toBe("143px");
    expect(thumb.style.transform).toBe("translateX(94px)");

    // Switching value to "deepl" re-measures to third button bounds
    rerender(
      <SegmentedControl
        ariaLabel="Translation Backend"
        value="deepl"
        onChange={onChange}
        options={[
          { value: "free", label: "Free" },
          { value: "openai_compatible", label: "OpenAI-Compatible" },
          { value: "deepl", label: "DeepL" },
        ]}
      />,
    );
    expect(thumb.style.width).toBe("90px");
    expect(thumb.style.transform).toBe("translateX(237px)");
  });

  it("renders neutral Ready pill before Quick Shell runs, sage Exit 0 on success, and rose Exit 1 on failure", () => {
    const noop = () => undefined;
    const renderTerminal = (detail: DetailView, locale: "en" | "zh-CN" = "en") =>
      render(
        <I18nProvider locale={locale}>
          <PaletteDetailPane
            item={null}
            overrideDetail={detail}
            onPinClip={noop}
            onCopyClip={noop}
            onDeleteClip={noop}
            onExecuteAction={noop}
            onCopyText={noop}
            onCancelTask={noop}
            onOpenInTerminal={noop}
          />
        </I18nProvider>,
      );

    // 1. Pre-execution state: !running && exitCode == null -> calm sand "Ready" pill (never rose "Exit 0")
    const readyView = renderTerminal({
      kind: "terminal_stream",
      taskId: null,
      command: "uname -a",
      cwd: null,
      stdout: "",
      stderr: "",
      running: false,
      exitCode: null,
      durationMs: null,
    });
    const readyBadge = readyView.getByText("Ready");
    expect(readyBadge).toHaveClass("palex-tag", "palex-tag--sand");
    expect(readyBadge).not.toHaveClass("palex-tag--rose");
    expect(readyView.queryByText(/Exit 0/i)).not.toBeInTheDocument();
    expect(readyView.getByText("Press Enter to run this command.")).toBeInTheDocument();
    readyView.unmount();

    // 1b. Pre-execution state localized in zh-CN
    const readyZhView = renderTerminal(
      {
        kind: "terminal_stream",
        taskId: null,
        command: "uname -a",
        cwd: null,
        stdout: "",
        stderr: "",
        running: false,
        exitCode: undefined,
        durationMs: null,
      },
      "zh-CN",
    );
    const readyZhBadge = readyZhView.getByText(zhCnMessages.palette.detail.ready);
    expect(readyZhBadge).toHaveClass("palex-tag", "palex-tag--sand");
    expect(readyZhView.queryByText(/0/)).not.toBeInTheDocument();
    readyZhView.unmount();

    // 2. Success state: !running && exitCode === 0 -> sage "Exit 0" pill
    const okView = renderTerminal({
      kind: "terminal_stream",
      taskId: "t-ok",
      command: "uname -a",
      cwd: "/Users/demo",
      stdout: "Darwin arm64\n",
      stderr: "",
      running: false,
      exitCode: 0,
      durationMs: 17,
    });
    const okBadge = okView.getByText("Exit 0");
    expect(okBadge).toHaveClass("palex-tag", "palex-tag--sage");
    expect(okBadge).not.toHaveClass("palex-tag--rose");
    expect(okView.getByText("17 ms")).toBeInTheDocument();
    okView.unmount();

    // 3. Failure state: !running && exitCode === 1 -> rose "Exit 1" pill
    const errView = renderTerminal({
      kind: "terminal_stream",
      taskId: "t-err",
      command: "false",
      cwd: null,
      stdout: "",
      stderr: "command failed\n",
      running: false,
      exitCode: 1,
      durationMs: 4,
    });
    const errBadge = errView.getByText("Exit 1");
    expect(errBadge).toHaveClass("palex-tag", "palex-tag--rose");
    expect(errBadge).not.toHaveClass("palex-tag--sage");
    errView.unmount();
  });

  it("deduplicates File Search Test Backend badge version and banner prefix cleanly", () => {
    const spotlight = {
      ok: true,
      backendName: "macOS Spotlight (mdfind)",
      version: "Spotlight",
      message: "macOS Spotlight (mdfind) ready (1 sample match(es))",
      latencyMs: 12,
    };
    expect(formatFileSearchBadge(spotlight)).toBe("macOS Spotlight (mdfind)");
    expect(formatFileSearchBanner(spotlight)).toBe(
      "macOS Spotlight (mdfind) ready (1 sample match(es))",
    );

    const everything = {
      ok: true,
      backendName: "Everything IPC",
      version: "v1.5 pipe",
      message: "Connected in 3 ms",
      latencyMs: 3,
    };
    expect(formatFileSearchBadge(everything)).toBe("Everything IPC (v1.5 pipe)");
    expect(formatFileSearchBanner(everything)).toBe("Everything IPC: Connected in 3 ms");
  });

  it("converts ISO and localized Chinese currency aliases (TRY / AUD), browses Commands tab shortcuts, and handles global Escape when input is blurred", async () => {
    const user = userEvent.setup();
    render(<App />);

    const input = await screen.findByRole("combobox");

    // 1. Standard TRY and Chinese currency aliases (`3600\u91CC\u62C9`, `100\u6FB3\u5E01`) convert cleanly to CNY.
    await user.type(input, "3600\u91CC\u62C9");
    expect(await screen.findByText(/CNY$/)).toBeInTheDocument();
    expect(screen.getByText(/3600 TRY -> CNY/)).toBeInTheDocument();

    await user.clear(input);
    await user.type(input, "100\u6FB3\u5E01");
    expect(await screen.findByText(/100 AUD -> CNY/)).toBeInTheDocument();

    // 2. Global Escape works even after blurring the search input onto document.body!
    input.blur();
    expect(document.activeElement).not.toBe(input);
    fireEvent.keyDown(document.body, { key: "Escape" });
    await waitFor(() => {
      expect(input).toHaveValue("");
    });

    // Blur again with empty query and press Escape -> dismisses palette cleanly.
    input.blur();
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(await screen.findByText("Palette dismissed (preview mode)")).toBeInTheDocument();

    // 3. Switch to Commands tab, filter shortcuts, inspect detail pane, and apply a shortcut.
    const commandsTab = screen.getByRole("tab", { name: /Commands/i });
    await user.click(commandsTab);
    const listbox = screen.getByRole("listbox");
    expect(await within(listbox).findByText("File Search")).toBeInTheDocument();
    expect(within(listbox).getByText("Snippets Vault")).toBeInTheDocument();

    await user.type(input, "tr");
    const detailPane = await screen.findByLabelText("Detail Preview");
    expect(await within(detailPane).findByText("Translator")).toBeInTheDocument();
    expect(within(listbox).getAllByRole("option")[0]).toHaveTextContent("Translator");
    expect(within(detailPane).getByRole("button", { name: "Use Command" })).toBeInTheDocument();

    await user.click(within(detailPane).getByRole("button", { name: "Use Command" }));
    const scopePill = await screen.findByTestId("palex-scope-pill");
    expect(scopePill).toHaveTextContent("Translate");
    expect(screen.getByRole("tab", { name: /^All$/i })).toHaveAttribute("aria-selected", "true");
  });
});
