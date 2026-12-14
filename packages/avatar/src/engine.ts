import { Animation, replay } from "./animation";
import type { AvatarClock } from "./clock";
import { playClip, type ClipCue, type Playback } from "./clip";
import type { AvatarDefinition, AvatarPart } from "./definition";
import type { AvatarFrame, MotionMode } from "./frame";
import { target } from "./motion";
import { createPainter } from "./paint";
import { onFrame } from "./scheduler";

/** React supplies new inputs. Only this binding subscribes to time and writes to SVG. */
export function mountAvatar(svg: SVGSVGElement, definition: AvatarDefinition, seed: string, clock?: AvatarClock) {
  let paint: ReturnType<typeof createPainter>;
  let artwork: string | undefined;
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  const recorded = clock && replay(definition, seed, clock);
  const start = performance.now();
  let frame: AvatarFrame | undefined;
  let mode: MotionMode = "full";
  let turn = false;
  let animation: Animation | undefined;
  let playback: Playback | undefined;
  let stop: (() => void) | undefined;
  let inView: boolean | undefined;
  let disposed = false;
  let stillFrame: AvatarFrame | undefined;

  function draw(now: number) {
    if (playback) {
      if (reduced.matches || mode === "static" || now >= playback.end) {
        paint();
        stop?.();
        stop = undefined;
      } else {
        paint(playback.sample(now), mode);
      }
      return;
    }
    const input = clock?.frame ?? frame;
    if (!input) return;
    if (reduced.matches || mode === "static") {
      if (stillFrame?.pose !== input.pose || stillFrame.emotion !== input.emotion) {
        paint(target(definition, input), mode);
        stillFrame = input;
      }
      return;
    }
    stillFrame = undefined;
    const pose = recorded ? recorded() : animation!.sample(now - start);
    if (turn) pose.lean += pose.turn;
    paint(pose, mode);
  }

  function refresh() {
    stop?.();
    stop = undefined;
    if (disposed || document.hidden || !inView) return;
    if (!reduced.matches && mode !== "static") stop = clock ? clock.observe() : onFrame(draw);
    draw(performance.now());
  }

  const observer = new IntersectionObserver(entries => {
    inView = entries.at(-1)?.isIntersecting;
    refresh();
  });
  observer.observe(svg);
  reduced.addEventListener("change", refresh);
  document.addEventListener("visibilitychange", refresh);
  const unsubscribe = clock?.subscribe(() => {
    if (inView !== false && !document.hidden) draw(performance.now());
  });

  return {
    update(input: AvatarFrame | undefined, nextMode: MotionMode, key: string, parts: AvatarPart[], allowTurn: boolean, clip?: ClipCue) {
      const trigger = clip && (clip.name !== playback?.cue.name || clip.id !== playback.cue.id);
      if (trigger) playback = playClip(definition, clip, performance.now(), playback);
      const changed = trigger || mode !== nextMode || artwork !== key || turn !== allowTurn;
      turn = allowTurn;
      if (artwork !== key) {
        paint = createPainter(svg, parts, definition.canvas, definition.motion?.bodyPivot);
        artwork = key;
      }
      mode = nextMode;
      if (input && !clock) {
        const at = performance.now() - start;
        if (animation) animation.update(input, at);
        else animation = new Animation(definition, seed, input, at);
      }
      frame = input;
      if (changed) {
        stillFrame = undefined;
        refresh();
      }
      if (inView === undefined || (!changed && inView && !document.hidden && (reduced.matches || mode === "static"))) {
        draw(performance.now());
      }
    },
    dispose() {
      disposed = true;
      stop?.();
      unsubscribe?.();
      observer.disconnect();
      reduced.removeEventListener("change", refresh);
      document.removeEventListener("visibilitychange", refresh);
      paint();
    },
  };
}
