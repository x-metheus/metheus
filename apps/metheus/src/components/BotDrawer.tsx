import type { AvatarFrame, AvatarIdentity } from "@metheus/avatar";
import { useMutation } from "@tanstack/react-query";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import { PencilIcon, Trash2Icon, XIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Field, FieldContent, FieldDescription, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import type { AgentBot, BotUpdate } from "../lib/agentDaemon.ts";
import { setBotAction, setBotDrawerTab, useAppUi } from "../lib/appUiStore.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemField, problemFromError, ProblemError } from "../lib/problems.ts";
import { useMutationGuard } from "../lib/useMutationGuard.ts";
import { BotAvatar, botAppearance } from "./BotAvatar.tsx";
import { AvatarUpdateRequired, BotAvatarPicker, useBotAvatarSupport } from "./BotAvatarPicker.tsx";
import { BotScreen } from "./BotScreen.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { ScheduledTasks } from "./ScheduledTasks.tsx";

type Draft = { name: string; originalName: string } | { avatar: AvatarIdentity };

function useDrawerDismiss(onDismiss: () => void) {
  const drawer = useRef<HTMLElement>(null);
  const dismiss = useEffectEvent(onDismiss);
  useEffect(() => {
    drawer.current?.focus();
    // A picker or confirmation rendered in a portal owns its own dismissal.
    const overlayOpen = () => document.querySelector('[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]');
    function escape(event: KeyboardEvent) {
      if (event.key === "Escape" && !event.defaultPrevented && !event.isComposing && !overlayOpen()) dismiss();
    }
    function outside(event: MouseEvent) {
      if (drawer.current && !event.composedPath().includes(drawer.current) && !overlayOpen()) dismiss();
    }
    window.addEventListener("keydown", escape);
    document.addEventListener("click", outside, true);
    return () => {
      window.removeEventListener("keydown", escape);
      document.removeEventListener("click", outside, true);
    };
  }, []);
  return drawer;
}

export function BotDrawer({ scope, bot, avatarFrame, save, reload }: {
  scope: ConnectionScope;
  bot: AgentBot;
  avatarFrame?: AvatarFrame | undefined;
  save: (patch: BotUpdate) => Promise<void>;
  reload: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const tab = useAppUi(state => state.botDrawerTab ?? "overview");
  const dismissAfterSave = useRef(false);
  const drawer = useDrawerDismiss(dismiss);
  const avatarButton = useRef<HTMLButtonElement>(null);
  const avatarSupported = useBotAvatarSupport(scope);
  const [draft, setDraft] = useState<Draft>();
  const avatar = draft && "avatar" in draft ? draft.avatar : undefined;
  const renameDraft = draft && "name" in draft ? draft : undefined;
  const write = useMutationGuard();
  const update = useMutation({
    networkMode: "always",
    mutationFn: (patch: BotUpdate) => {
      if (patch.name === "") throw new ProblemError({ code: "bot_name_required", field: "name" });
      return save(patch);
    },
  });
  const busy = update.isPending;
  const error = update.isError ? problemFromError(update.error) : undefined;
  const nameProblem = problemField(error, "name", "drawer-bot-name");

  function dismiss() {
    // An outside click blurs the name input before the click reaches the document.
    // Keep the editor available for a retry if that write fails.
    if (write.isRunning()) dismissAfterSave.current = true;
    else setBotDrawerTab(undefined);
  }

  function closeEditor() {
    update.reset();
    setDraft(undefined);
    if (avatar) avatarButton.current?.focus();
  }

  function commit(patch: BotUpdate) {
    if (busy || write.isRunning()) return;
    // Blurring an untouched input must not undo a rename received while it was open.
    if (patch.name !== undefined && (patch.name === renameDraft?.originalName || patch.name === bot.name)) return closeEditor();
    void write.run(() => update.mutateAsync(patch, {
      onSuccess: () => {
        if (dismissAfterSave.current) setBotDrawerTab(undefined);
        else closeEditor();
      },
      onError: () => { dismissAfterSave.current = false; },
    }));
  }

  function rename() {
    update.reset();
    setDraft({ name: bot.name, originalName: bot.name });
  }

  const notice = error && !nameProblem.error && <ProblemDisplay problem={error} actions={{
    retry: () => { if (update.variables) commit(update.variables); },
    reload: () => { closeEditor(); reload(); },
  }} />;

  return <aside ref={drawer} tabIndex={-1} id="scheduled-tasks" aria-label={translate(locale, "botScreen.drawer")}
    className="relative flex h-full w-[clamp(23rem,30vw,32rem)] max-w-[calc(100%-3.5rem)] shrink-0 flex-col border-l border-sidebar-border bg-background outline-none max-lg:absolute max-lg:inset-y-0 max-lg:right-0 max-lg:z-20 max-lg:shadow-lg">
    <Button variant="ghost" size="icon" className="absolute top-3 right-3" aria-label={translate(locale, "botScreen.close")}
      onClick={dismiss}><XIcon /></Button>
    <div className="flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto px-5 pt-10 pb-6 sm:px-6">
      <header className="flex flex-col items-center gap-3">
        <Button ref={avatarButton} variant="ghost" className="relative size-20 p-0 enabled:[&>svg]:pointer-events-auto" disabled={busy || !!renameDraft}
          aria-label={translate(locale, "avatar.edit")} aria-expanded={!!avatar} aria-controls={avatar ? "avatar-editor" : undefined}
          onClick={() => {
            if (avatar) return closeEditor();
            update.reset();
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
        </h1> : <Field className="items-center *:w-auto" data-invalid={nameProblem.control["aria-invalid"]}>
          <Input id="drawer-bot-name" aria-label={translate(locale, "conversation.nav.botName")} autoFocus required
            className="h-9 min-w-24 max-w-full field-sizing-content text-center text-lg font-semibold md:text-lg"
            value={renameDraft.name} readOnly={busy} {...nameProblem.control} onFocus={event => event.currentTarget.select()}
            onChange={event => { update.reset(); setDraft({ ...renameDraft, name: event.target.value }); }}
            onBlur={() => { if (!error) commit({ name: renameDraft.name.trim() }); }}
            onKeyDown={event => {
              if (event.nativeEvent.isComposing || event.keyCode === 229) return;
              if (event.key === "Escape") {
                event.preventDefault();
                if (!busy) closeEditor();
              } else if (event.key === "Enter") {
                event.preventDefault();
                commit({ name: renameDraft.name.trim() });
              }
            }} />
          {nameProblem.error && <ProblemDisplay problem={nameProblem.error} variant="field" id={nameProblem.id} />}
        </Field>}
        {renameDraft && notice}
      </header>
      {avatar && <div id="avatar-editor" className="@container/field-group flex shrink-0 flex-col gap-3 border-b border-sidebar-border pb-5">
        {avatarSupported ? <BotAvatarPicker idPrefix="drawer-avatar" draft={avatar} disabled={busy}
          onChange={avatar => { update.reset(); setDraft({ avatar }); }} /> : <AvatarUpdateRequired />}
        {notice}
        <div className="flex flex-wrap justify-end gap-2">
          <Button variant="outline" size="sm" disabled={busy} onClick={closeEditor}>{translate(locale, "conversation.cancel")}</Button>
          {avatarSupported && <Button size="sm" disabled={busy} onClick={() => commit({ avatar })}>
            {busy && <Spinner data-icon="inline-start" />}{translate(locale, "conversation.nav.saveChanges")}
          </Button>}
        </div>
      </div>}
      <Tabs className="flex-1 gap-6" value={tab} onValueChange={value => setBotDrawerTab(value === "settings" ? "settings" : "overview")}>
        <TabsList className="shrink-0 self-center" aria-label={translate(locale, "botScreen.drawer")}>
          <TabsTrigger className="px-4" value="overview">{translate(locale, "conversation.nav.overview")}</TabsTrigger>
          <TabsTrigger className="px-4" value="settings">{translate(locale, "settings.title")}</TabsTrigger>
        </TabsList>
        <TabsContent value="overview" className="flex flex-col gap-4">
          <h2 className="text-sm font-semibold">{translate(locale, "botScreen.title")}</h2>
          <BotScreen key={JSON.stringify([scope.expectedOrigin, scope.connectionGeneration, bot.id])} scope={scope} botId={bot.id} />
          <ScheduledTasks scope={scope} botId={bot.id} />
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
          {!draft && notice}
          <Button variant="destructive" className="mt-auto" disabled={busy || !!draft} onClick={() => setBotAction({ kind: "delete", bot })}>
            <Trash2Icon data-icon="inline-start" />{translate(locale, "conversation.nav.deleteBot")}
          </Button>
        </TabsContent>
      </Tabs>
    </div>
  </aside>;
}
