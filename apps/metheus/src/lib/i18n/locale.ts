export const languageNames = {
  en: "English",
  "zh-Hans": "简体中文",
  "zh-Hant": "繁體中文",
  ja: "日本語",
} as const;

export type Locale = keyof typeof languageNames;
export type LanguagePreference = "system" | Locale;

export function isLanguagePreference(value: unknown): value is LanguagePreference {
  return value === "system" || (typeof value === "string" && Object.hasOwn(languageNames, value));
}

export function resolveSystemLanguage(preferredLanguages: readonly string[]): { locale: Locale; isFallback: boolean } {
  for (const tag of preferredLanguages) {
    let locale: Intl.Locale;
    try {
      locale = new Intl.Locale(tag);
    } catch {
      continue;
    }
    const { script } = locale.maximize();
    if (script === "Hant") return { locale: "zh-Hant", isFallback: false };
    if (script === "Hans") return { locale: "zh-Hans", isFallback: false };
    switch (locale.language) {
      case "zh":
      case "yue":
        return { locale: "zh-Hans", isFallback: false };
      case "ja":
      case "en":
        return { locale: locale.language, isFallback: false };
    }
  }
  return { locale: "en", isFallback: true };
}
