import { Animation, replay } from "./animation";
import { createBehavior, type AvatarBehavior, type Personality } from "./behavior";
import type { AvatarClock } from "./clock";
import type { AvatarDefinition, AvatarPart } from "./definition";
import type { AvatarFrame, MotionMode } from "./frame";
import { target, type Pose } from "./motion";
import { bindPointer, type AvatarInteraction } from "./interaction";
import { createPainter } from "./paint";
import { onFrame } from "./scheduler";

interface Settings {
  seed: string;
  turn: boolean;
  personality: Personality;
  behavior: AvatarBehavior | undefined;
  interaction: AvatarInteraction | undefined;
}

/** React supplies new inputs. Only this binding subscribes to time and writes to SVG. */
export function mountAvatar(svg: SVGSVGElement, definition: AvatarDefinition, clock?: AvatarClock) {
  let paint: ReturnType<typeof createPainter>;
  let artwork: string | undefined;
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  let settings: Settings;
  let recorded: ReturnType<typeof replay> | undefined;
  let cycles: ReturnType<typeof createBehavior>;
  const move = (pose: Pose, at: number) => cycles(pose, at, settings.behavior);
  let pointer: ReturnType<typeof bindPointer> | undefined;
  const start = performance.now();
  let frame: AvatarFrame | undefined;
  let mode: MotionMode = "full";
  let animation: Animation | undefined;
  let stop: (() => void) | undefined;
  let inView: boolean | undefined;
  let disposed = false;
  let stillFrame: AvatarFrame | undefined;

  function draw(now: number) {
    const input = clock?.frame ?? frame;
    if (!input) return;
    if (reduced.matches || mode === "static") {
      const still = clock ? clock.present(input) : input;
      if (stillFrame?.pose !== still.pose || stillFrame.emotion !== still.emotion) {
        paint(target(definition, still), mode);
        stillFrame = still;
      }
      return;
    }
    stillFrame = undefined;
    const at = clock?.time ?? now - start;
    const pose = recorded ? recorded() : animation!.sample(at);
    if (settings.turn) pose.lean += pose.turn;
    pointer?.apply(pose, input.pose, settings.personality.amplitude);
    paint(pose, mode);
  }

  function refresh() {
    stop?.();
    stop = undefined;
    pointer?.dispose();
    pointer = undefined;
    if (disposed || document.hidden || !inView) return;
    draw(performance.now());
    if (reduced.matches || mode === "static") return;
    const { interaction } = settings;
    if (interaction?.trackPointer || interaction?.hover || interaction?.press) {
      pointer = bindPointer(svg, interaction, () => {
        // A paused recording has no scheduled frame to pick up the pointer change.
        if (clock && !clock.playing) draw(performance.now());
      });
    }
    stop = clock ? clock.observe() : onFrame(draw);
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
    update(input: AvatarFrame | undefined, nextMode: MotionMode, key: string, parts: AvatarPart[], next: Settings) {
      const { personality, seed, interaction, behavior } = next;
      const previous = settings?.interaction;
      const changed = mode !== nextMode || artwork !== key || settings?.turn !== next.turn ||
        previous?.trackPointer !== interaction?.trackPointer || previous?.hover !== interaction?.hover ||
        previous?.press !== interaction?.press;
      const recalculate = settings?.personality !== personality || settings.seed !== seed;
      const movementChanged = recalculate || settings.behavior?.blink !== behavior?.blink ||
        settings.behavior?.gaze !== behavior?.gaze || settings.behavior?.breathing !== behavior?.breathing;
      if (recalculate) cycles = createBehavior(seed, personality);
      if (clock && movementChanged) recorded = replay(definition, personality, clock, move);
      settings = next;
      if (artwork !== key) {
        paint = createPainter(svg, parts, definition.canvas, definition.motion?.bodyPivot);
        artwork = key;
      }
      mode = nextMode;
      if (input && !clock) {
        const at = performance.now() - start;
        if (animation) animation.update(input, at, personality);
        else animation = new Animation(definition, personality, input, move, at);
      }
      frame = input;
      if (changed) {
        stillFrame = undefined;
        refresh();
      }
      if (inView === undefined || (!changed && inView && !document.hidden && (movementChanged || reduced.matches || mode === "static"))) {
        draw(performance.now());
      }
    },
    dispose() {
      disposed = true;
      stop?.();
      pointer?.dispose();
      unsubscribe?.();
      observer.disconnect();
      reduced.removeEventListener("change", refresh);
      document.removeEventListener("visibilitychange", refresh);
      paint();
    },
  };
}
