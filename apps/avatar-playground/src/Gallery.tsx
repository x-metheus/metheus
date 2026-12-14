import { Avatar, avatarStates, resolveIdentity, type AvatarClock, type AvatarDefinition,
  type AvatarIdentity, type AvatarState, type MotionMode } from "@metheus/avatar";
import { catalog } from "@metheus/brand-avatars/catalog";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { comparisons, referenceSizes, useControls } from "./controls";

const sizes = [...referenceSizes, "All sizes"] as const;
const pairs: AvatarState[] = ["waiting", "attention", "blocked", "unknown"];
const states = [...pairs, ...avatarStates.filter(state => !pairs.includes(state))];

function GalleryControls() {
  const { controls, update } = useControls();
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 border-b p-3">
      <ToggleGroup aria-label="Compare" size="sm" spacing={0} variant="outline" value={[controls.comparison]}
        onValueChange={([value]) => {
          const comparison = comparisons.find(item => item === value);
          if (comparison) update({ comparison });
        }}>
        {comparisons.map(name => <ToggleGroupItem key={name} value={name}>{name}</ToggleGroupItem>)}
      </ToggleGroup>
      <ToggleGroup aria-label="Gallery size" size="sm" spacing={0} variant="outline" value={[String(controls.gallerySize)]}
        onValueChange={([value]) => {
          const gallerySize = sizes.find(item => String(item) === value);
          if (gallerySize) update({ gallerySize });
        }}>
        {sizes.map(size => <ToggleGroupItem key={size} value={String(size)}
          aria-label={typeof size === "number" ? `${size} px` : size}>{size}</ToggleGroupItem>)}
      </ToggleGroup>
    </div>
  );
}

interface Sample {
  name: string;
  definition: AvatarDefinition;
  identity: AvatarIdentity;
  pose?: AvatarState;
}

function samples(comparison: typeof comparisons[number], definition: AvatarDefinition, identity: AvatarIdentity): Sample[] {
  switch (comparison) {
    case "All Styles":
      return Array.from(catalog.values(), style => ({
        name: style.name, definition: style,
        identity: style === definition ? identity : resolveIdentity(style, { seed: identity.seed, personality: identity.personality }),
      }));
    case "All Palettes":
      return Object.keys(definition.palettes).map(palette => ({
        name: palette, definition, identity: resolveIdentity(definition, { ...identity, palette, colors: undefined }),
      }));
    case "All States":
      return states.map(pose => ({ name: pose, definition, identity, pose }));
  }
}

export function Gallery({ clock, mode }: { clock: AvatarClock; mode: MotionMode }) {
  const { controls, definition, identity } = useControls();
  const { background, behavior, behaviorSeed, gallerySize, comparison, emotion } = controls;
  const all = gallerySize === "All sizes";
  const columns = all ? referenceSizes : [gallerySize];
  const width = all ? 22 : 8;
  return (
    <>
      <GalleryControls />
      <section key={comparison} aria-label={comparison} className="min-h-40 grow overflow-y-auto bg-muted/40 p-3">
        <div className="grid gap-3" style={{ gridTemplateColumns: `repeat(auto-fill,minmax(min(100%,${width}rem),1fr))` }}>
          {samples(comparison, definition, identity).map(sample => (
            <figure key={sample.name} className="overflow-hidden rounded-xl border bg-background shadow-xs">
              <div data-background={background} className="flex flex-wrap items-center justify-evenly gap-1 p-2">
                {columns.map(size => <div key={size} className="flex flex-col items-center gap-1">
                  <div className="grid min-h-12 place-items-center" style={{ height: all ? 96 : size }}>
                    {controls.visible && <Avatar definition={sample.definition} identity={sample.identity}
                      {...(sample.pose ? { frame: { pose: sample.pose, emotion }, mode: "static" } : { clock, mode })}
                      behavior={behavior} behaviorSeed={behaviorSeed} size={size} label={`${sample.name} at ${size} px`} />}
                  </div>
                  {all && <span className="text-xs tabular-nums text-muted-foreground">{size}</span>}
                </div>)}
              </div>
              <figcaption className="border-t px-2 py-2 text-center font-medium capitalize">{sample.name.replaceAll("-", " ")}</figcaption>
            </figure>
          ))}
        </div>
      </section>
    </>
  );
}
