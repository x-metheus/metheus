import { createContext, useContext, useMemo, useReducer, type Dispatch, type ReactNode } from "react";
import { resolveIdentity, type AvatarDefinition, type AvatarIdentity } from "@metheus/avatar";
import { catalog } from "@metheus/avatar/catalog";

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
} | null>(null);

export function ControlsProvider({ children }: { children: ReactNode }) {
  const [controls, update] = useReducer(reducer, defaults);
  const definition = catalog.get(controls.style)!;
  const identity = useMemo(() => resolveIdentity(definition), [definition]);
  return <Context.Provider value={{ controls, update, definition, identity }}>{children}</Context.Provider>;
}

export function useControls() {
  const value = useContext(Context);
  if (!value) throw new Error("Playground controls need a ControlsProvider");
  return value;
}
