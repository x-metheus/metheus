import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { Avatar } from "@metheus/avatar";
import { catalog } from "@metheus/brand-avatars/catalog";
import { Check, ChevronRight, ScanFace } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ControlsProvider, useControls } from "./controls";
import { BrandPreview } from "./BrandPreview";
import { Inspector } from "./Inspector";
import { Preview } from "./Preview";
import "./index.css";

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

function Playground() {
  const { controls } = useControls();
  return (
    <div className={controls.background === "Dark" ? "dark" : undefined}>
      <div className="flex min-h-dvh flex-col bg-background text-sm text-foreground">
        <header className="flex h-14 items-center gap-3 border-b px-5">
          <span className="grid size-8 place-items-center rounded-xl bg-primary text-primary-foreground">
            <ScanFace className="size-5" />
          </span>
          <h1 className="font-semibold tracking-tight">Avatar Playground</h1>
          <ChevronRight className="size-4 text-muted-foreground" />
          <span className="text-muted-foreground">Preview</span>
        </header>
        <div className="grid grow lg:grid-cols-[13rem_minmax(0,1fr)_16rem]">
          <aside className="lg:max-h-[calc(100dvh-3.5rem)] lg:overflow-y-auto lg:border-r">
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

createRoot(document.getElementById("root")!).render(
  <StrictMode><ControlsProvider><Playground /></ControlsProvider></StrictMode>,
);
