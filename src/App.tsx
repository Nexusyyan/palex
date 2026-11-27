import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { CommandPalette } from "./components/CommandPalette";
import { CheckIcon } from "./components/Icons";
import { SettingsView } from "./components/SettingsView";
import { I18nProvider, translate } from "./lib/i18n";
import {
  closeCurrentWindow,
  getSettings,
  isTauriRuntime,
  openSettingsWindow,
  subscribeSettingsUpdated,
  updateSettings,
} from "./lib/ipc";
import { DEFAULT_DENYLIST_APPS, detectInitialLocale } from "./lib/mockBackend";
import {
  applyDocumentLocale,
  applyDocumentTheme,
  resolveTheme,
  subscribeSystemThemeChange,
} from "./lib/theme";
import type { AppSettings, LocaleCode, ResolvedTheme, ThemeMode } from "./types/ipc";

export type AppViewMode = "palette" | "settings";

function resolveInitialView(): AppViewMode {
  if (typeof window === "undefined") return "palette";
  const params = new URLSearchParams(window.location.search);
  const queryView = params.get("view");
  const hash = window.location.hash.replace(/^#\/?/, "").toLowerCase();
  if (queryView === "settings" || hash === "settings") {
    return "settings";
  }
  return "palette";
}

function resolveInitialThemeHint(): ThemeMode {
  if (typeof window !== "undefined") {
    const queryTheme = new URLSearchParams(window.location.search).get("theme");
    if (queryTheme === "light" || queryTheme === "dark" || queryTheme === "system") {
      return queryTheme;
    }
  }
  return "light";
}

function resolveInitialLocaleHint(): LocaleCode {
  if (typeof window !== "undefined") {
    const queryLocale = new URLSearchParams(window.location.search).get("locale");
    if (queryLocale === "en" || queryLocale === "zh-CN") {
      return queryLocale;
    }
  }
  return detectInitialLocale();
}

function createFallbackSettings(): AppSettings {
  return {
    theme: resolveInitialThemeHint(),
    locale: resolveInitialLocaleHint(),
    hotkey: "Alt+Space",
    maxClipboardItems: 500,
    clipboardRetentionDays: 30,
    denylistApps: [...DEFAULT_DENYLIST_APPS],
    launchAtLogin: false,
  };
}

export function App({ initialView }: { initialView?: AppViewMode }) {
  const [view, setView] = useState<AppViewMode>(
    () => initialView ?? resolveInitialView(),
  );
  const [settings, setSettings] = useState<AppSettings>(createFallbackSettings);
  const [resolvedTheme, setResolvedTheme] = useState<ResolvedTheme>(() =>
    resolveTheme(resolveInitialThemeHint()),
  );
  const [toast, setToast] = useState<string | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  const notify = useCallback((message: string) => {
    setToast(message);
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, 2400);
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    let active = true;
    void getSettings()
      .then((loaded) => {
        if (!active) return;
        setSettings(loaded);
      })
      .catch(() => {
        // Keep fallback settings if backend is unavailable.
      });

    let unlisten: (() => void) | null = null;
    void subscribeSettingsUpdated((next) => {
      if (active) {
        setSettings(next);
      }
    }).then((fn) => {
      if (active) {
        unlisten = fn;
      } else {
        fn();
      }
    });

    return () => {
      active = false;
      if (unlisten) unlisten();
    };
  }, []);

  useLayoutEffect(() => {
    const resolved = applyDocumentTheme(settings.theme);
    setResolvedTheme(resolved);
    if (settings.theme !== "system") return;
    return subscribeSystemThemeChange((nextResolved) => {
      applyDocumentTheme("system");
      setResolvedTheme(nextResolved);
    });
  }, [settings.theme]);

  useEffect(() => {
    applyDocumentLocale(settings.locale);
  }, [settings.locale]);

  useLayoutEffect(() => {
    if (typeof document !== "undefined") {
      const tauri = isTauriRuntime();
      document.documentElement.classList.toggle("palex-runtime-tauri", tauri);
      document.documentElement.dataset.runtime = tauri ? "tauri" : "web";
      document.documentElement.dataset.view = view;
    }
  }, [view]);

  const handleUpdateSettings = useCallback(
    async (next: AppSettings, toastMessage?: string) => {
      setSettings(next);
      const saved = await updateSettings({ settings: next });
      setSettings(saved);
      if (toastMessage) {
        notify(toastMessage);
      }
    },
    [notify],
  );

  const handleToggleTheme = useCallback(() => {
    const nextTheme: ResolvedTheme = resolvedTheme === "dark" ? "light" : "dark";
    const msg = translate(
      settings.locale,
      nextTheme === "dark" ? "toast.themeSwitchedDark" : "toast.themeSwitchedLight",
    );
    void handleUpdateSettings({ ...settings, theme: nextTheme }, msg);
  }, [handleUpdateSettings, resolvedTheme, settings]);

  const syncBrowserUrlView = useCallback((nextView: AppViewMode) => {
    if (typeof window === "undefined" || isTauriRuntime()) return;
    try {
      const url = new URL(window.location.href);
      if (nextView === "settings") {
        url.searchParams.set("view", "settings");
      } else {
        url.searchParams.delete("view");
      }
      window.history.replaceState(null, "", url.toString());
    } catch {
      // Ignore history restrictions in non-standard test origins.
    }
  }, []);

  const handleOpenSettings = useCallback(() => {
    if (isTauriRuntime()) {
      void openSettingsWindow();
    } else {
      setView("settings");
      syncBrowserUrlView("settings");
    }
  }, [syncBrowserUrlView]);

  const handleBackToPalette = useCallback(() => {
    if (isTauriRuntime()) {
      void closeCurrentWindow();
      return;
    }
    setView("palette");
    syncBrowserUrlView("palette");
  }, [syncBrowserUrlView]);

  return (
    <I18nProvider locale={settings.locale}>
      {view === "settings" ? (
        <SettingsView
          settings={settings}
          resolvedTheme={resolvedTheme}
          onUpdateSettings={handleUpdateSettings}
          onBackToPalette={handleBackToPalette}
          onNotify={notify}
        />
      ) : (
        <CommandPalette
          resolvedTheme={resolvedTheme}
          onToggleTheme={handleToggleTheme}
          onOpenSettings={handleOpenSettings}
          onNotify={notify}
        />
      )}

      {toast && (
        <div className="palex-toast" role="status" aria-live="polite">
          <CheckIcon size={15} />
          <span>{toast}</span>
        </div>
      )}
    </I18nProvider>
  );
}

export default App;
