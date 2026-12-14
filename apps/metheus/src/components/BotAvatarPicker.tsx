import { Avatar, resolveIdentity, type AvatarIdentity } from "@metheus/avatar";
import { catalog as styles } from "@metheus/avatar/catalog";
import { catalog } from "@metheus/brand-avatars/catalog";
import { RefreshCwIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

const options = Array.from(catalog.values(), ({ id, name }) => ({ value: id, label: name }));
const generatedStyles = Array.from(styles.values());

export function newAvatarDraft() {
  const style = generatedStyles[Math.floor(Math.random() * generatedStyles.length)]!;
  return resolveIdentity(style, { seed: crypto.randomUUID() });
}

export function BotAvatarPicker({ draft, onChange, disabled }: {
  draft: AvatarIdentity;
  onChange: (draft: AvatarIdentity) => void;
  disabled: boolean;
}) {
  const { locale } = useDisplayLanguage();
  const definition = catalog.get(draft.style)!;
  return <div className="flex items-center gap-4">
    <div className="shrink-0 rounded-2xl bg-muted p-2" role="img" aria-label={translate(locale, "avatar.preview", { style: definition.name })}>
      <Avatar definition={definition} identity={draft} size={96} />
    </div>
    <div className="flex min-w-0 flex-1 flex-col gap-2">
      <Field data-disabled={disabled}>
        <FieldLabel htmlFor="avatar-style">{translate(locale, "avatar.style")}</FieldLabel>
        <Select items={options} value={draft.style} disabled={disabled} onValueChange={style => {
          if (style && style !== draft.style) onChange(resolveIdentity(catalog.get(style)!, { seed: draft.seed }));
        }}>
          <SelectTrigger id="avatar-style" className="w-full"><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectGroup>
              {options.map(({ value, label }) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
            </SelectGroup>
          </SelectContent>
        </Select>
      </Field>
      <Button type="button" variant="outline" size="sm" disabled={disabled} onClick={() => onChange(newAvatarDraft())}>
        <RefreshCwIcon data-icon="inline-start" />{translate(locale, "avatar.reroll")}
      </Button>
    </div>
  </div>;
}
