import { useEffect, useLayoutEffect, useState } from "react";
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

/** Syncs the desktop appearance preference from `appUiStore` onto `document.documentElement`. */
export function useSyncAppearance(): void {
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
}

export function useAppearance() {
  const mode = useAppUi(state => state.appearanceMode);
  return { mode, setMode: setAppearanceMode };
}
