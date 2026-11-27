import { createContext, useContext, useMemo, type ReactNode } from "react";
import enMessages from "../locales/en.json";
import zhCnMessages from "../locales/zh-CN.json";
import type { LocaleCode } from "../types/ipc";

type MessageTree = Record<string, unknown>;

const LOCALES: Record<LocaleCode, MessageTree> = {
  en: enMessages as MessageTree,
  "zh-CN": zhCnMessages as MessageTree,
};

export const NATIVE_LOCALE_LABELS: Record<LocaleCode, string> = {
  en: enMessages.settings.languageEnglish,
  "zh-CN": zhCnMessages.settings.languageChinese,
};

function resolvePath(tree: MessageTree, key: string): string | null {
  const segments = key.split(".");
  let current: unknown = tree;
  for (const segment of segments) {
    if (current && typeof current === "object" && segment in current) {
      current = (current as Record<string, unknown>)[segment];
    } else {
      return null;
    }
  }
  return typeof current === "string" ? current : null;
}

export function translate(
  locale: LocaleCode,
  key: string,
  vars?: Record<string, string | number>,
): string {
  const primary = resolvePath(LOCALES[locale], key);
  const template = primary ?? resolvePath(LOCALES.en, key) ?? key;
  if (!vars) return template;
  return template.replace(
    /\{\{(\w+)\}\}|\{(\w+)\}/g,
    (match, doubleName?: string, singleName?: string) => {
      const name = doubleName ?? singleName;
      if (!name) return match;
      const val = vars[name];
      return val === undefined ? match : String(val);
    },
  );
}

export interface I18nContextValue {
  locale: LocaleCode;
  t: (key: string, vars?: Record<string, string | number>) => string;
}

const I18nContext = createContext<I18nContextValue>({
  locale: "en",
  t: (key, vars) => translate("en", key, vars),
});

export function I18nProvider({
  locale,
  children,
}: {
  locale: LocaleCode;
  children: ReactNode;
}) {
  const value = useMemo<I18nContextValue>(
    () => ({
      locale,
      t: (key, vars) => translate(locale, key, vars),
    }),
    [locale],
  );
  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nContextValue {
  return useContext(I18nContext);
}
