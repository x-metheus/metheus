import { createContext, useContext, useId, useState } from "react";
import { Checkbox } from "@/components/ui/checkbox";
import { Field, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Slider } from "@/components/ui/slider";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { BotCardValue } from "../lib/agentDaemon.ts";
import { datetimeType, displayedDate, initialFieldValue, type BotCardFieldKind } from "../lib/botCardActions.ts";

type FormState = {
  data: Record<string, unknown>;
  value: (id: string, itemIndex?: number) => BotCardValue | undefined;
  setValue: (id: string, itemIndex: number | undefined, value: BotCardValue) => void;
  disabled: boolean;
};
export const BotCardForm = createContext<FormState | null>(null);

type FieldProps = {
  id: string;
  itemIndex: number | undefined;
  kind: BotCardFieldKind;
  props: Record<string, unknown>;
  properties: Record<string, unknown>;
  errorId: string | undefined;
};

export function BotCardField({ id, itemIndex, kind, props, properties, errorId }: FieldProps) {
  const form = useContext(BotCardForm);
  const inputId = useId();
  if (!form) return null;
  const value = form.value(id, itemIndex) ?? initialFieldValue(properties, form.data);
  const change = (value: BotCardValue) => form.setValue(id, itemIndex, value);
  const disabled = form.disabled;
  const label = typeof props.label === "string" && props.label.trim() ? props.label : undefined;
  const text = typeof value === "string" ? value : "";
  const validation = { "aria-invalid": errorId ? true : undefined, "aria-describedby": errorId };
  const common = { id: inputId, disabled, ...validation };

  switch (kind) {
    case "TextField": {
      const input = { ...common, value: text, placeholder: typeof props.placeholder === "string" ? props.placeholder : undefined };
      return <Field>
        <FieldLabel htmlFor={inputId}>{label ?? "Text"}</FieldLabel>
        {props.variant === "longText" ? <Textarea {...input} onInput={event => change(event.currentTarget.value)} />
          : <Input {...input} inputMode={props.variant === "number" ? "decimal" : undefined} onInput={event => change(event.currentTarget.value)} />}
      </Field>;
    }
    case "CheckBox":
      return <Field orientation="horizontal">
        <Checkbox {...common} checked={value === true} onCheckedChange={change} />
        <FieldLabel htmlFor={inputId}>{label ?? "Check box"}</FieldLabel>
      </Field>;
    case "ChoicePicker":
      return <CardChoices id={inputId} label={label ?? "Choices"} disabled={disabled} validation={validation}
        props={props} selected={Array.isArray(value) ? value : []} change={change} />;
    case "Slider": {
      const min = typeof props.min === "number" ? props.min : 0;
      const max = props.max as number;
      // Base UI uses a step for pointer and keyboard interaction, including continuous sliders.
      const step = (max - min) / (typeof props.steps === "number" ? props.steps : 1000);
      return <Field>
        <FieldLabel>{label ?? "Value"}{typeof value === "number" ? ` (${value})` : ""}</FieldLabel>
        <Slider {...validation} thumbLabel={label ?? "Value"} disabled={disabled} min={min} max={max} step={step}
          value={[typeof value === "number" ? value : min]} onValueChange={next => {
            if (Array.isArray(next) && next[0] !== undefined) change(next[0]);
          }} />
      </Field>;
    }
    case "DateTimeInput": {
      const type = datetimeType(props);
      const min = typeof props.min === "string" ? displayedDate(props.min, type) : undefined;
      const max = typeof props.max === "string" ? displayedDate(props.max, type) : undefined;
      return <Field>
        <FieldLabel htmlFor={inputId}>{label ?? (type === "time" ? "Time" : type === "date" ? "Date" : "Date and time")}</FieldLabel>
        <Input {...common} type={type} min={min} max={max} step={type === "date" ? undefined : "any"}
          value={displayedDate(text, type)} onInput={event => change(event.currentTarget.value)} />
      </Field>;
    }
  }
}

function CardChoices({ id, label, disabled, validation, props, selected, change }: {
  id: string;
  label: string;
  disabled: boolean;
  validation: { "aria-invalid": boolean | undefined; "aria-describedby": string | undefined };
  props: Record<string, unknown>;
  selected: string[];
  change: (value: string[]) => void;
}) {
  const [query, setQuery] = useState("");
  const multiple = props.variant === "multipleSelection";
  const options = (props.options as { label: unknown; value: string }[]).map(option => ({
    value: option.value, label: typeof option.label === "string" && option.label.trim() ? option.label : option.value,
  })).filter(option => option.label.toLowerCase().includes(query.trim().toLowerCase()));
  const toggle = (value: string, checked: boolean) => {
    change(checked ? (multiple ? [...selected, value] : [value]) : selected.filter(option => option !== value));
  };
  return <FieldSet disabled={disabled} {...validation}>
    <FieldLegend id={id} variant="label">{label}</FieldLegend>
    {props.filterable === true && <Input type="search" aria-label={`Filter ${label}`} value={query}
      onInput={event => setQuery(event.currentTarget.value)} />}
    {props.displayStyle === "chips" ? <ToggleGroup aria-labelledby={id} className="flex-wrap" variant="outline"
      multiple={multiple} value={selected} onValueChange={change} disabled={disabled}>
      {options.map(option => <ToggleGroupItem key={option.value} value={option.value}>{option.label}</ToggleGroupItem>)}
    </ToggleGroup> : <FieldGroup className="gap-3">
      {options.map((option, index) => <Field orientation="horizontal" key={option.value}>
        <Checkbox id={`${id}-${index}`} checked={selected.includes(option.value)} disabled={disabled}
          onCheckedChange={checked => toggle(option.value, checked)} />
        <FieldLabel htmlFor={`${id}-${index}`} className="font-normal">{option.label}</FieldLabel>
      </Field>)}
    </FieldGroup>}
  </FieldSet>;
}
