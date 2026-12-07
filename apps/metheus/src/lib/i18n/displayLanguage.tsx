import { createContext, useCallback, useContext, useLayoutEffect, useMemo, useState, type ReactNode } from "react";
import { isLanguagePreference, resolveSystemLanguage, type LanguagePreference, type Locale } from "./locale.ts";

const storageKey = "metheus.displayLanguage";

function readStoredPreference(): LanguagePreference {
  try {
    const value = localStorage.getItem(storageKey);
    return isLanguagePreference(value) ? value : "system";
  } catch {
    return "system";
  }
}

interface DisplayLanguageContextValue {
  locale: Locale;
  preference: LanguagePreference;
  systemFallsBackToEnglish: boolean;
  setPreference: (preference: LanguagePreference) => void;
}

const DisplayLanguageContext = createContext<DisplayLanguageContextValue | null>(null);

export function DisplayLanguageProvider({ children, preferredLanguages }: {
  children: ReactNode;
  preferredLanguages: readonly string[];
}) {
  const [preference, setPreferenceState] = useState(readStoredPreference);
  const systemLanguage = useMemo(() => resolveSystemLanguage(preferredLanguages), [preferredLanguages]);
  const locale = preference === "system" ? systemLanguage.locale : preference;

  useLayoutEffect(() => { document.documentElement.lang = locale; }, [locale]);

  const setPreference = useCallback((next: LanguagePreference) => {
    setPreferenceState(next);
    try {
      localStorage.setItem(storageKey, next);
    } catch {
      // Preference still applies for the active session.
    }
  }, []);

  const value = useMemo(() => ({ locale, preference, systemFallsBackToEnglish: systemLanguage.isFallback, setPreference }),
    [locale, preference, systemLanguage.isFallback, setPreference]);
  return <DisplayLanguageContext.Provider value={value}>{children}</DisplayLanguageContext.Provider>;
}

export function useDisplayLanguage(): DisplayLanguageContextValue {
  const value = useContext(DisplayLanguageContext);
  if (!value) throw new Error("useDisplayLanguage must be used inside DisplayLanguageProvider.");
  return value;
}
