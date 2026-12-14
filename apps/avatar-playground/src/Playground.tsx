import { Avatar } from "@metheus/avatar";
import { catalog } from "@metheus/brand-avatars/catalog";
import { Check, LayoutGrid, Monitor, ScanFace, SlidersHorizontal } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { ControlsProvider, useControls, views } from "./controls";
import { BrandPreview } from "./BrandPreview";
import { Inspector } from "./Inspector";
import { Preview } from "./Preview";

function Characters() {
  const { definition, update } = useControls();
  return (
    <nav aria-label="Characters" className="flex flex-col gap-3 p-5">
      <h2 className="font-semibold">Characters</h2>
      <ul className="flex flex-wrap gap-2 lg:flex-col">
        {Array.from(catalog.values(), style => {
          const selected = definition.id === style.id;
          return <li key={style.id}>
            <Button className="h-12 w-full justify-start" variant={selected ? "secondary" : "ghost"}
              aria-current={selected} onClick={() => update({ style: style.id })}>
              <Avatar definition={style} size={28} />
              {style.name}{selected && <Check className="ml-auto" data-icon="inline-end" />}
            </Button>
          </li>;
        })}
      </ul>
    </nav>
  );
}

const icons = { Preview: Monitor, Gallery: LayoutGrid, Motion: SlidersHorizontal };

function Playground() {
  const { controls, update } = useControls();
  return (
    <div className={controls.background === "Dark" ? "dark" : undefined}>
      <div className="flex min-h-dvh flex-col bg-background text-sm text-foreground">
        <header className="flex min-h-14 flex-wrap items-center gap-3 border-b px-5 py-2">
          <span className="grid size-8 place-items-center rounded-xl bg-primary text-primary-foreground">
            <ScanFace className="size-5" />
          </span>
          <h1 className="mr-auto font-semibold tracking-tight">Avatar Playground</h1>
          <ToggleGroup aria-label="Playground view" variant="outline" spacing={0} value={[controls.view]}
            onValueChange={([value]) => {
              const view = views.find(item => item === value);
              if (view) update({ view });
            }}>
            {views.map(name => {
              const Icon = icons[name];
              return <ToggleGroupItem key={name} value={name}>
                <Icon data-icon="inline-start" className="hidden sm:block" />{name}
              </ToggleGroupItem>;
            })}
          </ToggleGroup>
        </header>
        <div className="grid grow lg:grid-cols-[13rem_minmax(0,1fr)_16rem]">
          <aside className="max-lg:order-last lg:max-h-[calc(100dvh-3.5rem)] lg:overflow-y-auto lg:border-r">
            <BrandPreview />
            <Characters />
          </aside>
          <Preview />
          <Inspector />
        </div>
      </div>
    </div>
  );
}

export function App() {
  return <ControlsProvider><Playground /></ControlsProvider>;
}
