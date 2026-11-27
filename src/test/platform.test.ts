import { describe, expect, it } from "vitest";
import { translate } from "../lib/i18n";
import {
  formatDisplayHotkey,
  formatPrimaryShortcut,
  getPrimaryModifierLabel,
  isMacPlatform,
} from "../lib/platform";

describe("platform shortcut helpers", () => {
  it("detects macOS, Windows, and Linux platforms accurately", () => {
    expect(
      isMacPlatform({
        platform: "MacIntel",
        userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
      }),
    ).toBe(true);
    expect(
      isMacPlatform({
        platform: "iPhone",
        userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)",
      }),
    ).toBe(true);
    expect(
      isMacPlatform({
        platform: "Win32",
        userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
      }),
    ).toBe(false);
    expect(
      isMacPlatform({
        platform: "Linux x86_64",
        userAgent: "Mozilla/5.0 (X11; Linux x86_64)",
      }),
    ).toBe(false);
  });

  it("falls back to userAgent when platform is empty and honors explicit non-Mac platform", () => {
    expect(
      isMacPlatform({
        platform: "",
        userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_4)",
      }),
    ).toBe(true);
    expect(
      isMacPlatform({
        platform: "",
        userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
      }),
    ).toBe(false);
    expect(
      isMacPlatform({
        platform: "Win32",
        userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_4)",
      }),
    ).toBe(false);
    expect(isMacPlatform({ platform: "", userAgent: "" })).toBe(false);
  });

  it("formats primary modifier labels and shortcuts for macOS vs Windows/Linux", () => {
    expect(getPrimaryModifierLabel(true)).toBe("Cmd");
    expect(getPrimaryModifierLabel(false)).toBe("Ctrl");

    expect(formatPrimaryShortcut("C", true)).toBe("Cmd+C");
    expect(formatPrimaryShortcut("P", true)).toBe("Cmd+P");
    expect(formatPrimaryShortcut("C", false)).toBe("Ctrl+C");
    expect(formatPrimaryShortcut("P", false)).toBe("Ctrl+P");
    expect(formatPrimaryShortcut("  K  ", false)).toBe("Ctrl+K");
    expect(formatPrimaryShortcut("", true)).toBe("Cmd");
  });

  it("formats Tauri hotkey strings cleanly across platforms", () => {
    expect(formatDisplayHotkey("CmdOrCtrl+Shift+Space", true)).toBe("Cmd+Shift+Space");
    expect(formatDisplayHotkey("CmdOrCtrl+Shift+Space", false)).toBe("Ctrl+Shift+Space");
    expect(formatDisplayHotkey("CommandOrControl+K", true)).toBe("Cmd+K");
    expect(formatDisplayHotkey("CommandOrControl+K", false)).toBe("Ctrl+K");
    expect(formatDisplayHotkey("Alt+Space", true)).toBe("Alt+Space");
    expect(formatDisplayHotkey("Alt+Space", false)).toBe("Alt+Space");
    expect(formatDisplayHotkey("Ctrl+Alt+V", false)).toBe("Ctrl+Alt+V");
    expect(formatDisplayHotkey("  ", false)).toBe("");
  });

  it("interpolates double-brace shortcut placeholders in EN and zh-CN locales", () => {
    expect(
      translate("en", "palette.emptyPinnedHint", { shortcut: "Ctrl+P" }),
    ).toBe("Press Ctrl+P or click Pin on any clipboard item to keep it handy.");
    expect(
      translate("en", "palette.emptyPinnedHint", { shortcut: "Cmd+P" }),
    ).toBe("Press Cmd+P or click Pin on any clipboard item to keep it handy.");
    expect(
      translate("zh-CN", "palette.emptyPinnedHint", { shortcut: "Ctrl+P" }),
    ).toContain("Ctrl+P");
    expect(
      translate("zh-CN", "palette.emptyPinnedHint", { shortcut: "Ctrl+P" }),
    ).not.toContain("{");
  });
});
