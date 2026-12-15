import type { AvatarFrame } from "@metheus/avatar";
import { cn } from "cn";
import { MailIcon, MailOpenIcon, ShieldEllipsisIcon } from "lucide-react";
import { useCallback, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { CircleAlertIcon, ClockIcon, KeyRoundIcon, MessageSquareIcon, PencilIcon, Trash2Icon } from "@/components/icons";
import { ContextMenu, ContextMenuContent, ContextMenuGroup, ContextMenuItem, ContextMenuSeparator, ContextMenuTrigger } from "@/components/ui/context-menu";
import { SidebarMenuButton, SidebarMenuItem } from "@/components/ui/sidebar";
import type { AgentBot, BotUpdate } from "../lib/agentDaemon.ts";
import { setBotAction } from "../lib/appUiStore.ts";
import type { BotPreview } from "../lib/conversationPreviews.ts";
import type { ConversationFeed } from "../lib/conversationSession.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { BotAvatar } from "./BotAvatar.tsx";
import { InlineBotName, useBotUpdate } from "./BotEditor.tsx";

// Older daemons don't publish workspace previews. Use already-opened Conversations
// without starting a stream or loading history for each Bot in the sidebar.
function useLastMessage(feed: ConversationFeed | undefined) {
  const subscribe = useCallback((notify: () => void) => {
    feed?.listeners.add(notify);
    return () => { feed?.listeners.delete(notify); };
  }, [feed]);
  const latest = useCallback(() => {
    if (!feed) return;
    let position = 0n;
    let text: string | undefined;
    for (const message of feed.messages.values()) {
      const placement = feed.placements.get(message.id);
      if (!placement || placement.position <= position) continue;
      position = placement.position;
      const card = message.cards?.[0];
      const answer = message.cardResponse?.botAuthored;
      const cardText = card?.kind === "question" ? (card.question ?? card.questions?.[0])?.prompt
        : card?.kind === "bot_card" ? card.summary : card?.reason;
      text = message.text.trimStart() || cardText || (answer && "label" in answer ? answer.label : message.attachments?.[0]?.name);
    }
    return text && Array.from(text.trimStart().slice(0, 96)).slice(0, 48).join("");
  }, [feed]);
  return useSyncExternalStore(subscribe, latest, latest);
}

const indicators = {
  credential: KeyRoundIcon,
  approval: ShieldEllipsisIcon,
  input: MessageSquareIcon,
  failed: CircleAlertIcon,
  working: ClockIcon,
  unread: null,
};

function RenameRow({ bot, save, reload, close }: {
  bot: AgentBot; save: (patch: BotUpdate) => Promise<void>; reload: () => void; close: () => void;
}) {
  const editor = useBotUpdate(save, reload, close);
  return <SidebarMenuItem className="flex min-h-16 items-start gap-2 py-1.5 pl-1.5">
    <BotAvatar botId={bot.id} avatar={bot.avatar} size={52} />
    <InlineBotName bot={bot} editor={editor} id={`sidebar-name-${bot.id}`} />
  </SidebarMenuItem>;
}

export function BotNavItem({ bot, selected, collapsed, frame, preview, setUnread, feed, credentialRequested, neighbor, save, reload, onClick }: {
  save: (patch: BotUpdate) => Promise<void>;
  reload: () => void;
  bot: AgentBot;
  selected: boolean;
  collapsed: boolean;
  frame: AvatarFrame | undefined;
  preview: BotPreview | undefined;
  setUnread: (row: BotPreview, unread: boolean) => void;
  feed: ConversationFeed | undefined;
  credentialRequested: boolean;
  neighbor: () => HTMLElement | null;
  onClick: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const button = useRef<HTMLButtonElement>(null);
  const [renaming, setRenaming] = useState(false);
  const editing = useRef(false);
  useLayoutEffect(() => {
    if (!renaming && editing.current) {
      editing.current = false;
      if (document.activeElement === document.body) button.current?.focus();
    }
  }, [renaming]);
  const returnFocus = () => button.current ?? neighbor();
  const fallback = useLastMessage(preview ? undefined : feed);
  const text = (preview?.text ?? fallback)?.replace(/\s+/gu, " ").trim();
  const summary = text || (preview && translate(locale, preview.position === "0" ? "conversation.nav.empty" : "conversation.nav.attachment"));
  const status = credentialRequested ? "credential"
    : preview?.unread && (!preview.status || preview.status === "working") ? "unread" : preview?.status;
  const Icon = status && indicators[status];
  const label = credentialRequested ? translate(locale, "conversation.nav.credentialRequested", { bot: bot.name }) : bot.name;
  const description = status === "working" ? translate(locale, "conversation.activityStatus.working")
    : status && status !== "credential" ? translate(locale, `conversation.nav.${status}`) : undefined;
  const tooltip = description ? `${label} · ${description}` : label;

  if (renaming) return <RenameRow bot={bot} save={save} reload={reload} close={() => setRenaming(false)} />;

  return <SidebarMenuItem><ContextMenu>
    <SidebarMenuButton ref={button} data-bot-id={bot.id} className="relative h-16 gap-2 pl-1.5 data-active:bg-secondary data-active:hover:bg-secondary group-data-[collapsible=icon]:size-14 group-data-[collapsible=icon]:rounded-2xl"
      render={<ContextMenuTrigger render={<button type="button" />} />} isActive={selected} aria-current={selected ? "page" : undefined}
      aria-label={label} aria-description={description} title={status ? tooltip : undefined} tooltip={tooltip} onClick={onClick}
      onKeyDown={event => {
        if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
        event.preventDefault();
        const { left, bottom } = event.currentTarget.getBoundingClientRect();
        event.currentTarget.dispatchEvent(new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: left, clientY: bottom }));
      }}>
      <BotAvatar botId={bot.id} avatar={bot.avatar} size={collapsed ? 48 : 52} interactive frame={frame} />
      <span className="flex min-w-0 flex-1 flex-col gap-0.5 group-data-[collapsible=icon]:hidden">
        <span className="truncate text-[15px] leading-5 font-medium">{bot.name}</span>
        {summary && <span className="truncate text-[13px] leading-[18px] font-normal text-muted-foreground" dir="auto">{summary}</span>}
      </span>
      {status && <span aria-hidden="true" data-bot-status={status} className={cn(
        "flex size-4 shrink-0 items-center justify-center rounded-full",
        collapsed && "absolute right-1 bottom-1 bg-sidebar ring-2 ring-sidebar group-data-active/menu-button:bg-secondary group-data-active/menu-button:ring-secondary",
        status === "failed" ? "text-destructive" : status === "working" ? "text-muted-foreground" : "text-attention",
      )}>
        {Icon ? <Icon /> : <span className="size-2 rounded-full bg-unread" />}
      </span>}
    </SidebarMenuButton>
    <ContextMenuContent finalFocus={() => editing.current ? false : returnFocus()}>
      <ContextMenuGroup>
        <ContextMenuItem disabled={preview?.role !== "assistant"} onClick={() => preview && setUnread(preview, !preview.unread)}>
          {preview?.unread ? <MailOpenIcon /> : <MailIcon />}
          {translate(locale, preview?.unread ? "conversation.nav.markRead" : "conversation.nav.markUnread")}
        </ContextMenuItem>
      </ContextMenuGroup>
      <ContextMenuSeparator />
      <ContextMenuGroup>
        <ContextMenuItem onClick={() => {
          if (collapsed) return setBotAction({ kind: "rename", bot, returnFocus });
          editing.current = true;
          setRenaming(true);
        }}>
          <PencilIcon />{translate(locale, "conversation.nav.rename")}
        </ContextMenuItem>
      </ContextMenuGroup>
      <ContextMenuSeparator />
      <ContextMenuGroup>
        <ContextMenuItem variant="destructive" onClick={() => setBotAction({ kind: "delete", bot, returnFocus })}>
          <Trash2Icon />{translate(locale, "conversation.nav.delete")}
        </ContextMenuItem>
      </ContextMenuGroup>
    </ContextMenuContent>
  </ContextMenu></SidebarMenuItem>;
}
