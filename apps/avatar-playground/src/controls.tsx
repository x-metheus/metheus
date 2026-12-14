import { createContext, useContext, useReducer, type Dispatch, type ReactNode } from "react";
import type { AvatarBehavior, AvatarDefinition, AvatarEmotion, AvatarIdentity, AvatarInteraction } from "@metheus/avatar";
import { useAppearance } from "./useAppearance";
import { catalog } from "@metheus/brand-avatars/catalog";

export const views = ["Preview", "Gallery", "Motion"] as const;
export const comparisons = ["All Styles", "All Palettes", "All States"] as const;
export const backgrounds = ["Light", "Dark", "Grayscale", "Checkerboard"] as const;
export const referenceSizes = [16, 24, 32, 48, 96] as const;

interface Controls {
  view: typeof views[number];
  comparison: typeof comparisons[number];
  gallerySize: typeof referenceSizes[number] | "All sizes";
  style: string;
  background: typeof backgrounds[number];
  size: number;
  visible: boolean;
  behaviorSeed: string;
  behavior: AvatarBehavior;
  interaction: AvatarInteraction;
  emotion: AvatarEmotion | undefined;
}

const defaults: Controls = {
  view: "Preview", comparison: "All Styles", gallerySize: 96,
  style: "pixelbot", background: "Checkerboard", size: 256, visible: true,
  behaviorSeed: "preview", behavior: {}, interaction: {}, emotion: undefined,
};

function reducer(state: Controls, changes: Partial<Controls>): Controls {
  return { ...state, ...changes };
}

const Context = createContext<{
  controls: Controls;
  update: Dispatch<Partial<Controls>>;
  definition: AvatarDefinition;
  identity: AvatarIdentity;
  appearance: ReturnType<typeof useAppearance>;
} | null>(null);

export function ControlsProvider({ children }: { children: ReactNode }) {
  const [controls, update] = useReducer(reducer, defaults);
  const definition = catalog.get(controls.style)!;
  const appearance = useAppearance(definition);
  return <Context.Provider value={{ controls, update, definition, appearance, identity: appearance.identity }}>
    {children}
  </Context.Provider>;
}

export function useControls() {
  const value = useContext(Context);
  if (!value) throw new Error("Playground controls need a ControlsProvider");
  return value;
}
