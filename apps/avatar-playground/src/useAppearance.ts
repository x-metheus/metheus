import { useMemo, useState } from "react";
import { DefinitionError, resolveIdentity, type AvatarDefinition, type AvatarIdentity } from "@metheus/avatar";

interface Selection {
  identity: AvatarIdentity;
  locks: string[];
}

// A tab keeps its own examples. Revalidate on reload in case the author changed the definition.
function restore(definition: AvatarDefinition, key: string): Selection {
  try {
    const saved = sessionStorage.getItem(key);
    if (saved) {
      const { identity, locks }: Selection = JSON.parse(saved);
      return { identity: resolveIdentity(definition, identity), locks: locks.filter(axis =>
        axis === "palette" || Object.hasOwn(definition.variants, axis)) };
    }
  } catch {
    // Storage may be unavailable, or an old selection may no longer be valid.
  }
  return { identity: resolveIdentity(definition), locks: [] };
}

export function useAppearance(definition: AvatarDefinition) {
  const key = `avatar-playground:${definition.id}`;
  const initial = useMemo(() => restore(definition, key), [definition, key]);
  const [examples, setExamples] = useState<Record<string, Selection>>({});
  const [error, setError] = useState<{ key: string; message: string }>();
  const { identity, locks } = examples[key] ?? initial;

  function commit(selection: Selection) {
    setError(undefined);
    setExamples(previous => ({ ...previous, [key]: selection }));
    try {
      sessionStorage.setItem(key, JSON.stringify(selection));
    } catch {
      // Keep controls usable when the browser disables storage.
    }
  }

  function select(choices: Partial<AvatarIdentity>) {
    try {
      commit({ identity: resolveIdentity(definition, choices), locks });
    } catch (cause) {
      if (!(cause instanceof DefinitionError)) throw cause;
      setError({ key, message: cause.message });
    }
  }

  function reroll(seed: string) {
    const variants = Object.fromEntries(Object.entries(identity.variants).filter(([axis]) => locks.includes(axis)));
    const palette = locks.includes("palette") ? { palette: identity.palette, colors: identity.colors } : {};
    select({ seed, variants, ...palette, personality: identity.personality });
  }

  function toggleLock(axis: string) {
    commit({ identity, locks: locks.includes(axis) ? locks.filter(item => item !== axis) : [...locks, axis] });
  }

  return { identity, locks, select, reroll, toggleLock, error: error?.key === key ? error.message : undefined };
}
