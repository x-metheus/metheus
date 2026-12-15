import { useDraggable } from "@dnd-kit/react";
import type { AvatarFrame } from "@metheus/avatar";
import { cn } from "cn";
import { ArrowUpCircleIcon, CirclePlusIcon, ForwardIcon, MailIcon, MailOpenIcon, PinIcon, PinOffIcon, ShieldEllipsisIcon } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useState, useSyncExternalStore } from "react";
import { CircleAlertIcon, ClockIcon, KeyRoundIcon, MessageSquareIcon, PencilIcon, Trash2Icon } from "@/components/icons";
import { ContextMenu, ContextMenuContent, ContextMenuGroup, ContextMenuItem, ContextMenuSeparator, ContextMenuTrigger } from "@/components/ui/context-menu";
import { DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuSub, DropdownMenuSubContent, DropdownMenuSubTrigger } from "@/components/ui/dropdown-menu";
import { SidebarMenuButton, SidebarMenuItem, useSidebar } from "@/components/ui/sidebar";
import type { AgentBot } from "../lib/agentDaemon.ts";
import { setAboutOpen, setBotAction, type BotAction } from "../lib/appUiStore.ts";
import { botStatus, type BotPreview } from "../lib/conversationPreviews.ts";
import type { ConversationFeed } from "../lib/conversationSession.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { BotAvatar } from "./BotAvatar.tsx";
import { BotNameField, useBotUpdate } from "./BotEditor.tsx";
import { nameDraft, NameDialogForm } from "./NameDialog.tsx";
import type { BotLists } from "./useBotLists.ts";
import type { SidebarMenuTarget } from "./useSidebarMenu.ts";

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

function BotStatusMark({ status, overlay }: { status: keyof typeof indicators; overlay: boolean }) {
  const Icon = indicators[status];
  return <span aria-hidden="true" data-bot-status={status} className={cn(
    "flex size-4 shrink-0 items-center justify-center rounded-full",
    overlay && "absolute right-0 bottom-0 bg-sidebar ring-2 ring-sidebar group-data-active/menu-button:bg-secondary group-data-active/menu-button:ring-secondary",
    status === "failed" ? "text-destructive" : status === "working" ? "text-muted-foreground" : "text-attention",
  )}>
    {Icon ? <Icon /> : <span className="size-2 rounded-full bg-unread" />}
  </span>;
}

/** The workspace stays mounted while the mobile sidebar and the edited row come and go. */
export function useSidebarRename(action: Extract<BotAction, { kind: "rename" }> | undefined, lists: BotLists) {
  const confirmed = lists.bots.data;
  const bot = action && confirmed?.find(item => item.id === action.bot.id);
  const close = useCallback(() => {
    if (!action) return;
    setBotAction(undefined, action);
    action.returnFocus();
  }, [action]);
  const editor = useBotUpdate(async patch => {
    if (bot) await lists.saveBot(bot.id, patch);
  }, lists.reload, close);
  const { reset } = editor;
  useLayoutEffect(() => reset, [action?.bot, reset]);
  useEffect(() => {
    if (action && confirmed && !bot) close();
  }, [action, confirmed, bot, close]);
  if (!action || !bot) return;
  const inline = action.mode === "inline" && lists.rows.some(row => row.id === bot.id);
  return { bot, action, inline, editor };
}

type Rename = NonNullable<ReturnType<typeof useSidebarRename>>;

function useRenameDraft({ bot, action, editor }: Rename) {
  const [name, setName] = useState(editor.submittedName ?? action.bot.name);
  return nameDraft({ original: action.bot.name, latest: bot.name, name, change: next => { editor.reset(); setName(next); } });
}

export function InlineRename({ rename }: { rename: Rename }) {
  const { bot, editor } = rename;
  const draft = useRenameDraft(rename);
  return <SidebarMenuItem className="flex min-h-16 items-center gap-2 py-1.5 pl-1.5">
    <span className="flex shrink-0"><BotAvatar botId={bot.id} avatar={bot.avatar} size={52} /></span>
    <BotNameField draft={draft} editor={editor} id={`sidebar-name-${bot.id}`} blur="cancel" />
  </SidebarMenuItem>;
}

export function RenameDialog({ rename }: { rename: Rename }) {
  const { isMobile, openMobile, open } = useSidebar();
  const { action, editor: { closeEditor }, inline } = rename;
  const visible = inline && (isMobile ? openMobile : open);
  useLayoutEffect(() => {
    if (action.mode === "inline" && !visible) {
      // An explicit save can fail after its row disappears. Offer a retry in that case.
      closeEditor(() => setBotAction({ ...action, mode: "dialog" }, action));
    }
  }, [action, visible, closeEditor]);
  return action.mode === "dialog" && <RenameForm rename={rename} />;
}

function RenameForm({ rename }: { rename: Rename }) {
  const { locale } = useDisplayLanguage();
  const { action, editor } = rename;
  const draft = useRenameDraft(rename);
  return <NameDialogForm title={translate(locale, "conversation.nav.rename")}
    label={translate(locale, "conversation.nav.botName")} submitLabel={translate(locale, "conversation.nav.saveChanges")}
    draft={draft} submit={() => editor.saveName(draft)} busy={editor.busy} error={editor.error}
    returnFocus={action.returnFocus} close={editor.closeEditor} />;
}

export function BotNavItem({ bot, hint, lists, newSpace, selected, collapsed, frame, preview, setUnread, feed, credentialRequested, menu, onClick }: {
  bot: AgentBot;
  hint: number | undefined;
  lists: Pick<BotLists, "spaces" | "placement" | "supported">;
  newSpace: (returnFocus: SidebarMenuTarget["returnFocus"], onCreated: (id: string) => void) => void;
  selected: boolean;
  collapsed: boolean;
  frame: AvatarFrame | undefined;
  preview: BotPreview | undefined;
  setUnread: (row: BotPreview, unread: boolean) => void;
  feed: ConversationFeed | undefined;
  credentialRequested: boolean;
  menu: SidebarMenuTarget;
  onClick: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const { returnFocus } = menu;
  const { spaces, placement, supported } = lists;
  const pinned = supported && bot.pinned;
  const disabled = !supported || placement.isPending;
  const togglePin = () => placement.mutate({ id: bot.id, patch: { pin: pinned ? { kind: "unpin" } : { kind: "pin" } } });
  const moveTo = (id: string | undefined) => placement.mutate({ id: bot.id, patch: { space: id ? { kind: "space", id } : { kind: "home" } } });
  const tile = pinned && !collapsed;
  const fallback = useLastMessage(preview || pinned ? undefined : feed);
  const text = (preview?.text ?? fallback)?.replace(/\s+/gu, " ").trim();
  const summary = text || (preview && translate(locale, preview.position === "0" ? "conversation.nav.empty" : "conversation.nav.attachment"));
  const status = botStatus(preview, credentialRequested);
  const label = credentialRequested ? translate(locale, "conversation.nav.credentialRequested", { bot: bot.name }) : bot.name;
  const description = status === "working" ? translate(locale, "conversation.activityStatus.working")
    : status && status !== "credential" ? translate(locale, `conversation.nav.${status}`) : undefined;
  const tooltip = description ? `${label} · ${description}` : label;

  const drag = useDraggable({ id: bot.id, disabled });

  const number = hint && <kbd aria-hidden="true" className={cn(
    "grid size-4 shrink-0 place-items-center rounded-sm bg-primary font-sans text-xs font-medium text-primary-foreground",
    (collapsed || tile) && "absolute top-0 right-0 ring-2 ring-sidebar",
  )}>{hint}</kbd>;
  return <SidebarMenuItem ref={drag.ref} className={drag.isDragSource ? "opacity-50" : undefined}><ContextMenu>
    <SidebarMenuButton ref={menu.ref} data-bot-id={bot.id} className={cn(
      "relative data-active:bg-secondary data-active:hover:bg-secondary group-data-[collapsible=icon]:size-14 group-data-[collapsible=icon]:rounded-2xl",
      tile ? "h-full flex-col gap-1 p-0.5" : "h-16 gap-2 pl-1.5",
    )}
      render={<ContextMenuTrigger render={<button type="button" />} />} isActive={selected} aria-current={selected ? "page" : undefined}
      aria-label={label} aria-description={description} title={status ? tooltip : undefined} tooltip={tooltip} onClick={onClick}
      onKeyDown={menu.onKeyDown}>
      <span className="relative flex shrink-0">
        <BotAvatar botId={bot.id} avatar={bot.avatar} size={collapsed ? 48 : tile ? 60 : 52} interactive frame={frame} />
        {(collapsed || tile) && number}
        {status && (collapsed || tile) && <BotStatusMark status={status} overlay />}
      </span>
      {tile ? <span className="w-full truncate text-center text-sm leading-5 font-medium">{bot.name}</span> : <>
        <span className="flex min-w-0 flex-1 flex-col gap-0.5 group-data-[collapsible=icon]:hidden">
          <span className="truncate text-[15px] leading-5 font-medium">{bot.name}</span>
          {summary && <span className="truncate text-[13px] leading-[18px] font-normal text-muted-foreground" dir="auto">{summary}</span>}
        </span>
        {!collapsed && (number ?? (status && <BotStatusMark status={status} overlay={false} />))}
      </>}
    </SidebarMenuButton>
    <ContextMenuContent finalFocus={returnFocus}>
      <ContextMenuGroup>
        <ContextMenuItem disabled={disabled} onClick={togglePin}>
          {pinned ? <PinOffIcon /> : <PinIcon />}
          {translate(locale, pinned ? "conversation.nav.unpin" : "conversation.nav.pin")}
        </ContextMenuItem>
        <DropdownMenuSub>
          <DropdownMenuSubTrigger disabled={disabled}>
            <ForwardIcon />{translate(locale, "conversation.nav.moveTo")}
          </DropdownMenuSubTrigger>
          <DropdownMenuSubContent>
            <DropdownMenuRadioGroup value={bot.space ?? ""} onValueChange={id => moveTo(id || undefined)}>
              <DropdownMenuRadioItem value="" closeOnClick>{translate(locale, "conversation.nav.home")}</DropdownMenuRadioItem>
              {spaces.map(space => <DropdownMenuRadioItem key={space.id} value={space.id} closeOnClick>{space.name}</DropdownMenuRadioItem>)}
            </DropdownMenuRadioGroup>
            <ContextMenuSeparator />
            <ContextMenuGroup>
              <ContextMenuItem onClick={() => newSpace(returnFocus, moveTo)}><CirclePlusIcon />{translate(locale, "conversation.nav.newSpace")}</ContextMenuItem>
            </ContextMenuGroup>
          </DropdownMenuSubContent>
        </DropdownMenuSub>
        {!supported && <ContextMenuItem onClick={() => setAboutOpen(true)}>
          <ArrowUpCircleIcon />{translate(locale, "connection.upgrade.daemonTitle")}
        </ContextMenuItem>}
        <ContextMenuItem disabled={preview?.role !== "assistant"} onClick={() => preview && setUnread(preview, !preview.unread)}>
          {preview?.unread ? <MailOpenIcon /> : <MailIcon />}
          {translate(locale, preview?.unread ? "conversation.nav.markRead" : "conversation.nav.markUnread")}
        </ContextMenuItem>
      </ContextMenuGroup>
      {!pinned && <>
        <ContextMenuSeparator />
        <ContextMenuGroup>
          <ContextMenuItem onClick={() => setBotAction({ kind: "rename", bot, mode: collapsed ? "dialog" : "inline", returnFocus })}>
            <PencilIcon />{translate(locale, "conversation.nav.rename")}
          </ContextMenuItem>
        </ContextMenuGroup>
      </>}
      <ContextMenuSeparator />
      <ContextMenuGroup>
        <ContextMenuItem variant="destructive" onClick={() => setBotAction({ kind: "delete", bot, returnFocus })}>
          <Trash2Icon />{translate(locale, "conversation.nav.delete")}
        </ContextMenuItem>
      </ContextMenuGroup>
    </ContextMenuContent>
  </ContextMenu></SidebarMenuItem>;
}
