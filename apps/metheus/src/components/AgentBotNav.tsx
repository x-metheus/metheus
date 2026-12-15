import type { AvatarFrame } from "@metheus/avatar";
import { useMutation } from "@tanstack/react-query";
import { ArrowUpCircleIcon, CirclePlusIcon } from "lucide-react";
import { useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode, type RefObject } from "react";
import { BotIcon, PlusIcon, SettingsIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { SidebarContent, SidebarFooter, SidebarHeader, SidebarMenu, SidebarMenuButton, SidebarMenuItem, SidebarSeparator, useSidebar } from "@/components/ui/sidebar";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { supportsBotPlacement, type AgentBot, type BotUpdate, type Space } from "../lib/agentDaemon.ts";
import { setAboutOpen } from "../lib/appUiStore.ts";
import type { BotPreview } from "../lib/conversationPreviews.ts";
import type { ConversationFeed } from "../lib/conversationSession.ts";
import type { CredentialRequest } from "../lib/credentialRequests.ts";
import { subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemFromError } from "../lib/problems.ts";
import { BotDrag, PinTarget } from "./BotDrag.tsx";
import { BotNavItem } from "./BotNavItem.tsx";
import { MetheusLogo } from "./MetheusLogo.tsx";
import { NameDialog } from "./NameDialog.tsx";
import { SpaceDots } from "./SpaceDots.tsx";
import { useSpaceTransition } from "./spaceNavigation.ts";
import { useSpaceSwipe } from "./useSpaceSwipe.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function useBotPlacementSupport(scope: ConnectionScope) {
  return useSyncExternalStore(subscribeDaemonHealthProtocol, () => supportsBotPlacement(scope));
}

export function useBotPlacement(saveBot: (id: string, patch: BotUpdate) => Promise<void>, reload: () => void) {
  return useMutation({
    networkMode: "always",
    mutationFn: ({ bot, patch }: { bot: AgentBot; index: number; patch: BotUpdate }) => saveBot(bot.id, patch),
    onError: reload,
  });
}

export function visibleBots(bots: AgentBot[], currentSpace: string | undefined, placementSupported: boolean) {
  if (!placementSupported) return bots;
  // A saved profile can change membership before the ordered list refetch finishes.
  return [...bots.filter(bot => bot.pinned), ...bots.filter(bot => !bot.pinned && bot.space === currentSpace)];
}

export function useOpenBot(select: (id: string, messageId?: string) => void, requests: ReadonlyMap<string, CredentialRequest>) {
  const { setOpenMobile } = useSidebar();
  return function openBot(id: string) {
    const request = requests.get(id);
    setOpenMobile(false);
    select(id, request && `credential-request-${request.id}`);
  };
}

function PinnedBots({ collapsed, children }: { collapsed: boolean; children: ReactNode }) {
  const { locale } = useDisplayLanguage();
  // Two 22-unit rows, one gap and two padding edges fit the 47-unit cap.
  return <>
    <SidebarMenu data-bot-drop={collapsed ? "pins" : "grid"} aria-label={translate(locale, "conversation.nav.pinnedBots")} className={collapsed
      ? "items-center gap-1.5 py-1"
      : "no-scrollbar grid max-h-47 shrink-0 auto-rows-22 grid-cols-[repeat(auto-fill,minmax(4.5rem,1fr))] gap-1 overflow-y-auto px-2 py-1"}>
      {children}
    </SidebarMenu>
    {collapsed && <SidebarSeparator className="mx-auto my-1 data-horizontal:w-10" />}
  </>;
}

function BotList({ collapsed, children }: { collapsed: boolean; children: ReactNode }) {
  return <SidebarMenu data-bot-drop="rows" className={collapsed ? "flex-1 items-center gap-1.5 py-1" : "no-scrollbar min-h-0 flex-1 overflow-y-auto p-2"}>
    {children}
  </SidebarMenu>;
}

export function AgentBotNav({
  hints, spaces, currentSpace, switchSpace, createSpace, renameSpace, deleteSpace, allBots, placementSupported, placement, bots, saveBot, reload, selected, select, avatarFrame,
  create, createDisabled, settingsButton, settingsOpen, showSettings, credentialRequests, previews, setUnread, feeds,
}: {
  hints: boolean;
  spaces: Space[];
  allBots: AgentBot[] | undefined;
  renameSpace: (id: string, name: string) => Promise<void>;
  deleteSpace: (id: string) => Promise<void>;
  currentSpace: string | undefined;
  switchSpace: (id: string | undefined) => void;
  createSpace: (name: string) => Promise<Space | undefined>;
  placementSupported: boolean;
  placement: ReturnType<typeof useBotPlacement>;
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
  const [addingSpace, setAddingSpace] = useState<{
    returnFocus: () => HTMLElement | null;
    onCreated: (id: string) => void;
  }>();
  const addButton = useRef<HTMLButtonElement>(null);
  const collapsed = !isMobile && state === "collapsed";
  const openBot = useOpenBot(select, credentialRequests);
  const firstRow = placementSupported ? bots.findIndex(bot => !bot.pinned) : 0;
  const pinCount = firstRow === -1 ? bots.length : firstRow;
  const pins = bots.slice(0, pinCount);
  const rows = bots.slice(pinCount);
  const spaceList = useSpaceTransition(spaces, currentSpace);
  const swipeArea = useSpaceSwipe({ spaces, currentSpace, switchSpace });
  const list = useRef<HTMLElement>(null);
  const { isSuccess, variables: previous, reset } = placement;
  useLayoutEffect(() => {
    // Moving between the two lists replaces the menu's original focus target.
    if (!isSuccess) return;
    reset();
    const { bot, index } = previous;
    const current = bots.find(candidate => candidate.id === bot.id);
    if (current && current.pinned === bot.pinned && current.space === bot.space) return;
    if (document.activeElement === document.body) {
      (botButtons().find(button => button.dataset.botId === bot.id) ?? neighbor(bot.id, index))?.focus();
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
  const settingsLabel = translate(locale, "settings.title");
  function navigate(action: () => void) {
    setOpenMobile(false);
    action();
  }
  function item(bot: AgentBot, index: number) {
    const moveTo = (id: string | undefined) => placement.mutate({ bot, index, patch: {
      space: id ? { kind: "space", id } : { kind: "home" },
    } });
    return <BotNavItem key={bot.id} bot={bot} neighbor={() => neighbor(bot.id, index)} selected={bot.id === selected} collapsed={collapsed}
      hint={hints && index < 9 ? index + 1 : undefined}
      spaces={spaces} moveTo={moveTo} newSpace={returnFocus => setAddingSpace({ returnFocus, onCreated: moveTo })}
      placementSupported={placementSupported} placing={placement.isPending}
      togglePin={() => placement.mutate({ bot, index, patch: { pin: bot.pinned ? { kind: "unpin" } : { kind: "pin" } } })}
      save={patch => saveBot(bot.id, patch)} reload={reload}
      frame={bot.id === selected ? avatarFrame : undefined} preview={previews?.get(bot.id)} setUnread={setUnread} feed={feeds.get(bot.id)}
      credentialRequested={credentialRequests.has(bot.id)} onClick={() => openBot(bot.id)} />;
  }
  const add = translate(locale, "conversation.nav.add");
  const newSpace = translate(locale, "conversation.nav.newSpace");
  const createSpaceLabel = translate(locale, "conversation.nav.createSpace");
  const addMenu = <DropdownMenu>
    <Tooltip>
      <TooltipTrigger render={<DropdownMenuTrigger render={<Button ref={addButton} variant={collapsed ? "ghost" : "outline"}
        size="icon" className={collapsed ? "size-11" : undefined} aria-label={add} />} />}>
        <PlusIcon />
      </TooltipTrigger>
      <TooltipContent side="right" hidden={isMobile}>{add}</TooltipContent>
    </Tooltip>
    <DropdownMenuContent side={collapsed ? "right" : "bottom"} align="end">
      <DropdownMenuGroup>
        <DropdownMenuItem disabled={createDisabled} onClick={() => navigate(create)}><BotIcon />{newBot}</DropdownMenuItem>
        <DropdownMenuItem disabled={!placementSupported}
          onClick={() => setAddingSpace({ returnFocus: () => addButton.current, onCreated: switchSpace })}>
          <CirclePlusIcon />{newSpace}
        </DropdownMenuItem>
        {!placementSupported && <DropdownMenuItem onClick={() => setAboutOpen(true)}>
          <ArrowUpCircleIcon />{translate(locale, "connection.upgrade.daemonTitle")}
        </DropdownMenuItem>}
      </DropdownMenuGroup>
    </DropdownMenuContent>
  </DropdownMenu>;
  return <BotDrag bots={bots} space={currentSpace} place={(bot, index, patch) => placement.mutate({ bot, index, patch })}>
    {addingSpace && <NameDialog title={createSpaceLabel} submitLabel={createSpaceLabel} label={translate(locale, "conversation.nav.spaceName")} initialName=""
      save={async name => {
        const space = await createSpace(name);
        if (space) addingSpace.onCreated(space.id);
      }} close={() => setAddingSpace(undefined)} returnFocus={addingSpace.returnFocus} />}
    <SidebarHeader className="relative @container group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:px-0 group-data-[collapsible=icon]:pt-4 group-data-[collapsible=icon]:pb-2">
      <div className="flex min-w-0 items-center gap-1 p-1 @min-[12rem]:gap-2 @min-[12rem]:px-2 group-data-[collapsible=icon]:justify-center group-data-[collapsible=icon]:p-0">
        <div className="flex shrink-0 items-center justify-center group-data-[collapsible=icon]:size-14 group-data-[collapsible=icon]:rounded-2xl group-data-[collapsible=icon]:bg-muted">
          <MetheusLogo className="size-11" />
        </div>
        <p className="min-w-0 flex-1 truncate text-lg font-semibold tracking-tight @min-[12rem]:text-xl group-data-[collapsible=icon]:hidden">Metheus</p>
        {!collapsed && addMenu}
      </div>
      {!pins.length && <PinTarget />}
    </SidebarHeader>
    <SidebarContent ref={swipeArea} className="overflow-x-hidden">
      {placement.isError && <ProblemDisplay problem={problemFromError(placement.error)} actions={{
        retry: () => placement.mutate(placement.variables), reload: () => { placement.reset(); reload(); },
      }} />}
      <nav ref={list} aria-label={translate(locale, "conversation.nav.title")} className={collapsed ? "flex grow shrink-0 flex-col" : "flex min-h-0 flex-1 flex-col"}>
        {pins.length > 0 && <PinnedBots collapsed={collapsed}>{pins.map(item)}</PinnedBots>}
        <div ref={spaceList} className="flex min-h-0 flex-1 flex-col">
          {(spaces.length > 0 || pins.length > 0) && !rows.length ? <div data-bot-drop="rows" className="flex flex-1 flex-col items-center gap-2 p-2 text-center">
            {!collapsed && <p className="text-sm text-muted-foreground">{translate(locale, "conversation.nav.emptySpace")}</p>}
            <Button variant="outline" size={collapsed ? "icon" : "sm"} disabled={createDisabled} aria-label={newBot}
              title={newBot} onClick={() => navigate(create)}><BotIcon />{!collapsed && newBot}</Button>
          </div> : <BotList collapsed={collapsed}>{rows.map((bot, index) => item(bot, pinCount + index))}</BotList>}
        </div>
      </nav>
    </SidebarContent>
    <SidebarFooter className="group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:px-0 group-data-[collapsible=icon]:pt-2 group-data-[collapsible=icon]:pb-3">
      <SidebarMenu className={spaces.length && !collapsed ? "flex-row items-center" : "group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:gap-1"}>
        {spaces.length > 0 && <SidebarMenuItem className={collapsed ? "" : "min-w-0 flex-1"}>
          <SpaceDots spaces={spaces} currentSpace={currentSpace} switchSpace={switchSpace} collapsed={collapsed}
            bots={allBots} placing={placement.isPending} previews={previews} credentialRequests={credentialRequests} settingsButton={settingsButton}
            newSpace={returnFocus => setAddingSpace({ returnFocus, onCreated: switchSpace })}
            renameSpace={renameSpace} deleteSpace={deleteSpace} />
        </SidebarMenuItem>}
        {collapsed && <SidebarMenuItem>{addMenu}</SidebarMenuItem>}
        <SidebarMenuItem>
          <SidebarMenuButton ref={settingsButton} type="button"
            className={spaces.length && !collapsed ? "size-9 justify-center" : "group-data-[collapsible=icon]:size-11 group-data-[collapsible=icon]:[&_svg]:size-5"}
            isActive={settingsOpen} aria-haspopup="dialog" aria-expanded={settingsOpen}
            aria-label={settingsLabel} tooltip={settingsLabel} onClick={() => navigate(showSettings)}>
            <SettingsIcon />{!spaces.length && <span className="group-data-[collapsible=icon]:hidden">{settingsLabel}</span>}
          </SidebarMenuButton>
        </SidebarMenuItem>
      </SidebarMenu>
    </SidebarFooter>
  </BotDrag>;
}
