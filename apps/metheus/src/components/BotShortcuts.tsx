import { useEffect, useEffectEvent, type ComponentProps } from "react";
import { useOpenBot, type AgentBotNav } from "./AgentBotNav.tsx";

type Props = Pick<ComponentProps<typeof AgentBotNav>, "bots" | "select" | "credentialRequests"> & { macos: boolean };

function blocked() {
  return document.activeElement?.closest('[role="application"]') || document.querySelector(
    '[role="dialog"]:not([data-sidebar="sidebar"]), [role="alertdialog"], [role="menu"], [role="listbox"]',
  );
}

export function BotShortcuts({ macos, bots, select, credentialRequests }: Props) {
  const openBot = useOpenBot(select, credentialRequests);
  const handleKey = useEffectEvent((event: KeyboardEvent) => {
    if (event.metaKey !== macos || event.ctrlKey === macos || event.shiftKey || event.altKey) return;
    if (!/^Digit[1-9]$/.test(event.code) || blocked()) return;
    const bot = bots[Number(event.code.at(-1)) - 1];
    if (!bot) return;
    event.preventDefault();
    openBot(bot.id);
  });
  useEffect(() => {
    let composing = false;
    const start = () => { composing = true; };
    const end = () => { composing = false; };
    const keydown = (event: KeyboardEvent) => {
      if (!event.defaultPrevented && !event.isComposing && !composing) handleKey(event);
    };
    window.addEventListener("compositionstart", start, true);
    window.addEventListener("compositionend", end, true);
    window.addEventListener("blur", end);
    window.addEventListener("keydown", keydown);
    return () => {
      window.removeEventListener("compositionstart", start, true);
      window.removeEventListener("compositionend", end, true);
      window.removeEventListener("blur", end);
      window.removeEventListener("keydown", keydown);
    };
  }, []);
  return null;
}
