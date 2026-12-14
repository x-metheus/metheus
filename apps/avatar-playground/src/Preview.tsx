import { useLayoutEffect, useState } from "react";
import { cn } from "cn";
import { Avatar, AvatarClock, avatarScenarios, workSequence, type MotionMode } from "@metheus/avatar";
import { Contrast, Grid2x2, Moon, RotateCcw, Scan, Sun } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Slider } from "@/components/ui/slider";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { backgrounds, referenceSizes, useControls } from "./controls";
import { Gallery } from "./Gallery";
import { Playback } from "./Playback";
import { Guides, InspectionControls, type Inspection } from "./Inspection";

const icons = { Light: Sun, Dark: Moon, Grayscale: Contrast, Checkerboard: Grid2x2 };

function BackgroundControl() {
  const { controls, update } = useControls();
  return (
    <ToggleGroup aria-label="Background" variant="outline" spacing={0} value={[controls.background]}
      onValueChange={([value]) => {
        const background = backgrounds.find(item => item === value);
        if (background) update({ background });
      }}>
      {backgrounds.map(name => {
        const Icon = icons[name];
        return <ToggleGroupItem key={name} value={name} title={name} aria-label={name}>
          <Icon data-icon="inline-start" /><span className="hidden xl:inline">{name}</span>
        </ToggleGroupItem>;
      })}
    </ToggleGroup>
  );
}

function SizeControl({ inspecting, toggle }: { inspecting: boolean; toggle: () => void }) {
  const { controls, update } = useControls();
  return (
    <div className="flex items-center gap-3 border-b bg-background px-4 py-2">
      <span className="text-muted-foreground">Size</span>
      <Slider min={16} max={512} value={[controls.size]} thumbLabel="Preview size"
        onValueChange={value => update({ size: Array.isArray(value) ? value[0] : value })} />
      <output className="w-14 shrink-0 text-right tabular-nums">{controls.size} px</output>
      <Button variant="ghost" size="icon-sm" aria-label="Reset size" title="Reset size" onClick={() => update({ size: 256 })}>
        <RotateCcw />
      </Button>
      <Button size="sm" variant={inspecting ? "secondary" : "outline"} aria-label="Inspect parts"
        aria-expanded={inspecting} title="Inspect parts" onClick={toggle}>
        <Scan data-icon="inline-start" /><span className="hidden sm:inline">Inspect parts</span>
      </Button>
    </div>
  );
}

function Comparison({ clock, mode }: { clock: AvatarClock; mode: MotionMode }) {
  const { definition, identity, controls } = useControls();
  return (
    <section aria-label="Size comparison" className="flex flex-col gap-2">
      <h3 className="font-medium">Desktop sizes</h3>
      <div data-background={controls.background} className="flex flex-wrap justify-around gap-4 rounded-2xl border px-3 py-3">
        {referenceSizes.map(size => (
          <figure key={size} className="flex flex-col items-center gap-2">
            <div className="grid h-24 place-items-center">
              <Avatar definition={definition} identity={identity} label={`${definition.name} at ${size} px`}
                clock={clock} mode={mode} behaviorSeed={controls.behaviorSeed} behavior={controls.behavior} size={size} />
            </div>
            <figcaption className="text-xs font-medium tabular-nums">{size} px</figcaption>
          </figure>
        ))}
      </div>
    </section>
  );
}

interface CanvasProps {
  clock: AvatarClock;
  mode: MotionMode;
  inspection?: Inspection;
  setInspection: (next?: Inspection) => void;
}

function Canvas({ clock, mode, inspection, setInspection }: CanvasProps) {
  const { definition, controls, identity } = useControls();
  const active = inspection?.isolate && !definition.parts.some(part => part.id === inspection.isolate)
    ? { ...inspection, isolate: "" } : inspection;
  return (
    <>
      <SizeControl inspecting={!!active} toggle={() => setInspection(active ? undefined : { guides: [], isolate: "" })} />
      {active && <InspectionControls value={active} change={setInspection} />}
      <section aria-label="Canvas" data-background={controls.background} className="grid min-h-64 grow overflow-auto">
        <div className="m-auto p-2">
          {controls.visible && <div className="relative">
            <Avatar definition={definition} identity={identity}
              clock={clock} mode={mode} behaviorSeed={controls.behaviorSeed} behavior={controls.behavior}
              interaction={controls.interaction} label={`${definition.name} preview`} size={controls.size} />
            {active && (active.isolate || active.guides.length > 0) && <Guides clock={clock} value={active} mode={mode} />}
          </div>}
        </div>
      </section>
    </>
  );
}

export function Preview() {
  const { definition, controls } = useControls();
  const [clock, setClock] = useState(() => {
    const initial = avatarScenarios.find(item => item.events === workSequence)!;
    return new AvatarClock(initial.events, initial.duration);
  });
  function selectScenario({ events, duration }: typeof avatarScenarios[number]) {
    const next = new AvatarClock(events, duration);
    next.speed = clock.speed;
    if (clock.playing) next.play();
    setClock(next);
  }
  const [mode, setMode] = useState<MotionMode>("full");
  const [inspection, setInspection] = useState<Inspection>();
  useLayoutEffect(() => { clock.emotion = controls.emotion; }, [clock, controls.emotion]);
  const gallery = controls.view === "Gallery";
  return (
    <main className={cn("flex min-w-0 flex-col gap-3 bg-muted/40 p-3 md:px-6", gallery && "h-[max(36rem,calc(100dvh-3.5rem))]")}>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="text-lg font-semibold tracking-tight">{definition.name}</h2>
        <BackgroundControl />
      </div>
      <div className="flex grow flex-col overflow-hidden rounded-2xl border bg-background shadow-xs">
        {gallery ? <Gallery clock={clock} mode={mode} /> :
          <Canvas clock={clock} mode={mode} inspection={inspection} setInspection={setInspection} />}
        <Playback clock={clock} mode={mode} setMode={setMode} selectScenario={selectScenario} />
      </div>
      {controls.view === "Preview" && <Comparison clock={clock} mode={mode} />}
    </main>
  );
}
