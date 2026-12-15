import type { AvatarFrame } from "@metheus/avatar";
import { useLayoutEffect, useRef, type RefObject } from "react";
import { Button } from "@/components/ui/button";
import { SidebarTrigger, useSidebar } from "@/components/ui/sidebar";
import type { AgentBot } from "../lib/agentDaemon.ts";
import { setBotDrawerTab, useAppUi } from "../lib/appUiStore.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { BotAvatar } from "./BotAvatar.tsx";
import { TitlebarDragRegion } from "./TitlebarDragRegion.tsx";

export function ConversationTopChrome({ bot, avatarFrame, sidebarButton }: {
  bot: AgentBot | undefined;
  avatarFrame: AvatarFrame | undefined;
  sidebarButton: RefObject<HTMLButtonElement | null>;
}) {
  const { locale } = useDisplayLanguage();
  const { isMobile } = useSidebar();
  const open = useAppUi(state => state.botDrawerTab !== undefined);
  const trigger = useRef<HTMLButtonElement>(null);
  const drawerBot = useRef<string>(undefined);
  useLayoutEffect(() => {
    if (!open && bot && drawerBot.current === bot.id && document.activeElement === document.body) trigger.current?.focus();
    drawerBot.current = open ? bot?.id : undefined;
  }, [open, bot?.id]);

  return <>
    {/* Without the sidebar, messages would scroll directly under the window buttons. */}
    <TitlebarDragRegion className="z-10 max-md:h-14 max-md:bg-background/85 max-md:backdrop-blur" />
    {isMobile && <SidebarTrigger ref={sidebarButton} label={translate(locale, "conversation.nav.toggleSidebar")}
      className="absolute top-3 left-3 z-10 size-10 rounded-full border-sidebar-border bg-background/85 shadow-sm backdrop-blur titlebar-overlay:top-1.5 titlebar-overlay:left-22" />}
    {!bot ? <h1 className="sr-only">{translate(locale, "conversation.nav.title")}</h1> : !open &&
      <h1 title={bot.name} aria-label={bot.name} className="absolute top-3 right-3 z-10 flex max-w-[min(20rem,calc(100%-5rem))] max-md:titlebar-overlay:max-w-[min(20rem,calc(100%-10rem))]">
        <Button ref={trigger} variant="ghost" aria-label={translate(locale, "botScreen.drawer")} aria-expanded={false}
          className="h-auto max-w-full gap-2 rounded-full border-sidebar-border bg-background/85 py-1 pr-4 pl-1 shadow-sm backdrop-blur [&_svg]:pointer-events-auto"
          onClick={() => setBotDrawerTab("overview")}>
          <BotAvatar key={bot.id} botId={bot.id} avatar={bot.avatar} size={32} frame={avatarFrame} interactive />
          <span className="truncate font-semibold">{bot.name}</span>
        </Button>
      </h1>}
  </>;
}
