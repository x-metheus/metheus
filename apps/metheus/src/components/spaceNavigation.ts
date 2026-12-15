import { useLayoutEffect, useRef } from "react";
import type { Space } from "../lib/agentDaemon.ts";
import type { BotAction } from "../lib/appUiStore.ts";
import { useMotionLevel } from "../lib/MotionProvider.tsx";
import { motionTokens } from "../lib/motionTokens.ts";

export type SpaceNavigation = {
  rename: Extract<BotAction, { kind: "rename" }> | undefined;
  spaces: Space[];
  currentSpace: string | undefined;
  switchSpace: (id: string | undefined) => void;
};

// Home precedes the named Spaces and has no id.
function spaceOrder(spaces: Space[]) {
  return [undefined, ...spaces.map(space => space.id)];
}

export function stepSpace({ spaces, currentSpace, switchSpace, rename }: SpaceNavigation, direction: -1 | 1) {
  if (rename) return;
  const order = spaceOrder(spaces);
  const index = order.indexOf(currentSpace);
  const next = index + direction;
  if (index >= 0 && next >= 0 && next < order.length) switchSpace(order[next]);
}

export function useSpaceTransition(spaces: Space[], currentSpace: string | undefined) {
  const level = useMotionLevel();
  const previous = useRef(currentSpace);
  const list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const from = previous.current;
    previous.current = currentSpace;
    const node = list.current;
    if (from === currentSpace || level === "off" || !node?.animate) return;
    const order = spaceOrder(spaces);
    const offset = order.indexOf(currentSpace) > order.indexOf(from) ? 24 : -24;
    const frames = level === "full"
      ? [{ opacity: 0, transform: `translateX(${offset}px)` }, { opacity: 1, transform: "none" }]
      : [{ opacity: 0 }, { opacity: 1 }];
    const animation = node.animate(frames, {
      duration: motionTokens.duration.normal * 1000, easing: `cubic-bezier(${motionTokens.ease.enter})`,
    });
    return () => animation.cancel();
  }, [currentSpace, level, spaces]);
  return list;
}
