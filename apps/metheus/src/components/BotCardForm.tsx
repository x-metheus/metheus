import { createContext, useContext, useId, useState } from "react";
import type { ReactA2uiComponentProps } from "@a2ui/react";
import { Checkbox } from "@/components/ui/checkbox";
import { Field, FieldDescription, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Slider } from "@/components/ui/slider";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { BotCardValue } from "../lib/agentDaemon.ts";
import { datetimeType, displayedDate, initialFieldValue, wallClockTimestamp, type BotCardFieldKind } from "../lib/botCardActions.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../lib/i18n/locale.ts";

type FormState = {
  conflicts: ReadonlySet<string>;
  data: Record<string, unknown>;
  value: (id: string, itemKey?: string) => BotCardValue | undefined;
  setValue: (id: string, itemKey: string | undefined, value: BotCardValue) => void;
  disabled: (id: string, itemKey?: string) => boolean;
};
export const BotCardForm = createContext<FormState | null>(null);

type FieldProps = {
  id: string;
  itemKey: string | undefined;
  kind: BotCardFieldKind;
  props: Record<string, unknown>;
  properties: Record<string, unknown>;
  accessibilityRef: ReactA2uiComponentProps<unknown>["accessibilityRef"];
  helpId: string | undefined;
  errorId: string | undefined;
};

export function displayFieldValue(locale: Locale, value: unknown) {
  return typeof value === "number" ? new Intl.NumberFormat(locale, { maximumSignificantDigits: 17 }).format(value) : String(value);
}

function formatDateField(locale: Locale, value: string, type: ReturnType<typeof datetimeType>) {
  if (!value) return;
  const timestamp = wallClockTimestamp(value, type);
  if (!Number.isFinite(timestamp)) return;
  return new Intl.DateTimeFormat(locale, {
    ...(type !== "time" && { dateStyle: "long" }),
    ...(type !== "date" && { timeStyle: "short" }),
    timeZone: "UTC",
  }).format(timestamp);
}

export function BotCardField({ id, itemKey, kind, props, properties, accessibilityRef, helpId, errorId }: FieldProps) {
  const { locale } = useDisplayLanguage();
  const form = useContext(BotCardForm);
  const inputId = useId();
  if (!form) return null;
  const value = form.value(id, itemKey) ?? initialFieldValue(properties, form.data);
  const change = (value: BotCardValue) => form.setValue(id, itemKey, value);
  const disabled = form.disabled(id, itemKey);
  const label = typeof props.label === "string" && props.label.trim() ? props.label : undefined;
  const text = typeof value === "string" ? value : "";
  const describedBy = [helpId, errorId].filter(Boolean).join(" ") || undefined;
  const validation = { "aria-invalid": errorId ? true : undefined, "aria-describedby": describedBy };
  const common = { id: inputId, ref: accessibilityRef, disabled, ...validation };

  switch (kind) {
    case "TextField": {
      const input = { ...common, value: text, placeholder: typeof props.placeholder === "string" ? props.placeholder : undefined };
      return <Field data-invalid={validation["aria-invalid"]}>
        <FieldLabel htmlFor={inputId}>{label ?? translate(locale, "conversation.card.text")}</FieldLabel>
        {props.variant === "longText" ? <Textarea {...input} onInput={event => change(event.currentTarget.value)} />
          : <Input {...input} inputMode={props.variant === "number" ? "decimal" : undefined} onInput={event => change(event.currentTarget.value)} />}
      </Field>;
    }
    case "CheckBox":
      return <Field orientation="horizontal" data-invalid={validation["aria-invalid"]}>
        <Checkbox {...common} checked={value === true} onCheckedChange={change} />
        <FieldLabel htmlFor={inputId}>{label ?? translate(locale, "conversation.card.checkBox")}</FieldLabel>
      </Field>;
    case "ChoicePicker":
      return <CardChoices id={inputId} accessibilityRef={accessibilityRef} label={label ?? translate(locale, "conversation.card.choices")} disabled={disabled} validation={validation}
        props={props} selected={Array.isArray(value) ? value : []} change={change} />;
    case "Slider": {
      const min = typeof props.min === "number" ? props.min : 0;
      const max = props.max as number;
      // Base UI uses a step for pointer and keyboard interaction, including continuous sliders.
      const step = (max - min) / (typeof props.steps === "number" ? props.steps : 1000);
      const thumbLabel = label ?? translate(locale, "conversation.card.value");
      return <Field data-invalid={validation["aria-invalid"]}>
        <FieldLabel>{thumbLabel}{typeof value === "number" ? ` (${displayFieldValue(locale, value)})` : ""}</FieldLabel>
        <Slider {...validation} thumbInputRef={accessibilityRef} thumbLabel={thumbLabel} locale={locale} disabled={disabled} min={min} max={max} step={step}
          value={[typeof value === "number" ? value : min]} onValueChange={next => {
            if (Array.isArray(next) && next[0] !== undefined) change(next[0]);
          }} />
      </Field>;
    }
    case "DateTimeInput": {
      const type = datetimeType(props);
      const min = typeof props.min === "string" ? displayedDate(props.min, type) : undefined;
      const max = typeof props.max === "string" ? displayedDate(props.max, type) : undefined;
      const date = displayedDate(text, type);
      const formatted = formatDateField(locale, text, type);
      const dateId = `${inputId}-formatted`;
      const labelKey = type === "time" ? "conversation.card.time" : type === "date" ? "conversation.card.date" : "conversation.card.dateTime";
      return <Field data-invalid={validation["aria-invalid"]}>
        <FieldLabel htmlFor={inputId}>{label ?? translate(locale, labelKey)}</FieldLabel>
        <Input {...common} type={type} min={min} max={max} step={type === "date" ? undefined : "any"}
          className="focus-within:border-ring focus-within:ring-3 focus-within:ring-ring/50"
          lang={locale} aria-describedby={formatted ? [dateId, describedBy].filter(Boolean).join(" ") : describedBy}
          value={date} onInput={event => change(event.currentTarget.value)} />
        {formatted && <FieldDescription id={dateId}><time dateTime={date}>{formatted}</time></FieldDescription>}
      </Field>;
    }
  }
}

function CardChoices({ id, accessibilityRef, label, disabled, validation, props, selected, change }: {
  accessibilityRef: FieldProps["accessibilityRef"];
  id: string;
  label: string;
  disabled: boolean;
  validation: { "aria-invalid": boolean | undefined; "aria-describedby": string | undefined };
  props: Record<string, unknown>;
  selected: string[];
  change: (value: string[]) => void;
}) {
  const { locale } = useDisplayLanguage();
  const [query, setQuery] = useState("");
  const multiple = props.variant === "multipleSelection";
  const options = (props.options as { label: unknown; value: string }[]).map(option => ({
    value: option.value, label: typeof option.label === "string" && option.label.trim() ? option.label : option.value,
  })).filter(option => option.label.toLowerCase().includes(query.trim().toLowerCase()));
  const toggle = (value: string, checked: boolean) => {
    change(checked ? (multiple ? [...selected, value] : [value]) : selected.filter(option => option !== value));
  };
  return <FieldSet ref={accessibilityRef} className="min-w-0 gap-3" disabled={disabled} data-invalid={validation["aria-invalid"]} {...validation}>
    <FieldLegend id={id} variant="label" className="mb-0 max-w-full">{label}</FieldLegend>
    {props.filterable === true && <Input type="search" aria-label={translate(locale, "conversation.card.filter", { label })} value={query}
      onInput={event => setQuery(event.currentTarget.value)} />}
    {props.displayStyle === "chips" ? <ToggleGroup aria-labelledby={id} className="max-w-full flex-wrap" variant="outline"
      multiple={multiple} value={selected} onValueChange={change} disabled={disabled}>
      {options.map(option => <ToggleGroupItem key={option.value} value={option.value}
        className="h-auto min-h-8 max-w-full whitespace-normal wrap-anywhere">{option.label}</ToggleGroupItem>)}
    </ToggleGroup> : <FieldGroup className="gap-3">
      {options.map((option, index) => <Field orientation="horizontal" key={option.value}>
        <Checkbox id={`${id}-${index}`} checked={selected.includes(option.value)} disabled={disabled}
          onCheckedChange={checked => toggle(option.value, checked)} />
        <FieldLabel htmlFor={`${id}-${index}`} className="font-normal">{option.label}</FieldLabel>
      </Field>)}
    </FieldGroup>}
  </FieldSet>;
}
