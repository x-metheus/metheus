import type { AvatarFrame } from "@metheus/avatar";
import { useMutation } from "@tanstack/react-query";
import { useLayoutEffect, useRef, useSyncExternalStore, type ReactNode, type RefObject } from "react";
import { PlusIcon, SettingsIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { SidebarContent, SidebarFooter, SidebarHeader, SidebarMenu, SidebarMenuButton, SidebarMenuItem, SidebarSeparator, useSidebar } from "@/components/ui/sidebar";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { supportsBotPlacement, type AgentBot, type BotUpdate } from "../lib/agentDaemon.ts";
import type { BotPreview } from "../lib/conversationPreviews.ts";
import type { ConversationFeed } from "../lib/conversationSession.ts";
import type { CredentialRequest } from "../lib/credentialRequests.ts";
import { subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemFromError } from "../lib/problems.ts";
import { BotNavItem } from "./BotNavItem.tsx";
import { MetheusLogo } from "./MetheusLogo.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function useBotPlacementSupport(scope: ConnectionScope) {
  return useSyncExternalStore(subscribeDaemonHealthProtocol, () => supportsBotPlacement(scope));
}

function PinnedBots({ collapsed, children }: { collapsed: boolean; children: ReactNode }) {
  const { locale } = useDisplayLanguage();
  // Two 22-unit rows, one gap and two padding edges fit the 47-unit cap.
  return <>
    <SidebarMenu aria-label={translate(locale, "conversation.nav.pinnedBots")} className={collapsed
      ? "items-center gap-1.5 py-1"
      : "no-scrollbar grid max-h-47 shrink-0 auto-rows-22 grid-cols-[repeat(auto-fill,minmax(4.5rem,1fr))] gap-1 overflow-y-auto px-2 py-1"}>
      {children}
    </SidebarMenu>
    {collapsed && <SidebarSeparator className="my-1" />}
  </>;
}

function BotList({ collapsed, children }: { collapsed: boolean; children: ReactNode }) {
  return <SidebarMenu className={collapsed ? "items-center gap-1.5 py-1" : "no-scrollbar min-h-0 flex-1 overflow-y-auto p-2"}>
    {children}
  </SidebarMenu>;
}

export function AgentBotNav({ scope, bots, saveBot, reload, selected, select, avatarFrame, create, createDisabled, settingsButton, settingsOpen, showSettings, credentialRequests, previews, setUnread, feeds }: {
  scope: ConnectionScope;
  saveBot: (id: string, patch: BotUpdate) => Promise<void>;
  reload: () => void;
  setUnread: (row: BotPreview, unread: boolean) => void;
  previews: ReadonlyMap<string, BotPreview> | undefined;
  feeds: ReadonlyMap<string, ConversationFeed>;
  bots: AgentBot[]; selected: string | undefined; select: (id: string, messageId?: string) => void; create: () => void; createDisabled: boolean;
  avatarFrame: AvatarFrame | undefined;
  credentialRequests: ReadonlyMap<string, CredentialRequest>;
  settingsButton: RefObject<HTMLButtonElement | null>; settingsOpen: boolean; showSettings: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const { isMobile, setOpenMobile, state } = useSidebar();
  const placementSupported = useBotPlacementSupport(scope);
  const collapsed = !isMobile && state === "collapsed";
  const pins = placementSupported ? bots.filter(bot => bot.pinned) : [];
  const rows = placementSupported ? bots.filter(bot => !bot.pinned) : bots;
  const placement = useMutation({
    networkMode: "always",
    mutationFn: (bot: AgentBot) => saveBot(bot.id, { pin: bot.pinned ? { kind: "unpin" } : { kind: "pin" } }),
  });
  const list = useRef<HTMLElement>(null);
  const { isSuccess, variables: previous, reset } = placement;
  useLayoutEffect(() => {
    // Moving between the two lists replaces the menu's original focus target.
    if (!isSuccess) return;
    const current = bots.find(bot => bot.id === previous.id);
    if (current && current.pinned === previous.pinned) return;
    reset();
    if (document.activeElement === document.body) {
      botButtons().find(button => button.dataset.botId === previous.id)?.focus();
    }
  }, [bots, isSuccess, previous, reset]);
  function botButtons() {
    return Array.from(list.current?.querySelectorAll<HTMLButtonElement>("[data-bot-id]") ?? []);
  }
  function neighbor(id: string, index: number) {
    // The menu can unmount before React removes its row from the DOM.
    const buttons = botButtons().filter(button => button.dataset.botId !== id);
    return buttons[index] ?? buttons.at(-1) ?? settingsButton.current;
  }
  const newBot = translate(locale, "conversation.nav.newBot");
  function navigate(action: () => void) {
    setOpenMobile(false);
    action();
  }
  function item(bot: AgentBot, index: number) {
    const request = credentialRequests.get(bot.id);
    return <BotNavItem key={bot.id} bot={bot} neighbor={() => neighbor(bot.id, index)} selected={bot.id === selected} collapsed={collapsed}
      placementSupported={placementSupported} placing={placement.isPending} togglePin={() => placement.mutate(bot)}
      save={patch => saveBot(bot.id, patch)} reload={reload}
      frame={bot.id === selected ? avatarFrame : undefined} preview={previews?.get(bot.id)} setUnread={setUnread} feed={feeds.get(bot.id)}
      credentialRequested={!!request} onClick={() => navigate(() => select(bot.id, request && `credential-request-${request.id}`))} />;
  }
  return <>
    <SidebarHeader className="@container group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:px-0 group-data-[collapsible=icon]:pt-4 group-data-[collapsible=icon]:pb-2">
      <div className="flex min-w-0 items-center gap-1 p-1 @min-[12rem]:gap-2 @min-[12rem]:px-2 group-data-[collapsible=icon]:justify-center group-data-[collapsible=icon]:p-0">
        <div className="flex shrink-0 items-center justify-center group-data-[collapsible=icon]:size-14 group-data-[collapsible=icon]:rounded-2xl group-data-[collapsible=icon]:bg-muted">
          <MetheusLogo className="size-11" />
        </div>
        <p className="min-w-0 flex-1 truncate text-lg font-semibold tracking-tight @min-[12rem]:text-xl group-data-[collapsible=icon]:hidden">Metheus</p>
        {!collapsed && <Tooltip>
          <TooltipTrigger render={<Button variant="outline" size="icon" aria-label={newBot} disabled={createDisabled}
            onClick={() => navigate(create)} />}>
            <PlusIcon />
          </TooltipTrigger>
          <TooltipContent side="right" hidden={isMobile}>{newBot}</TooltipContent>
        </Tooltip>}
      </div>
    </SidebarHeader>
    <SidebarContent>
      {placement.isError && <ProblemDisplay problem={problemFromError(placement.error)} actions={{
        retry: () => placement.mutate(placement.variables), reload: () => { placement.reset(); reload(); },
      }} />}
      <nav ref={list} aria-label={translate(locale, "conversation.nav.title")} className={collapsed ? "shrink-0" : "flex min-h-0 flex-1 flex-col"}>
        {pins.length > 0 && <PinnedBots collapsed={collapsed}>{pins.map(item)}</PinnedBots>}
        <BotList collapsed={collapsed}>{rows.map((bot, index) => item(bot, pins.length + index))}</BotList>
      </nav>
    </SidebarContent>
    <SidebarFooter className="group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:px-0 group-data-[collapsible=icon]:pt-2 group-data-[collapsible=icon]:pb-3">
      <SidebarMenu className="group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:gap-1">
        {collapsed && <SidebarMenuItem>
          <SidebarMenuButton type="button" className="group-data-[collapsible=icon]:size-11 group-data-[collapsible=icon]:[&_svg]:size-5"
            aria-label={newBot} tooltip={newBot} disabled={createDisabled} onClick={() => navigate(create)}>
            <PlusIcon />
          </SidebarMenuButton>
        </SidebarMenuItem>}
        <SidebarMenuItem>
          <SidebarMenuButton ref={settingsButton} type="button"
            className="group-data-[collapsible=icon]:size-11 group-data-[collapsible=icon]:[&_svg]:size-5"
            isActive={settingsOpen} aria-haspopup="dialog" aria-expanded={settingsOpen}
            aria-label="Settings" tooltip="Settings" onClick={() => navigate(showSettings)}>
            <SettingsIcon /><span className="group-data-[collapsible=icon]:hidden">Settings</span>
          </SidebarMenuButton>
        </SidebarMenuItem>
      </SidebarMenu>
    </SidebarFooter>
  </>;
}
