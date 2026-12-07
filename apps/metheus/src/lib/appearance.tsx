import { createContext, useContext, useEffect, useLayoutEffect, useMemo, useState, type ReactNode } from "react";
import { restoreAppearancePreference, setAppearanceMode, useAppUi, type ColorMode } from "./appUiStore.ts";

export { isColorMode, type ColorMode } from "./appUiStore.ts";
export type ResolvedColorMode = "light" | "dark";

export function resolveColorMode(mode: ColorMode, prefersDark: boolean): ResolvedColorMode {
  return mode === "system" ? (prefersDark ? "dark" : "light") : mode;
}

function readSystemDark(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function"
    ? window.matchMedia("(prefers-color-scheme: dark)").matches
    : false;
}

export interface AppearanceContextValue {
  mode: ColorMode;
  setMode: (mode: ColorMode) => void;
}

const AppearanceContext = createContext<AppearanceContextValue | null>(null);

export function AppearanceProvider({ children }: { children: ReactNode }) {
  const mode = useAppUi(state => state.appearanceMode);
  const [systemDark, setSystemDark] = useState<boolean>(readSystemDark);

  useLayoutEffect(restoreAppearancePreference, []);
  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const sync = () => setSystemDark(media.matches);
    sync();
    media.addEventListener("change", sync);
    return () => media.removeEventListener("change", sync);
  }, []);

  const resolvedMode = resolveColorMode(mode, systemDark);

  useEffect(() => {
    const root = document.documentElement;
    root.classList.toggle("dark", resolvedMode === "dark");
    root.style.colorScheme = resolvedMode;
  }, [resolvedMode]);

  const value = useMemo(() => ({ mode, setMode: setAppearanceMode }), [mode]);

  return <AppearanceContext.Provider value={value}>{children}</AppearanceContext.Provider>;
}

export function useAppearance(): AppearanceContextValue {
  const value = useContext(AppearanceContext);
  if (!value) throw new Error("useAppearance must be used inside AppearanceProvider.");
  return value;
}
