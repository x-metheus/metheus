import { useCallback, useRef, useSyncExternalStore } from "react";
import { avatarStates, type AvatarClock, type AvatarFrame, type MotionMode } from "@metheus/avatar";
import { Eye, EyeOff, Pause, Play, RotateCcw, Sparkles, StepBack, StepForward } from "lucide-react";
import { Button } from "@/components/ui/button";
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select";
import { Slider } from "@/components/ui/slider";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { useControls } from "./controls";

const modes = { full: "Full", "face-only": "Face only", "body-only": "Body only", static: "Static" };
const speeds = [0.1, 0.25, 0.5, 1, 2];
const reduced = matchMedia("(prefers-reduced-motion: reduce)");
function watchMotion(update: () => void) {
  reduced.addEventListener("change", update);
  return () => reduced.removeEventListener("change", update);
}

interface PlaybackProps {
  clock: AvatarClock;
  mode: MotionMode;
  setMode: (mode: MotionMode) => void;
}

export function Playback({ clock, mode, setMode }: PlaybackProps) {
  const { controls: { visible }, update } = useControls();
  const sequence = useRef(0);
  const subscribe = useCallback((update: () => void) => clock.subscribe(update), [clock]);
  // Limit React to control changes and coarse progress. The SVG samples every frame.
  useSyncExternalStore(subscribe, () => [clock.playing, clock.speed, clock.frame.pose,
    clock.playing ? Math.floor(clock.time / 80) : clock.time].join("/"));
  const still = useSyncExternalStore(watchMotion, () => reduced.matches) || mode === "static";
  const Icon = visible ? EyeOff : Eye;
  const playing = clock.playing && !still;
  const PlayIcon = playing ? Pause : Play;
  const time = Math.round(clock.time);
  const interrupt = (frame: AvatarFrame) => {
    if (clock.time === clock.duration) clock.seek(0);
    clock.interrupt(frame);
  };
  return (
    <section aria-label="Motion" className="flex flex-col gap-2 border-t bg-background px-4 py-2">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="mr-auto font-medium">Motion</h3>
        <ToggleGroup aria-label="Motion mode" variant="outline" spacing={0} size="sm" value={[mode]}
          onValueChange={([value]) => {
            const next = (Object.keys(modes) as MotionMode[]).find(key => key === value);
            if (!next) return;
            if (next === "static") clock.pause();
            setMode(next);
          }}>
          {Object.entries(modes).map(([key, name]) => <ToggleGroupItem key={key} value={key}>{name}</ToggleGroupItem>)}
        </ToggleGroup>
        <NativeSelect size="sm" aria-label="State" value={clock.frame.pose} onChange={event => {
          const pose = avatarStates.find(item => item === event.target.value);
          if (pose) interrupt({ pose });
        }}>
          {avatarStates.map(pose => <NativeSelectOption key={pose} value={pose}>{pose}</NativeSelectOption>)}
        </NativeSelect>
        <Button variant="outline" size="sm" disabled={still} onClick={() => interrupt({
          ...clock.frame, cue: { kind: "done", id: `preview-${++sequence.current}` },
        })}><Sparkles data-icon="inline-start" />Done</Button>
        <Button variant="ghost" size="icon-sm" aria-label={visible ? "Hide preview" : "Show preview"}
          title={visible ? "Hide preview" : "Show preview"} onClick={() => {
            if (visible) clock.pause();
            update({ visible: !visible });
          }}><Icon /></Button>
      </div>
      <div className="flex flex-wrap items-center gap-1 sm:flex-nowrap">
        <Button size="icon-sm" disabled={still || !visible} aria-label={playing ? "Pause" : "Play"}
          title={playing ? "Pause" : "Play"} onClick={() => playing ? clock.pause() : clock.play()}><PlayIcon /></Button>
        <Button variant="ghost" size="icon-sm" aria-label="Replay" title="Replay" disabled={still || !visible}
          onClick={() => { clock.seek(0); clock.play(); }}><RotateCcw /></Button>
        <Button variant="ghost" size="icon-sm" aria-label="Previous frame" title="Previous frame"
          onClick={() => clock.step(-1)}><StepBack /></Button>
        <Button variant="ghost" size="icon-sm" aria-label="Next frame" title="Next frame"
          onClick={() => clock.step(1)}><StepForward /></Button>
        <Slider className="order-last min-w-8 sm:order-none sm:mx-2" min={0} max={clock.duration} value={[time]} thumbLabel="Motion timeline"
          onValueChange={value => { clock.pause(); clock.seek(Array.isArray(value) ? value[0] : value); }} />
        <span className="mr-1 ml-auto min-w-14 text-right text-xs tabular-nums text-muted-foreground">{time} ms</span>
        <NativeSelect className="shrink-0" size="sm" aria-label="Playback speed" value={clock.speed}
          onChange={event => { clock.speed = Number(event.target.value); }}>
          {speeds.map(rate => <NativeSelectOption key={rate} value={rate}>{rate}×</NativeSelectOption>)}
        </NativeSelect>
      </div>
    </section>
  );
}
