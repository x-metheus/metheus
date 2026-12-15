import { MotionConfig } from "motion/react";
import { createContext, useCallback, useContext, useLayoutEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import { useAppUi } from "./appUiStore.ts";
import { resolveMotion, type MotionLevel } from "./motion.ts";

const MotionContext = createContext<MotionLevel>("full");

export function useMotionLevel() {
  return useContext(MotionContext);
}

export function MotionProvider({ children }: { children: ReactNode }) {
  const setting = useAppUi(state => state.motion);
  const [media] = useState(() => window.matchMedia("(prefers-reduced-motion: reduce)"));
  const subscribe = useCallback((notify: () => void) => {
    media.addEventListener("change", notify);
    return () => media.removeEventListener("change", notify);
  }, [media]);
  const prefersReduced = useSyncExternalStore(subscribe, () => media.matches);
  const level = resolveMotion(setting, prefersReduced);

  useLayoutEffect(() => {
    document.documentElement.dataset.motion = level;
  }, [level]);

  return <MotionContext value={level}>
    <MotionConfig reducedMotion={level === "full" ? "never" : "always"} skipAnimations={level === "off"}>
      {children}
    </MotionConfig>
  </MotionContext>;
}
