import { useEffect, useEffectEvent, useRef } from "react";
import { stepSpace, type SpaceNavigation } from "./spaceNavigation.ts";

// One step per swipe. A quiet gap or a fresh push after slow momentum starts the next gesture.
const swipeDistancePx = 64;
const quietGapMs = 180;
const accelerationMs = 80;
const slowTailPx = 6;
const newPushPx = 12;
const speedMultiplier = 3;

// Read deltaMode before the deltas so WebKit and WebView2 report consistent units.
function horizontalPixels(event: WheelEvent) {
  const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? window.innerWidth : 1;
  return event.deltaX * unit;
}

export function useDotScroll(collapsed: boolean) {
  const row = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const node = row.current!;
    function wheel(event: WheelEvent) {
      if (event.ctrlKey || event.defaultPrevented) return;
      const x = horizontalPixels(event);
      if (!x || Math.abs(event.deltaY) > Math.abs(event.deltaX)) return;
      event.preventDefault();
      if (collapsed) node.scrollTop += x;
      else if (event.cancelable) node.scrollLeft += x;
    }
    node.addEventListener("wheel", wheel, { passive: false });
    return () => node.removeEventListener("wheel", wheel);
  }, [collapsed]);
  return row;
}

export function useSpaceSwipe(navigation: SpaceNavigation) {
  const content = useRef<HTMLDivElement>(null);
  const step = useEffectEvent((direction: -1 | 1) => stepSpace(navigation, direction));
  useEffect(() => {
    const node = content.current!;
    let lastTime = -Infinity;
    let tailSpeed = Infinity;
    let distance = 0;
    let lockedAt: number | undefined;
    let vertical = false;
    function wheel(event: WheelEvent) {
      if (event.ctrlKey || event.defaultPrevented) return;
      const x = horizontalPixels(event);
      const speed = Math.abs(x);
      // Some native WebKit wheel events arrive with a zero timeStamp.
      const now = event.timeStamp || performance.now();
      if (lockedAt !== undefined && now - lockedAt > accelerationMs && speed) tailSpeed = Math.min(tailSpeed, speed);
      const newPush = tailSpeed <= slowTailPx && speed >= Math.max(newPushPx, speedMultiplier * tailSpeed);
      if (now - lastTime > quietGapMs || newPush) {
        distance = 0;
        lockedAt = undefined;
        tailSpeed = Infinity;
        vertical = false;
      }
      lastTime = now;
      if (lockedAt === undefined && Math.abs(event.deltaY) > Math.abs(event.deltaX)) vertical = true;
      if (vertical || !x) return;
      event.preventDefault();
      if (lockedAt !== undefined) return;
      distance += x;
      if (Math.abs(distance) < swipeDistancePx) return;
      lockedAt = now;
      step(distance > 0 ? 1 : -1);
    }
    // React delegates wheel events passively. Cancel here before native history navigation.
    node.addEventListener("wheel", wheel, { passive: false });
    return () => node.removeEventListener("wheel", wheel);
  }, []);
  return content;
}
