import { Layers, LockKeyhole, SlidersHorizontal } from "lucide-react";
import { useControls } from "./controls";

export function Inspector() {
  const { definition, identity } = useControls();
  return (
    <aside aria-label="Inspector" className="flex flex-col gap-6 p-5 lg:border-l">
      <h2 className="flex items-center gap-2 font-semibold"><SlidersHorizontal className="size-4" />Inspector</h2>
      <section className="flex flex-col gap-3">
        <h3 className="flex items-center justify-between font-medium">
          Palette <span className="text-muted-foreground capitalize">{identity.palette}</span>
        </h3>
        <dl className="flex flex-col gap-2">
          {Object.entries(identity.colors).map(([name, color]) => (
            <div key={name} className="flex items-center justify-between gap-3">
              <dt className="flex items-center gap-2 capitalize">
                <span className="size-6 rounded-lg border" style={{ backgroundColor: color }} />{name}
              </dt>
              <dd className="font-mono text-xs uppercase text-muted-foreground">{color}</dd>
            </div>
          ))}
        </dl>
      </section>
      <section className="flex flex-col gap-3">
        <h3 className="flex items-center gap-2 font-medium"><Layers className="size-4" />Parts</h3>
        <ul className="flex flex-col gap-2">
          {definition.parts.map(part => (
            <li key={part.id} className="flex items-center justify-between gap-2 capitalize">
              {part.id.replaceAll("-", " ")}
              {part.fixed && <span className="flex items-center gap-1 text-xs text-muted-foreground">
                <LockKeyhole className="size-3" />Fixed
              </span>}
            </li>
          ))}
        </ul>
      </section>
    </aside>
  );
}
