import { createContext, useContext, useReducer, type Dispatch, type ReactNode } from "react";
import type { AvatarDefinition, AvatarIdentity } from "@metheus/avatar";
import { useAppearance } from "./useAppearance";
import { catalog } from "@metheus/brand-avatars/catalog";

export const backgrounds = ["Light", "Dark", "Checkerboard"] as const;
export const referenceSizes = [16, 24, 32, 48, 96] as const;

interface Controls {
  style: string;
  background: typeof backgrounds[number];
  size: number;
  visible: boolean;
}

const defaults: Controls = { style: "pixelbot", background: "Checkerboard", size: 256, visible: true };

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
