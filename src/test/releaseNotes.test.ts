import { describe, expect, it } from "vitest";
import { parseReleaseNotes } from "../lib/releaseNotes";

describe("palex parseReleaseNotes", () => {
  it("extracts categorized changelog and removes Downloads table", () => {
    const raw = [
      "### What's Changed",
      "",
      "#### Features",
      "- **transfer**: add cross-device streaming file transfer engine (`5514fa8`)",
      "",
      "#### Fixes",
      "- **clipboard**: add pixel-hash image EchoGuard (`117ec4a`)",
      "",
      "**Full Changelog**: https://github.com/Nexusyyan/palex/compare/v0.1.14...v0.1.15",
      "",
      "### Downloads",
      "",
      "| Package | Platform | Description | SHA-256 |",
      "| --- | --- | --- | --- |",
      "| `palex-v0.1.15-aarch64-macos.zip` | macOS | Signed app | `abcdef1234` |",
    ].join("\n");

    const parsed = parseReleaseNotes(raw);
    expect(parsed.blocks).toHaveLength(4);
    expect(parsed.blocks[0]).toEqual({ kind: "heading", text: "Features" });
    expect(parsed.blocks[2]).toEqual({ kind: "heading", text: "Fixes" });
  });

  it("drops legacy Downloads-only Markdown tables cleanly", () => {
    const raw = [
      "### Downloads",
      "| Package | SHA-256 |",
      "| --- | --- |",
      "| `palex.zip` | `1234` |",
    ].join("\n");

    expect(parseReleaseNotes(raw).blocks).toEqual([]);
  });
});
