import { useLayoutEffect, useRef } from "react";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import type { AgentBot, Space } from "../lib/agentDaemon.ts";
import { botStatus, type BotPreview } from "../lib/conversationPreviews.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function SpaceDots({ spaces, currentSpace, switchSpace, collapsed, bots, previews, credentialRequests }: {
  spaces: Space[];
  bots: AgentBot[];
  previews: ReadonlyMap<string, BotPreview> | undefined;
  credentialRequests: ReadonlyMap<string, unknown>;
  currentSpace: string | undefined;
  switchSpace: (id: string | undefined) => void;
  collapsed: boolean;
}) {
  const { locale } = useDisplayLanguage();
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
  const marks = new Map<string | undefined, "attention" | "unread">();
  for (const bot of bots) {
    if (bot.pinned || marks.get(bot.space) === "attention") continue;
    const status = botStatus(previews?.get(bot.id), credentialRequests.has(bot.id));
    if (status && status !== "working") marks.set(bot.space, status === "unread" ? "unread" : "attention");
  }
  const home = { id: undefined, name: translate(locale, "conversation.nav.home") };
  return <div role="group" aria-label={translate(locale, "conversation.nav.spaces")}
    className={collapsed ? "no-scrollbar flex max-h-[20vh] flex-col items-center overflow-y-auto" : "no-scrollbar flex overflow-x-auto"}>
    {[home, ...spaces].map(({ id, name }) => {
      const mark = marks.get(id);
      return <Tooltip key={id ?? "home"}>
        <TooltipTrigger render={<button type="button" ref={id === currentSpace ? current : undefined} aria-label={name}
          aria-description={mark && translate(locale, mark === "attention" ? "conversation.nav.spaceAttention" : "conversation.nav.unread")}
          aria-pressed={id === currentSpace} onClick={() => switchSpace(id)}
          className="group/dot relative grid size-7 shrink-0 place-items-center rounded-md hover:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-inset" />}>
          <span aria-hidden="true" className="size-2 rounded-full border border-current group-aria-pressed/dot:bg-current" />
          {mark && <span aria-hidden="true" data-space-status={mark}
            className="absolute top-1 right-1 size-1.5 rounded-full bg-unread data-[space-status=attention]:bg-attention" />}
        </TooltipTrigger>
        <TooltipContent side={collapsed ? "right" : "top"}>{name}</TooltipContent>
      </Tooltip>;
    })}
  </div>;
}
