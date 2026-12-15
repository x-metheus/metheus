import type { Space } from "../lib/agentDaemon.ts";

export type SpaceNavigation = {
  spaces: Space[];
  currentSpace: string | undefined;
  switchSpace: (id: string | undefined) => void;
};

export function stepSpace({ spaces, currentSpace, switchSpace }: SpaceNavigation, direction: -1 | 1) {
  // Home precedes the named Spaces and has no id.
  const order = [undefined, ...spaces.map(space => space.id)];
  const index = order.indexOf(currentSpace);
  const next = index + direction;
  if (index >= 0 && next >= 0 && next < order.length) switchSpace(order[next]);
}
