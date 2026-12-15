import type { AvatarFrame } from "@metheus/avatar";
import { useRef, type RefObject } from "react";
import { PlusIcon, SettingsIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { SidebarContent, SidebarFooter, SidebarGroup, SidebarGroupContent, SidebarHeader, SidebarMenu, SidebarMenuButton, SidebarMenuItem, useSidebar } from "@/components/ui/sidebar";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import type { AgentBot, BotUpdate } from "../lib/agentDaemon.ts";
import type { BotPreview } from "../lib/conversationPreviews.ts";
import type { ConversationFeed } from "../lib/conversationSession.ts";
import type { CredentialRequest } from "../lib/credentialRequests.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { BotNavItem } from "./BotNavItem.tsx";
import { MetheusLogo } from "./MetheusLogo.tsx";

export function AgentBotNav({ bots, saveBot, reload, selected, select, avatarFrame, create, createDisabled, settingsButton, settingsOpen, showSettings, credentialRequests, previews, setUnread, feeds }: {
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
  const collapsed = !isMobile && state === "collapsed";
  const list = useRef<HTMLElement>(null);
  function neighbor(id: string, index: number) {
    // The menu can unmount before React removes its row from the DOM.
    const buttons = Array.from(list.current?.querySelectorAll<HTMLButtonElement>("[data-bot-id]") ?? [])
      .filter(button => button.dataset.botId !== id);
    return buttons[index] ?? buttons.at(-1) ?? settingsButton.current;
  }
  const newBot = translate(locale, "conversation.nav.newBot");
  function navigate(action: () => void) {
    setOpenMobile(false);
    action();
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
      <SidebarGroup className="group-data-[collapsible=icon]:px-0 group-data-[collapsible=icon]:py-1">
        <SidebarGroupContent>
          <nav ref={list} aria-label={translate(locale, "conversation.nav.title")}>
            <SidebarMenu className="group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:gap-1.5">{bots.map((bot, index) => {
              const request = credentialRequests.get(bot.id);
              return <BotNavItem key={bot.id} bot={bot} neighbor={() => neighbor(bot.id, index)} selected={bot.id === selected} collapsed={collapsed}
                save={patch => saveBot(bot.id, patch)} reload={reload}
                frame={bot.id === selected ? avatarFrame : undefined} preview={previews?.get(bot.id)} setUnread={setUnread} feed={feeds.get(bot.id)}
                credentialRequested={!!request} onClick={() => navigate(() => select(bot.id, request && `credential-request-${request.id}`))} />;
            })}</SidebarMenu>
          </nav>
        </SidebarGroupContent>
      </SidebarGroup>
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
