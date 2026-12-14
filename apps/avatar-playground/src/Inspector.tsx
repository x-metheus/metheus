import { Layers, LockKeyhole, LockKeyholeOpen, Shuffle, SlidersHorizontal } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select";
import { BehaviorControls } from "./BehaviorControls";
import { useControls } from "./controls";

function label(id: string) {
  return id.charAt(0).toUpperCase() + id.slice(1).replaceAll("-", " ");
}

function Choice({ axis, choices }: { axis: string; choices: string[] }) {
  const { appearance, identity } = useControls();
  const locked = appearance.locks.includes(axis);
  const Lock = locked ? LockKeyhole : LockKeyholeOpen;
  const palette = axis === "palette";
  const disabled = choices.length === 1;
  function choose(value: string) {
    appearance.select(palette
      ? { ...identity, palette: value, colors: undefined }
      : { ...identity, variants: { ...identity.variants, [axis]: value } });
  }
  return (
    <Field orientation="horizontal" className="gap-2" data-disabled={disabled}>
      <FieldLabel htmlFor={`choice-${axis}`}>{label(axis)}</FieldLabel>
      <NativeSelect className="min-w-24 flex-1" id={`choice-${axis}`} disabled={disabled}
        value={palette ? identity.palette : identity.variants[axis]} onChange={event => choose(event.target.value)}>
        {choices.map(value => <NativeSelectOption key={value} value={value}>{label(value)}</NativeSelectOption>)}
      </NativeSelect>
      {choices.length > 1 && <Button size="icon-sm" variant={locked ? "secondary" : "ghost"}
        title={`${locked ? "Unlock" : "Lock"} ${label(axis)} for rerolls`} aria-label={`Lock ${label(axis)}`}
        aria-pressed={locked} onClick={() => appearance.toggleLock(axis)}><Lock /></Button>}
    </Field>
  );
}

export function Inspector() {
  const { definition, identity, appearance } = useControls();
  return (
    <aside aria-label="Inspector" className="flex flex-col gap-5 p-5 lg:max-h-[calc(100dvh-3.5rem)] lg:overflow-y-auto lg:border-l">
      <h2 className="flex items-center gap-2 font-semibold"><SlidersHorizontal className="size-4" />Inspector</h2>
      <FieldGroup className="gap-3">
        <Field className="gap-2">
          <FieldLabel htmlFor="identity-seed">Identity seed</FieldLabel>
          <Input id="identity-seed" placeholder="Style default" value={identity.seed}
            onChange={event => appearance.reroll(event.target.value)} />
        </Field>
        <Button variant="outline" onClick={() => appearance.reroll(crypto.randomUUID().slice(0, 8))}>
          <Shuffle data-icon="inline-start" />Reroll unlocked
        </Button>
      </FieldGroup>
      <BehaviorControls />
      <section className="flex flex-col gap-3 border-t pt-4">
        <Choice axis="palette" choices={Object.keys(definition.palettes)} />
        <dl className="flex flex-col gap-2">
          {Object.entries(identity.colors).map(([name, color]) => (
            <div key={name} className="flex items-center justify-between gap-3">
              <dt className="flex items-center gap-2">
                <span className="relative size-6 rounded-lg border focus-within:ring-2 focus-within:ring-ring"
                  style={{ backgroundColor: color }}>
                  <Input type="color" aria-label={`${label(name)} color`} value={color} disabled={definition.fixedColors}
                    title={definition.fixedColors ? "Fixed color" : `Edit ${label(name)}`}
                    className="absolute inset-0 size-full cursor-pointer opacity-0"
                    onChange={event => appearance.select({ ...identity, colors: { ...identity.colors, [name]: event.target.value } })} />
                </span>{label(name)}
              </dt>
              <dd className="font-mono text-xs uppercase text-muted-foreground">{color}</dd>
            </div>
          ))}
        </dl>
      </section>
      {appearance.error && <Alert variant="destructive">
        <AlertTitle>Preview unchanged</AlertTitle>
        <AlertDescription>{appearance.error}</AlertDescription>
      </Alert>}
      <FieldGroup className="gap-3 border-t pt-4">
        <h3 className="flex items-center gap-2 font-medium"><Layers className="size-4" />Parts</h3>
        {Object.entries(definition.variants).map(([axis, spec]) => (
          <Choice key={axis} axis={axis} choices={spec.choices} />
        ))}
        {definition.parts.filter(part => part.fixed).map(part => (
          <span key={part.id} className="flex items-center justify-between text-xs text-muted-foreground">
            {label(part.id)}<span className="flex items-center gap-1"><LockKeyhole className="size-3" />Fixed</span>
          </span>
        ))}
      </FieldGroup>
    </aside>
  );
}
