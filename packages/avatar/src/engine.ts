import { Animation, replay } from "./animation";
import { createBehavior, type AvatarBehavior, type Personality } from "./behavior";
import type { AvatarClock } from "./clock";
import { playClip, type ClipCue, type Playback } from "./clip";
import type { AvatarDefinition, AvatarPart } from "./definition";
import type { AvatarFrame, MotionMode } from "./frame";
import { rest, target, type Pose } from "./motion";
import { bindPointer, hasInteraction, type AvatarInteraction } from "./interaction";
import { createPainter } from "./paint";
import { onFrame } from "./scheduler";

interface Settings {
  seed: string;
  turn: boolean;
  personality: Personality;
  behavior: AvatarBehavior | undefined;
  interaction: AvatarInteraction | undefined;
  clip: ClipCue | undefined;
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
    if (!input) {
      // Unselected avatars return to their original artwork as soon as the pointer leaves.
      const pose = { ...rest, mouthOpacity: 0 };
      if (pointer?.apply(pose, "idle", settings.personality.amplitude)) paint(pose, mode);
      else paint();
      return;
    }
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

  function releasePointer() {
    pointer?.dispose();
    pointer = undefined;
  }

  function refresh() {
    stop?.();
    stop = undefined;
    const visible = !disposed && !document.hidden && inView;
    // A sidebar row can briefly show a still unknown pose while its Conversation connects.
    // Keep tracking exits during that handoff without animating the protected pose.
    if (!visible || reduced.matches || (mode === "static" && frame?.pose !== "unknown")) releasePointer();
    if (!visible) return;
    const now = performance.now();
    draw(now);
    if (reduced.matches || mode === "static" || (playback && now >= playback.end)) return;
    const { interaction } = settings;
    if (!pointer && !playback && hasInteraction(interaction)) {
      pointer = bindPointer(svg, interaction, () => {
        // Still avatars and paused recordings have no scheduled frame to pick up the change.
        if (clock ? !clock.playing : !frame) draw(performance.now());
      });
    }
    if (clock) stop = clock.observe();
    else if (frame || playback) stop = onFrame(draw);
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
      const { personality, seed, interaction, behavior, clip } = next;
      const trigger = clip && (clip.name !== playback?.cue.name || clip.id !== playback.cue.id);
      if (trigger) playback = playClip(definition, clip, performance.now(), playback);
      const previous = settings?.interaction;
      const interactionChanged = previous?.trackPointer !== interaction?.trackPointer ||
        previous?.hover !== interaction?.hover || previous?.press !== interaction?.press;
      if (interactionChanged) releasePointer();
      const changed = trigger || mode !== nextMode || artwork !== key || settings?.turn !== next.turn ||
        interactionChanged || Boolean(frame) !== Boolean(input);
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
      } else {
        animation = undefined;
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
      releasePointer();
      unsubscribe?.();
      observer.disconnect();
      reduced.removeEventListener("change", refresh);
      document.removeEventListener("visibilitychange", refresh);
      paint();
    },
  };
}
