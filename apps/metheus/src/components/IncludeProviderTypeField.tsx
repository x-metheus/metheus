import { useId } from "react";
import { Checkbox } from "@/components/ui/checkbox";
import { Field, FieldLabel } from "@/components/ui/field";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function IncludeProviderTypeField({ checked, disabled, onCheckedChange }: {
  checked: boolean;
  disabled: boolean;
  onCheckedChange: (checked: boolean) => void;
}) {
  const { locale } = useDisplayLanguage();
  const id = useId();
  const labelId = `${id}-label`;
  return <Field orientation="horizontal" data-disabled={disabled || undefined}>
    <Checkbox id={id} aria-labelledby={labelId} checked={checked} disabled={disabled} onCheckedChange={onCheckedChange} />
    <FieldLabel htmlFor={id} id={labelId}>{translate(locale, "diagnostics.includeProviderType")}</FieldLabel>
  </Field>;
}
