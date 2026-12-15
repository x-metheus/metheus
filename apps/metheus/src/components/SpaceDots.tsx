import { useLayoutEffect, useRef } from "react";
import { cn } from "cn";
import { useBotOverDot } from "./BotDrag.tsx";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import type { Space } from "../lib/agentDaemon.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function SpaceDots({ spaces, currentSpace, switchSpace, collapsed }: {
  spaces: Space[];
  currentSpace: string | undefined;
  switchSpace: (id: string | undefined) => void;
  collapsed: boolean;
}) {
  const { locale } = useDisplayLanguage();
  const over = useBotOverDot();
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
  const home = { id: undefined, name: translate(locale, "conversation.nav.home") };
  return <div role="group" aria-label={translate(locale, "conversation.nav.spaces")}
    className={collapsed ? "no-scrollbar flex max-h-[20vh] flex-col items-center overflow-y-auto" : "no-scrollbar flex overflow-x-auto"}>
    {[home, ...spaces].map(({ id, name }) => <Tooltip key={id ?? "home"}>
      <TooltipTrigger render={<button type="button" ref={id === currentSpace ? current : undefined} aria-label={name}
        data-bot-drop="dot" data-space={id} aria-pressed={id === currentSpace} onClick={() => switchSpace(id)}
        className={cn("group/dot grid size-7 shrink-0 place-items-center rounded-md hover:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-inset motion-full:transition-transform motion-full:duration-(--motion-fast)",
          over === (id ?? "") && "relative z-10 scale-125 bg-sidebar-accent")} />}>
        <span aria-hidden="true" className="size-2 rounded-full border border-current group-aria-pressed/dot:bg-current" />
      </TooltipTrigger>
      <TooltipContent side={collapsed ? "right" : "top"}>{name}</TooltipContent>
    </Tooltip>)}
  </div>;
}
