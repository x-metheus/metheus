import { avatarEmotions, avatarPersonalities } from "@metheus/avatar";
import { Activity, MousePointer2 } from "lucide-react";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { useControls } from "./controls";

const motions = { blink: "Blink", gaze: "Gaze", breathing: "Breathing" } as const;
const reactions = { trackPointer: "Track", hover: "Hover", press: "Press" } as const;

export function BehaviorControls() {
  const { identity, appearance, controls, update } = useControls();
  const { behavior, behaviorSeed, emotion, interaction } = controls;
  return (
    <FieldGroup className="gap-3 border-t pt-4">
      <h3 className="flex items-center gap-2 font-medium"><Activity className="size-4" />Behavior</h3>
      <Field orientation="horizontal">
        <FieldLabel htmlFor="personality">Personality</FieldLabel>
        <NativeSelect id="personality" value={identity.personality} onChange={event => {
          const personality = avatarPersonalities.find(item => item === event.target.value);
          if (personality) appearance.select({ ...identity, personality });
        }}>
          {avatarPersonalities.map(value => <NativeSelectOption key={value} value={value}>
            {value.charAt(0).toUpperCase() + value.slice(1)}
          </NativeSelectOption>)}
        </NativeSelect>
      </Field>
      <Field orientation="horizontal">
        <FieldLabel htmlFor="emotion">Emotion</FieldLabel>
        <NativeSelect id="emotion" value={emotion ?? "auto"} onChange={event =>
          update({ emotion: avatarEmotions.find(item => item === event.target.value) })}>
          <NativeSelectOption value="auto">Automatic</NativeSelectOption>
          {avatarEmotions.map(value => <NativeSelectOption key={value} value={value}>
            {value.charAt(0).toUpperCase() + value.slice(1)}
          </NativeSelectOption>)}
        </NativeSelect>
      </Field>
      <Field className="gap-2">
        <FieldLabel htmlFor="behavior-seed">Behavior seed</FieldLabel>
        <Input id="behavior-seed" value={behaviorSeed} onChange={event => update({ behaviorSeed: event.target.value })} />
      </Field>
      <ToggleGroup multiple aria-label="Spontaneous movement" variant="outline" size="sm" spacing={0}
        value={(Object.keys(motions) as (keyof typeof motions)[]).filter(key => behavior[key] !== false)}
        onValueChange={values => update({ behavior: {
          blink: values.includes("blink"), gaze: values.includes("gaze"), breathing: values.includes("breathing"),
        } })}>
        {Object.entries(motions).map(([key, label]) => <ToggleGroupItem key={key} value={key}>{label}</ToggleGroupItem>)}
      </ToggleGroup>
      <h3 className="flex items-center gap-2 font-medium"><MousePointer2 className="size-4" />Pointer reactions</h3>
      <ToggleGroup multiple aria-label="Pointer reactions" variant="outline" size="sm" spacing={0}
        value={(Object.keys(reactions) as (keyof typeof reactions)[]).filter(key => interaction[key])}
        onValueChange={values => update({ interaction: {
          trackPointer: values.includes("trackPointer"), hover: values.includes("hover"), press: values.includes("press"),
        } })}>
        {Object.entries(reactions).map(([key, label]) => <ToggleGroupItem key={key} value={key}
          aria-label={key === "trackPointer" ? "Track pointer" : label}>{label}</ToggleGroupItem>)}
      </ToggleGroup>
      <p className="text-xs text-muted-foreground">Try these on the main preview. Requests and errors take priority.</p>
    </FieldGroup>
  );
}
