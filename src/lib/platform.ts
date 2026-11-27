const MAC_PLATFORM_RE = /mac|iphone|ipad|ipod/i;
const MAC_USER_AGENT_RE = /mac os x|macintosh/i;

export function isMacPlatform(
  nav?: Pick<Navigator, "platform" | "userAgent">,
): boolean {
  const resolved =
    nav ?? (typeof navigator !== "undefined" ? navigator : undefined);
  if (!resolved) return false;

  const platform = (resolved.platform ?? "").trim();
  if (platform.length > 0) {
    return MAC_PLATFORM_RE.test(platform);
  }

  const userAgent = resolved.userAgent ?? "";
  return MAC_USER_AGENT_RE.test(userAgent);
}

export function getPrimaryModifierLabel(
  mac: boolean = isMacPlatform(),
): "Cmd" | "Ctrl" {
  return mac ? "Cmd" : "Ctrl";
}

export function formatPrimaryShortcut(
  key: string,
  mac: boolean = isMacPlatform(),
): string {
  const modifier = getPrimaryModifierLabel(mac);
  const trimmedKey = key.trim();
  return trimmedKey ? `${modifier}+${trimmedKey}` : modifier;
}

export function formatDisplayHotkey(
  hotkey: string,
  mac: boolean = isMacPlatform(),
): string {
  const trimmed = hotkey.trim();
  if (!trimmed) return "";

  return trimmed
    .split("+")
    .map((segment) => segment.trim())
    .filter((segment) => segment.length > 0)
    .map((segment) => {
      switch (segment.toLowerCase()) {
        case "cmdorctrl":
        case "commandorcontrol":
          return getPrimaryModifierLabel(mac);
        case "command":
        case "cmd":
          return "Cmd";
        case "control":
        case "ctrl":
          return "Ctrl";
        case "alt":
          return "Alt";
        case "shift":
          return "Shift";
        default:
          return segment;
      }
    })
    .join("+");
}
