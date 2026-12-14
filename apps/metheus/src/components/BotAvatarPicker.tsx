import { Avatar, avatarPersonalities, matchesVariants, resolveIdentity, type AvatarIdentity } from "@metheus/avatar";
import { catalog as styles } from "@metheus/avatar/catalog";
import { catalog } from "@metheus/brand-avatars/catalog";
import { memo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { ChevronDownIcon, CircleAlertIcon, RefreshCwIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { supportsBotAvatars } from "../lib/agentDaemon.ts";
import { setAboutOpen } from "../lib/appUiStore.ts";
import { subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { catalogs, translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { botAvatarInteraction, useBotAvatarMotion } from "./BotAvatar.tsx";

const generatedStyles = Array.from(styles.values());

export function useBotAvatarSupport(scope: ConnectionScope) {
  return useSyncExternalStore(subscribeDaemonHealthProtocol, () => supportsBotAvatars(scope));
}

export function AvatarUpdateRequired() {
  const { locale } = useDisplayLanguage();
  return <Alert>
    <CircleAlertIcon />
    <AlertDescription className="flex flex-col gap-2">
      {translate(locale, "avatar.updateRequired")}
      <Button type="button" size="sm" variant="outline" className="w-fit" aria-haspopup="dialog"
        onClick={() => setAboutOpen(true)}>{translate(locale, "connection.upgrade.daemonTitle")}</Button>
    </AlertDescription>
  </Alert>;
}

export function newAvatarDraft() {
  const style = generatedStyles[Math.floor(Math.random() * generatedStyles.length)]!;
  return resolveIdentity(style, { seed: crypto.randomUUID() });
}

function Choice<Value extends string>({ id, label, value, items, disabled, select }: {
  id: string;
  label: string;
  value: Value;
  items: { value: Value; label: ReactNode; disabled?: boolean }[];
  disabled: boolean;
  select: (value: Value) => void;
}) {
  return <Field className="min-w-0 gap-1.5" data-disabled={disabled}>
    <FieldLabel htmlFor={id}>{label}</FieldLabel>
    <Select<Value> items={items} value={value} disabled={disabled} onValueChange={next => {
      if (next && next !== value) select(next);
    }}>
      <SelectTrigger id={id} className="w-full"><SelectValue className="min-w-0 overflow-hidden" /></SelectTrigger>
      <SelectContent>
        <SelectGroup>
          {items.map(item => <SelectItem key={item.value} value={item.value} disabled={item.disabled}>{item.label}</SelectItem>)}
        </SelectGroup>
      </SelectContent>
    </Select>
  </Field>;
}

export const BotAvatarPicker = memo(function BotAvatarPicker({ draft, onChange, disabled, idPrefix = "avatar" }: {
  idPrefix?: string;
  draft: AvatarIdentity;
  onChange: (draft: AvatarIdentity) => void;
  disabled: boolean;
}) {
  const { locale } = useDisplayLanguage();
  const motion = useBotAvatarMotion();
  const messages: Readonly<Record<string, string>> = catalogs[locale];
  const choice = (id: string) => messages[`avatar.choice.${id}`] ?? id;
  const styleLabel = (id: string) => messages[`avatar.style.${id}`] ?? id;
  const options = Array.from(catalog.keys(), value => ({ value, label: styleLabel(value) }));
  const definition = catalog.get(draft.style)!;
  const palettes = Object.entries(definition.palettes);
  const axes = Object.entries(definition.variants).filter(([, axis]) => axis.choices.length > 1);
  const previous = useRef(new Map<string, AvatarIdentity>());
  const [overrides, setOverrides] = useState<Record<string, AvatarIdentity["variants"]>>({});

  function conflicts(variants: AvatarIdentity["variants"]) {
    return definition.conflicts.filter(({ when }) => matchesVariants(variants, when));
  }

  function changePart(axis: string, value: string) {
    const explicit = { ...overrides[draft.style], [axis]: value };
    setOverrides({ ...overrides, [draft.style]: explicit });
    // Release only conflicting parts. Other saved choices may differ from today's seeded defaults.
    const variants = { ...draft.variants, [axis]: value };
    for (const { when } of conflicts(variants)) {
      for (const part of Object.keys(when)) {
        if (!Object.hasOwn(explicit, part)) delete variants[part];
      }
    }
    onChange(resolveIdentity(definition, { ...draft, variants }));
  }

  function changeStyle(style: string) {
    previous.current.set(draft.style, draft);
    const appearance = previous.current.get(style) ?? resolveIdentity(catalog.get(style)!, { seed: draft.seed });
    onChange({ ...appearance, personality: draft.personality });
  }

  return <div className="flex min-w-0 flex-col gap-2">
    <div className="flex items-center gap-3 @min-[21rem]/field-group:gap-4">
      <div className="flex shrink-0 flex-col items-center gap-2">
        <div className="rounded-2xl bg-muted p-2" role="img" aria-label={translate(locale, "avatar.preview", { style: styleLabel(draft.style) })}>
          <Avatar definition={definition} identity={draft} size={96} frame={{ pose: "idle" }} mode={motion}
            interaction={botAvatarInteraction} />
        </div>
        <Button type="button" variant="outline" size="sm" disabled={disabled} aria-label={translate(locale, "avatar.reroll")} onClick={() => {
          previous.current.clear();
          setOverrides({});
          onChange({ ...newAvatarDraft(), personality: draft.personality });
        }}>
          <RefreshCwIcon data-icon="inline-start" /><span className="hidden @min-[21rem]/field-group:inline">{translate(locale, "avatar.reroll")}</span>
        </Button>
      </div>
      <FieldGroup className="min-w-0 flex-1 gap-3">
        <Choice id={`${idPrefix}-style`} label={translate(locale, "avatar.style")} value={draft.style} disabled={disabled}
          items={options} select={changeStyle} />
        {!definition.fixedColors && palettes.length > 1 && <Choice id={`${idPrefix}-palette`} label={translate(locale, "avatar.palette")}
          value={draft.palette} disabled={disabled} items={palettes.map(([value, colors]) => ({ value, label: <>
            <span aria-hidden="true" className="flex shrink-0 items-center gap-0.5 @max-[10rem]/field-group:*:not-first:hidden">
              {Object.entries(colors).slice(0, 3).map(([key, color]) => <span key={key} style={{ backgroundColor: color }}
                className="size-3 rounded-full ring-1 ring-border" />)}
            </span>
            <span className="truncate">{choice(value)}</span>
          </> }))} select={palette => onChange(resolveIdentity(definition, {
            seed: draft.seed, palette, variants: draft.variants, personality: draft.personality,
          }))} />}
        <Choice id={`${idPrefix}-personality`} label={translate(locale, "avatar.personality")} value={draft.personality} disabled={disabled}
          items={avatarPersonalities.map(value => ({ value, label: translate(locale, `avatar.personality.${value}`) }))}
          select={personality => onChange({ ...draft, personality })} />
      </FieldGroup>
    </div>
    {axes.length > 0 && <Collapsible disabled={disabled}>
      <CollapsibleTrigger render={<Button type="button" size="sm" variant="ghost" className="group w-full justify-between" />}>
        {translate(locale, "avatar.details")}
        <ChevronDownIcon data-icon="inline-end" className="group-aria-expanded:rotate-180" />
      </CollapsibleTrigger>
      <CollapsibleContent>
        <FieldGroup className="grid grid-cols-2 gap-3 pt-2 @min-[23rem]/field-group:has-[>:last-child:nth-child(3)]:grid-cols-3">
          {axes.map(([axis, spec]) => <Choice key={axis} id={`${idPrefix}-${axis}`} label={choice(axis)} value={draft.variants[axis]!}
            disabled={disabled} items={spec.choices.map(value => ({
              value, label: choice(value), disabled: conflicts({ ...overrides[draft.style], [axis]: value }).length > 0,
            }))} select={value => changePart(axis, value)} />)}
        </FieldGroup>
      </CollapsibleContent>
    </Collapsible>}
  </div>;
});
