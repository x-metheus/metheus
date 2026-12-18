import type { AvatarFrame, AvatarIdentity } from "@metheus/avatar";
import { useEffect, useRef, useState, type RefObject } from "react";
import { PencilIcon, Trash2Icon, XIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Field, FieldContent, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Sidebar } from "@/components/ui/sidebar";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useIsMobile } from "@/hooks/use-mobile";
import type { AgentBot, BotUpdate } from "../lib/agentDaemon.ts";
import { closeBotDetails, setBotAction, type BotDetailsState } from "../lib/appUiStore.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { BotAvatar, botAppearance } from "./BotAvatar.tsx";
import { AvatarUpdateRequired, BotAvatarPicker, useBotAvatarSupport } from "./BotAvatarPicker.tsx";
import { BotNameField, useBotUpdate, type BotEdits } from "./BotEditor.tsx";
import { BotLibrary } from "./BotLibrary.tsx";
import { BotScreen } from "./BotScreen.tsx";
import { nameDraft } from "./NameDialog.tsx";
import { ScheduledTasks } from "./ScheduledTasks.tsx";
import { TitlebarDragRegion } from "./TitlebarDragRegion.tsx";

type Draft = { name: string; original: string } | { avatar: AvatarIdentity };

export function BotDetails({ scope, bot, avatarFrame, details, openDetails, trigger, edits, renamingInSidebar = false, save, reload }: {
  details: BotDetailsState;
  openDetails: (tab?: BotDetailsState["tab"]) => void;
  renamingInSidebar?: boolean;
  edits: BotEdits;
  trigger?: RefObject<HTMLButtonElement | null>;
  scope: ConnectionScope;
  bot: AgentBot;
  avatarFrame?: AvatarFrame | undefined;
  save: (patch: BotUpdate) => Promise<void>;
  reload: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const open = details.botId === bot.id;
  // Below lg, keeping both sidebars inline leaves too little space for chat.
  const isMobile = useIsMobile(1024);
  const avatarButton = useRef<HTMLButtonElement>(null);
  const avatarSupported = useBotAvatarSupport(scope);
  const [localDraft, setDraft] = useState<Draft>();
  const editor = useBotUpdate(edits, renamingInSidebar ? undefined : bot.id, save, reload, () => {
    setDraft(undefined);
    if (avatar) avatarButton.current?.focus();
  });
  const { busy, notice, commit, closeEditor, reset, submitted } = editor;
  const draft = localDraft ?? (submitted?.name !== undefined ? { name: submitted.name, original: bot.name }
    : submitted?.avatar ? { avatar: submitted.avatar } : undefined);
  const avatar = draft && "avatar" in draft ? draft.avatar : undefined;
  const renameDraft = draft && "name" in draft ? draft : undefined;

  // Base UI skips onValueChange when the user chooses the active tab again.
  function tabProps(value: BotDetailsState["tab"]) {
    return { value, onClick: () => { if (value === details.tab) openDetails(value); } };
  }

  function changeOpen(next: boolean) {
    if (next) openDetails();
    else editor.dismiss(() => closeBotDetails(details));
  }

  useEffect(() => {
    if (!open) setDraft(undefined);
  }, [open]);

  function rename() {
    reset();
    setDraft({ name: bot.name, original: bot.name });
  }

  const title = translate(locale, "botScreen.drawer");
  const content = <aside id="scheduled-tasks" aria-label={title} className="relative flex h-full flex-col bg-background outline-none">
    <TitlebarDragRegion />
    <Button variant="ghost" size="icon" className="absolute top-3 right-3" aria-label={translate(locale, "botScreen.close")}
      onClick={() => changeOpen(false)}><XIcon /></Button>
    <div className="flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto px-5 pt-10 pb-6 sm:px-6">
      <header className="flex flex-col items-center gap-3">
        <Button ref={avatarButton} variant="ghost" className="relative size-20 p-0 enabled:[&>svg]:pointer-events-auto" disabled={busy || !!renameDraft}
          aria-label={translate(locale, "avatar.edit")} aria-expanded={!!avatar} aria-controls={avatar ? "avatar-editor" : undefined}
          onClick={() => {
            if (avatar) return closeEditor();
            reset();
            setDraft({ avatar: botAppearance(bot.id, bot.avatar).identity });
          }}>
          <BotAvatar botId={bot.id} avatar={avatarSupported && avatar ? avatar : bot.avatar} size={80} frame={avatarFrame} interactive />
          <span className="absolute -right-1 -bottom-1 rounded-full border bg-background p-1 opacity-0 shadow-sm transition-opacity group-hover/button:opacity-100 group-focus-visible/button:opacity-100">
            <PencilIcon />
          </span>
        </Button>
        {!renameDraft ? <h1 className="max-w-full" title={bot.name}>
          <Button variant="ghost" className="relative h-9 max-w-full cursor-text px-8" disabled={busy || !!avatar}
            title={translate(locale, "conversation.nav.renameBot")} onDoubleClick={rename}
            onClick={event => { if (event.detail === 0) rename(); }}>
            <span className="truncate text-lg font-semibold">{bot.name}</span>
            <span aria-hidden="true" className="absolute right-2.5 text-muted-foreground opacity-0 transition-opacity group-hover/button:opacity-100 group-focus-visible/button:opacity-100">
              <PencilIcon />
            </span>
          </Button>
        </h1> : <BotNameField editor={editor} id="drawer-bot-name" blur="save"
          draft={nameDraft({ ...renameDraft, latest: bot.name, change: name => { reset(); setDraft({ ...renameDraft, name }); } })}
          className="h-9 w-auto min-w-24 max-w-full field-sizing-content text-center" />}
      </header>
      {avatar && <FieldGroup id="avatar-editor" className="shrink-0 gap-3 border-b border-sidebar-border pb-5">
        {avatarSupported ? <BotAvatarPicker idPrefix="drawer-avatar" draft={avatar} disabled={busy}
          onChange={avatar => { reset(); setDraft({ avatar }); }} /> : <AvatarUpdateRequired />}
        {notice}
        <div className="flex flex-wrap justify-end gap-2">
          <Button variant="outline" size="sm" disabled={busy} onClick={closeEditor}>{translate(locale, "conversation.cancel")}</Button>
          {avatarSupported && <Button size="sm" disabled={busy} onClick={() => commit({ avatar })}>
            {busy && <Spinner data-icon="inline-start" />}{translate(locale, "conversation.nav.saveChanges")}
          </Button>}
        </div>
      </FieldGroup>}
      {!draft && notice}
      <Tabs className="flex-1 gap-6" value={details.tab} onValueChange={value => {
        if (value === "overview" || value === "library" || value === "settings") openDetails(value);
      }}>
        <TabsList className="shrink-0 self-center" aria-label={translate(locale, "botScreen.drawer")}>
          <TabsTrigger className="px-3" {...tabProps("overview")}>{translate(locale, "conversation.nav.overview")}</TabsTrigger>
          <TabsTrigger className="px-3" {...tabProps("library")}>{translate(locale, "library.title")}</TabsTrigger>
          <TabsTrigger className="px-3" {...tabProps("settings")}>{translate(locale, "settings.title")}</TabsTrigger>
        </TabsList>
        <TabsContent value="overview" className="flex flex-col gap-4">
          <h2 className="text-sm font-semibold">{translate(locale, "botScreen.title")}</h2>
          <BotScreen key={JSON.stringify([scope.expectedOrigin, scope.connectionGeneration, bot.id])} scope={scope} botId={bot.id} />
          <ScheduledTasks scope={scope} botId={bot.id} />
        </TabsContent>
        <TabsContent value="library">
          {open && <BotLibrary key={JSON.stringify([scope.expectedOrigin, scope.connectionGeneration, bot.id])} scope={scope} botId={bot.id} />}
        </TabsContent>
        <TabsContent value="settings" className="flex flex-col gap-4">
          <Field orientation="horizontal" data-disabled={busy || !!draft}>
            <FieldContent>
              <FieldLabel htmlFor="bot-autonomous-tasks">{translate(locale, "conversation.nav.allowAutonomousTaskCreation")}</FieldLabel>
              <FieldDescription id="bot-autonomous-tasks-description">{translate(locale, "conversation.nav.allowAutonomousTaskCreationHint")}</FieldDescription>
            </FieldContent>
            <Switch id="bot-autonomous-tasks" aria-describedby="bot-autonomous-tasks-description"
              checked={bot.allowAutonomousTaskCreation ?? true} disabled={busy || !!draft}
              nativeButton render={<button type="button" />}
              onCheckedChange={allowAutonomousTaskCreation => commit({ allowAutonomousTaskCreation })} />
          </Field>
          <Button variant="destructive" className="mt-auto" disabled={busy || !!draft} onClick={() => setBotAction({ kind: "delete", bot })}>
            <Trash2Icon data-icon="inline-start" />{translate(locale, "conversation.nav.deleteBot")}
          </Button>
        </TabsContent>
      </Tabs>
    </div>
  </aside>;

  return <Sidebar side="right" collapsible="offcanvas" open={open} onOpenChange={changeOpen}
    isMobile={isMobile} finalFocus={trigger} mobileTitle={title} mobileDescription={bot.name}>
    {content}
  </Sidebar>;
}
