import { createContext, useContext, useLayoutEffect, useRef, useState, type ComponentProps, type ReactNode } from "react";
import { MessageScrollerItem } from "@/components/ui/message-scroller";
import { useMotionLevel } from "../lib/MotionProvider.tsx";
import { motionTokens } from "../lib/motionTokens.ts";

const LiveArrival = createContext(false);

/** Only the replacement participates in layout or accessibility. */
export function ActivityFade({ previous, children, onFinish }: {
  previous: ReactNode; children?: ReactNode; onFinish: () => void;
}) {
  const outgoing = useRef<HTMLSpanElement>(null);
  const incoming = useRef<HTMLSpanElement>(null);
  const fading = Boolean(previous);
  useLayoutEffect(() => {
    const node = outgoing.current;
    if (!node) return;
    if (typeof node.animate !== "function") {
      onFinish();
      return;
    }
    const duration = motionTokens.duration.fast * 1000;
    const exit = node.animate([{ opacity: 1 }, { opacity: 0 }], {
      duration, easing: `cubic-bezier(${motionTokens.ease.exit})`, fill: "forwards",
    });
    const enter = incoming.current?.animate([{ opacity: 0 }, { opacity: 1 }], {
      duration, easing: `cubic-bezier(${motionTokens.ease.enter})`,
    });
    exit.onfinish = onFinish;
    return () => { exit.onfinish = null; exit.cancel(); enter?.cancel(); };
  }, [fading, onFinish]);
  return <>
    {children && <span ref={incoming} className="block motion-full:shimmer">{children}</span>}
    {fading && <span ref={outgoing} aria-hidden="true" className="pointer-events-none absolute inset-0 overflow-hidden">{previous}</span>}
  </>;
}

/** True for the initial live render, including Bot Card surfaces installed before first paint. */
export function useLiveArrival() {
  return useContext(LiveArrival);
}

export function TimelineItem({ live, children, ...props }: ComponentProps<typeof MessageScrollerItem> & { live: boolean }) {
  const row = useRef<HTMLDivElement>(null);
  const level = useMotionLevel();
  const [entering, setEntering] = useState(live ? level : "off");
  const effects = useRef<Animation[]>([]);
  useLayoutEffect(() => () => {
    for (const effect of effects.current) effect.cancel();
    effects.current = [];
  }, [level]);

  useLayoutEffect(() => {
    if (entering === "off") return;
    // The A2UI surface can mount its children in a second commit before paint.
    const frame = window.requestAnimationFrame(() => setEntering("off"));
    const item = row.current!;
    if (typeof item.animate === "function") {
      const content = item.querySelector('[data-slot="message-content"]') ?? item;
      const frames = entering === "full"
        ? [{ opacity: 0, transform: "translateY(6px)" }, { opacity: 1, transform: "none" }]
        : [{ opacity: 0 }, { opacity: 1 }];
      effects.current = Array.from(content.children, (node, index) => node.animate(frames, {
        duration: motionTokens.duration.normal * 1000,
        delay: Math.min(index * 30, motionTokens.duration.fast * 1000),
        easing: `cubic-bezier(${motionTokens.ease.enter})`, fill: "backwards",
      }));
      const last = effects.current.at(-1);
      if (last) last.onfinish = () => { effects.current = []; };
    }
    return () => window.cancelAnimationFrame(frame);
  }, [entering]);

  return <MessageScrollerItem {...props} ref={row}>
    <LiveArrival value={entering !== "off" && live}>{children}</LiveArrival>
  </MessageScrollerItem>;
}
