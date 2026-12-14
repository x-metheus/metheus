import type { AvatarIdentity } from "@metheus/avatar";
import { useMutation } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { EllipsisIcon, PencilIcon, Trash2Icon, XIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Spinner } from "@/components/ui/spinner";
import type { AgentBot } from "../lib/agentDaemon.ts";
import { setBotAction, setTasksOpen } from "../lib/appUiStore.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemFromError } from "../lib/problems.ts";
import { useMutationGuard } from "../lib/useMutationGuard.ts";
import { BotAvatar, botAppearance } from "./BotAvatar.tsx";
import { AvatarUpdateRequired, BotAvatarPicker, useBotAvatarSupport } from "./BotAvatarPicker.tsx";
import { BotScreen } from "./BotScreen.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { ScheduledTasks } from "./ScheduledTasks.tsx";

export function BotDrawer({ scope, bot, saveAvatar, reload }: {
  scope: ConnectionScope;
  bot: AgentBot;
  saveAvatar: (avatar: AvatarIdentity) => Promise<void>;
  reload: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const avatarSupported = useBotAvatarSupport(scope);
  const [draft, setDraft] = useState<AvatarIdentity>();
  const drawer = useRef<HTMLElement>(null);
  const avatarButton = useRef<HTMLButtonElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const write = useMutationGuard();
  const update = useMutation({ networkMode: "always", mutationFn: saveAvatar });
  const busy = update.isPending;

  useEffect(() => {
    drawer.current?.focus();
    function dismiss(event: KeyboardEvent) {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
      // Let a dialog, menu or picker above the drawer consume its own Escape.
      if (document.querySelector('[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]')) return;
      setTasksOpen(false);
    }
    window.addEventListener("keydown", dismiss);
    return () => window.removeEventListener("keydown", dismiss);
  }, []);

  function closeEditor() {
    update.reset();
    setDraft(undefined);
    avatarButton.current?.focus();
  }

  function save() {
    if (!avatarSupported || !draft || busy) return;
    void write.run(() => update.mutateAsync(draft, { onSuccess: closeEditor }));
  }

  return <aside ref={drawer} tabIndex={-1} id="scheduled-tasks" aria-label={translate(locale, "botScreen.drawer")}
    className="flex h-full w-72 max-w-[calc(100%-3.5rem)] shrink-0 flex-col border-l border-sidebar-border bg-background sm:max-w-[52%]">
    <div className="flex shrink-0 items-center gap-2 border-b border-sidebar-border px-3 py-2 sm:px-4">
      <Button ref={avatarButton} variant="ghost" className="relative size-12 p-0" disabled={busy}
        aria-label={translate(locale, "avatar.edit")} aria-expanded={!!draft} aria-controls={draft ? "avatar-editor" : undefined}
        onClick={() => {
          if (draft) return closeEditor();
          if (body.current) body.current.scrollTop = 0;
          setDraft(botAppearance(bot.id, bot.avatar).identity);
        }}>
        <BotAvatar botId={bot.id} avatar={avatarSupported && draft ? draft : bot.avatar} size={48} />
        <span className="absolute -right-1 -bottom-1 rounded-full border bg-background p-0.5 opacity-0 shadow-sm transition-opacity group-hover/button:opacity-100 group-focus-visible/button:opacity-100">
          <PencilIcon />
        </span>
      </Button>
      <h1 className="min-w-0 flex-1 truncate text-sm font-semibold" title={bot.name}>{bot.name}</h1>
      <DropdownMenu>
        <DropdownMenuTrigger render={<Button variant="ghost" size="icon-sm" disabled={busy} aria-label={translate(locale, "conversation.nav.actions")}
          title={translate(locale, "conversation.nav.actions")} />}>
          <EllipsisIcon />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuGroup>
            <DropdownMenuItem onClick={() => setBotAction({ kind: "edit", bot })}><PencilIcon /> {translate(locale, "conversation.nav.editBot")}</DropdownMenuItem>
          </DropdownMenuGroup>
          <DropdownMenuSeparator />
          <DropdownMenuGroup>
            <DropdownMenuItem variant="destructive" onClick={() => setBotAction({ kind: "delete", bot })}><Trash2Icon /> {translate(locale, "conversation.nav.deleteBot")}</DropdownMenuItem>
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>
      <Button variant="ghost" size="icon-sm" aria-label={translate(locale, "botScreen.close")} onClick={() => setTasksOpen(false)}><XIcon /></Button>
    </div>
    <div ref={body} className="flex min-h-0 flex-1 flex-col gap-4 overflow-auto p-3 sm:p-4">
      {draft && <div id="avatar-editor" className="flex shrink-0 flex-col gap-3 border-b border-sidebar-border pb-4">
        {avatarSupported ? <>
          <BotAvatarPicker idPrefix="drawer-avatar" draft={draft} onChange={setDraft} disabled={busy} />
          {update.isError && <ProblemDisplay problem={problemFromError(update.error)}
            actions={{ retry: save, reload: () => { closeEditor(); reload(); } }} />}
        </> : <AvatarUpdateRequired />}
        <div className="flex flex-wrap justify-end gap-2">
          <Button variant="outline" size="sm" disabled={busy} onClick={closeEditor}>{translate(locale, "conversation.cancel")}</Button>
          {avatarSupported && <Button size="sm" disabled={busy} onClick={save}>
            {busy && <Spinner data-icon="inline-start" />}{translate(locale, "conversation.nav.saveChanges")}
          </Button>}
        </div>
      </div>}
      <h2 className="text-sm font-semibold">{translate(locale, "botScreen.title")}</h2>
      <BotScreen key={JSON.stringify([scope.expectedOrigin, scope.connectionGeneration, bot.id])} scope={scope} botId={bot.id} />
      <ScheduledTasks scope={scope} botId={bot.id} />
    </div>
  </aside>;
}
