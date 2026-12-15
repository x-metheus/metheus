import { useMutation } from "@tanstack/react-query";
import { cn } from "cn";
import { CirclePlusIcon } from "lucide-react";
import { useLayoutEffect, useRef, useState, type RefObject } from "react";
import { PencilIcon, Trash2Icon } from "@/components/icons";
import { ContextMenu, ContextMenuContent, ContextMenuGroup, ContextMenuItem, ContextMenuSeparator, ContextMenuTrigger } from "@/components/ui/context-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import type { AgentBot, Space } from "../lib/agentDaemon.ts";
import { botStatus, type BotPreview } from "../lib/conversationPreviews.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemFromError } from "../lib/problems.ts";
import { useBotOverDot } from "./BotDrag.tsx";
import { ConfirmDialog } from "./ConfirmDialog.tsx";
import { NameDialog } from "./NameDialog.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { useSidebarMenu } from "./useSidebarMenu.ts";
import { useDotScroll } from "./useSpaceSwipe.ts";

type Mark = "attention" | "unread";
type FocusTarget = () => HTMLElement | null;
type SpaceActions = {
  newSpace: (returnFocus: FocusTarget) => void;
  renameSpace: (id: string, name: string) => Promise<void>;
  deleteSpace: (id: string) => Promise<void>;
};

export function SpaceDots({ spaces, currentSpace, switchSpace, collapsed, bots, placing, previews, credentialRequests, settingsButton, ...actions }: SpaceActions & {
  spaces: Space[];
  bots: AgentBot[] | undefined;
  placing: boolean;
  previews: ReadonlyMap<string, BotPreview> | undefined;
  credentialRequests: ReadonlyMap<string, unknown>;
  currentSpace: string | undefined;
  switchSpace: (id: string | undefined) => void;
  collapsed: boolean;
  settingsButton: RefObject<HTMLButtonElement | null>;
}) {
  const { locale } = useDisplayLanguage();
  const row = useDotScroll(collapsed);
  const current = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    const dot = current.current;
    if (!dot?.parentElement) return;
    const reveal = () => dot.scrollIntoView({ block: "nearest", inline: "nearest" });
    reveal();
    const observer = new ResizeObserver(reveal);
    observer.observe(dot.parentElement);
    return () => observer.disconnect();
  }, [currentSpace, collapsed, spaces]);
  const marks = new Map<string | undefined, Mark>();
  const occupied = new Set<string | undefined>();
  for (const bot of bots ?? []) {
    occupied.add(bot.space);
    if (bot.pinned || marks.get(bot.space) === "attention") continue;
    const status = botStatus(previews?.get(bot.id), credentialRequests.has(bot.id));
    if (status && status !== "working") marks.set(bot.space, status === "unread" ? "unread" : "attention");
  }
  function neighbor(index: number) {
    const dots = row.current?.querySelectorAll<HTMLButtonElement>("button[aria-pressed]");
    return dots?.[index] ?? dots?.[index - 1] ?? settingsButton.current;
  }
  const home = { id: undefined, name: translate(locale, "conversation.nav.home") };
  return <div ref={row} role="group" aria-label={translate(locale, "conversation.nav.spaces")}
    className={collapsed ? "no-scrollbar flex max-h-[20vh] flex-col items-center overflow-y-auto" : "no-scrollbar flex overflow-x-auto"}>
    {[home, ...spaces].map(({ id, name }, index) => <SpaceDot key={id ?? "home"} id={id} name={name}
      current={id === currentSpace ? current : undefined} collapsed={collapsed} mark={marks.get(id)} occupied={!bots || placing || occupied.has(id)}
      switchSpace={() => switchSpace(id)} neighbor={() => neighbor(index)} {...actions} />)}
  </div>;
}

function SpaceDot({ id, name, current, collapsed, mark, occupied, switchSpace, neighbor, newSpace, renameSpace, deleteSpace }: SpaceActions & {
  id: string | undefined;
  name: string;
  current: RefObject<HTMLButtonElement | null> | undefined;
  collapsed: boolean;
  mark: Mark | undefined;
  occupied: boolean;
  switchSpace: () => void;
  neighbor: FocusTarget;
}) {
  const { locale } = useDisplayLanguage();
  const { button, returnFocus, openMenu } = useSidebarMenu(neighbor);
  const over = useBotOverDot() === (id ?? "");
  const [dialog, setDialog] = useState<"rename" | "delete">();
  const remove = useMutation({ networkMode: "always", mutationFn: deleteSpace });
  useLayoutEffect(() => {
    const dot = button.current;
    return () => {
      // The menu may already have restored focus when a refetch removes this dot.
      if (dot && dot === document.activeElement) queueMicrotask(() => {
        if (!dot.isConnected && document.activeElement === document.body) neighbor()?.focus();
      });
    };
  }, [button, neighbor]);
  return <>
    <ContextMenu>
      <Tooltip>
        <TooltipTrigger ref={current} render={<ContextMenuTrigger render={<button ref={button} type="button" />} />}
          aria-label={name} aria-description={mark && translate(locale, mark === "attention" ? "conversation.nav.spaceAttention" : "conversation.nav.unread")}
          data-bot-drop="dot" data-space={id} aria-pressed={!!current} onClick={switchSpace} onKeyDown={openMenu}
          className={cn("group/dot relative grid size-7 shrink-0 place-items-center rounded-md hover:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-inset motion-full:transition-[width,height] motion-full:duration-(--motion-fast)",
            over && "bg-sidebar-accent", over && (collapsed ? "h-11" : "w-11"))}>
          <span aria-hidden="true" className={cn("size-2 rounded-full border border-current group-aria-pressed/dot:bg-current motion-full:transition-[width,height] motion-full:duration-(--motion-fast)", over && "size-3")} />
          {mark && <span aria-hidden="true" data-space-status={mark}
            className="absolute top-1 right-1 size-1.5 rounded-full bg-unread data-[space-status=attention]:bg-attention" />}
        </TooltipTrigger>
        <TooltipContent side={collapsed ? "right" : "top"}>{name}</TooltipContent>
      </Tooltip>
      <ContextMenuContent finalFocus={returnFocus}>
        <ContextMenuGroup>
          <ContextMenuItem onClick={() => newSpace(returnFocus)}><CirclePlusIcon />{translate(locale, "conversation.nav.newSpace")}</ContextMenuItem>
          {id && <ContextMenuItem onClick={() => setDialog("rename")}><PencilIcon />{translate(locale, "conversation.nav.renameSpaceMenu")}</ContextMenuItem>}
        </ContextMenuGroup>
        {id && <>
          <ContextMenuSeparator />
          <ContextMenuGroup>
            <ContextMenuItem variant="destructive" disabled={remove.isPending} onClick={() => occupied ? setDialog("delete") : remove.mutate(id)}>
              <Trash2Icon />{translate(locale, "conversation.nav.delete")}
            </ContextMenuItem>
          </ContextMenuGroup>
        </>}
      </ContextMenuContent>
    </ContextMenu>
    {id && dialog === "rename" && <NameDialog title={translate(locale, "conversation.nav.renameSpace")}
      label={translate(locale, "conversation.nav.spaceName")} submitLabel={translate(locale, "conversation.nav.saveChanges")}
      initialName={name} save={value => renameSpace(id, value)} close={() => setDialog(undefined)} returnFocus={returnFocus} />}
    {id && (dialog === "delete" || remove.isError) && <ConfirmDialog open focusCancel finalFocus={returnFocus}
      onOpenChange={open => { if (!open) { setDialog(undefined); remove.reset(); } }}
      title={translate(locale, "conversation.nav.deletePrompt", { name })} description={translate(locale, "conversation.nav.moveToHome")}
      cancelLabel={translate(locale, "conversation.cancel")} confirmLabel={translate(locale, "conversation.nav.deleteSpace")}
      confirmVariant="destructive" disabled={remove.isPending} onConfirm={() => remove.mutate(id)}>
      {remove.isError && <ProblemDisplay problem={problemFromError(remove.error)} />}
    </ConfirmDialog>}
  </>;
}
