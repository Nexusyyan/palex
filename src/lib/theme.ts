import type { LocaleCode, ResolvedTheme, ThemeMode } from "../types/ipc";

export function getSystemTheme(): ResolvedTheme {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return "light";
  }
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

export function resolveTheme(mode: ThemeMode): ResolvedTheme {
  if (mode === "system") {
    return getSystemTheme();
  }
  return mode;
}

let themeSwitchRaf1: number | null = null;
let themeSwitchRaf2: number | null = null;

export function applyDocumentTheme(mode: ThemeMode): ResolvedTheme {
  const resolved = resolveTheme(mode);
  if (typeof document !== "undefined") {
    const root = document.documentElement;
    const prev = root.getAttribute("data-theme");
    const changed = prev !== resolved;

    if (changed) {
      root.classList.add("palex-theme-switching");
    }

    root.setAttribute("data-theme", resolved);
    root.classList.toggle("dark", resolved === "dark");

    if (changed) {
      // Force synchronous style/layout flush so macOS WKWebView never freezes
      // CSS custom-property transitions at t=0 across Light/Dark swaps.
      void root.offsetHeight;
      if (typeof window !== "undefined" && typeof window.requestAnimationFrame === "function") {
        if (themeSwitchRaf1 !== null) {
          window.cancelAnimationFrame(themeSwitchRaf1);
          themeSwitchRaf1 = null;
        }
        if (themeSwitchRaf2 !== null) {
          window.cancelAnimationFrame(themeSwitchRaf2);
          themeSwitchRaf2 = null;
        }
        // Keep transitions disabled across one complete composited frame before re-enabling.
        themeSwitchRaf1 = window.requestAnimationFrame(() => {
          themeSwitchRaf1 = null;
          themeSwitchRaf2 = window.requestAnimationFrame(() => {
            themeSwitchRaf2 = null;
            root.classList.remove("palex-theme-switching");
          });
        });
      } else {
        root.classList.remove("palex-theme-switching");
      }
    }
  }
  return resolved;
}

export function applyDocumentLocale(locale: LocaleCode): void {
  if (typeof document !== "undefined") {
    document.documentElement.lang = locale;
  }
}

export function subscribeSystemThemeChange(
  onChange: (resolved: ResolvedTheme) => void,
): () => void {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {};
  }
  const mql = window.matchMedia("(prefers-color-scheme: dark)");
  const listener = (event: MediaQueryListEvent) => {
    onChange(event.matches ? "dark" : "light");
  };
  if (typeof mql.addEventListener === "function") {
    mql.addEventListener("change", listener);
    return () => mql.removeEventListener("change", listener);
  }
  return () => {};
}
