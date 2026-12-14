import { avatarScenarios, type AvatarClock } from "@metheus/avatar";
import { Repeat } from "lucide-react";
import { Toggle } from "@/components/ui/toggle";
import { Button } from "@/components/ui/button";
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select";

export interface ScenarioProps {
  clock: AvatarClock;
  selectScenario: (scenario: typeof avatarScenarios[number]) => void;
}

export function LoopControls({ clock }: { clock: AvatarClock }) {
  const [start, end] = clock.loop ?? [0, clock.duration];
  const time = Math.round(clock.time);
  return (
    <div className="flex flex-wrap items-center gap-2">
      <Toggle size="sm" variant="outline" pressed={!!clock.loop}
        onPressedChange={enabled => { clock.loop = enabled ? [0, clock.duration] : undefined; }}>
        <Repeat data-icon="inline-start" />Loop range
      </Toggle>
      {clock.loop && <>
        <Button variant="secondary" size="sm" aria-label="Set loop start" disabled={time >= end}
          title="Set loop start at the playhead" onClick={() => { clock.loop = [time, end]; }}>In · {start} ms</Button>
        <Button variant="secondary" size="sm" aria-label="Set loop end" disabled={time <= start}
          title="Set loop end at the playhead" onClick={() => { clock.loop = [start, time]; }}>Out · {end} ms</Button>
      </>}
    </div>
  );
}

export function ScenarioControls({ clock, selectScenario }: ScenarioProps) {
  const scenario = avatarScenarios.find(item => item.events === clock.events);
  return (
    <section aria-label="Recording" className="flex flex-col gap-2 border-b pb-2">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="font-medium">Scenario</h3>
        <NativeSelect aria-label="Scenario" size="sm" value={scenario?.name ?? ""} onChange={event => {
          const next = avatarScenarios.find(item => item.name === event.target.value);
          if (next) selectScenario(next);
        }}>
          {!scenario && <NativeSelectOption value="" disabled>Manual interrupts</NativeSelectOption>}
          {avatarScenarios.map(item => <NativeSelectOption key={item.name}>{item.name}</NativeSelectOption>)}
        </NativeSelect>
        <span className="mr-auto text-xs tabular-nums text-muted-foreground">{clock.duration / 1000} s</span>
        <LoopControls clock={clock} />
      </div>
      <div role="group" aria-label="Scenario events" className="flex flex-wrap gap-1">
        {clock.events.map(({ at, frame }, index) => {
          const active = clock.time >= at && clock.time < (clock.events[index + 1]?.at ?? Infinity);
          const name = frame.cue?.kind ?? frame.pose;
          return <Button key={at} size="sm" variant={active ? "default" : "secondary"}
            aria-current={active ? "step" : undefined} aria-label={`${name} at ${Math.round(at)} ms`}
            onClick={() => { clock.pause(); clock.seek(at); }}>
            {frame.cue ? `${name} → ${frame.pose}` : name}<span className="text-xs tabular-nums opacity-75">{Math.round(at)}</span>
          </Button>;
        })}
      </div>
      <p className="text-xs text-muted-foreground">
        {clock.loop ? "Jump to an event or scrub, then set In and Out at the playhead." :
          "Jump to an event in ms. Changing State or triggering Done replaces later events."}
      </p>
    </section>
  );
}
