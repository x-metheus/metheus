import { useEffect, useEffectEvent, type ComponentProps } from "react";
import { useOpenBot, type AgentBotNav } from "./AgentBotNav.tsx";
import { stepSpace } from "./spaceNavigation.ts";

type Props = Pick<ComponentProps<typeof AgentBotNav>, "lists" | "switchSpace" | "select" | "credentialRequests"> & {
  macos: boolean;
  showHints: (visible: boolean) => void;
};

const hintDelayMs = 250;

// noVNC owns canvas focus and Base UI owns the portal layers outside the sidebar sheet.
function shortcutsBlocked() {
  return document.activeElement?.closest('[role="application"]') ||
    document.querySelector('[role="dialog"]:not([data-sidebar="sidebar"]), [role="alertdialog"], [role="menu"], [role="listbox"]');
}

export function BotShortcuts({ macos, lists, select, credentialRequests, showHints, switchSpace }: Props) {
  const { visible: bots, spaces, currentSpace } = lists;
  const openBot = useOpenBot(select, credentialRequests);
  const handleKey = useEffectEvent((event: KeyboardEvent) => {
    if (event.altKey) {
      if (spaces.length && (event.key === "ArrowLeft" || event.key === "ArrowRight")) {
        event.preventDefault();
        stepSpace({ spaces, currentSpace, switchSpace }, event.key === "ArrowLeft" ? -1 : 1);
      }
      return;
    }
    if (!/^Digit[1-9]$/.test(event.code)) return;
    const bot = bots[Number(event.code.at(-1)) - 1];
    if (!bot) return;
    event.preventDefault();
    openBot(bot.id);
  });

  useEffect(() => {
    let composing = false;
    let hints: ReturnType<typeof setTimeout> | "visible" | undefined;
    const hide = () => {
      if (hints === "visible") showHints(false);
      else if (hints !== undefined) clearTimeout(hints);
      hints = undefined;
    };
    const modifier = macos ? "Meta" : "Control";
    const keydown = (event: KeyboardEvent) => {
      // Windows repeats a held modifier.
      if (event.repeat && event.key === modifier) return;
      hide();
      if (event.metaKey !== macos || event.ctrlKey === macos || event.shiftKey || event.defaultPrevented
        || event.isComposing || composing || shortcutsBlocked()) return;
      if (event.key === modifier && !event.altKey) {
        hints = setTimeout(() => {
          hints = shortcutsBlocked() ? undefined : "visible";
          if (hints === "visible") showHints(true);
        }, hintDelayMs);
      } else {
        handleKey(event);
      }
    };
    const checkModifier = (event: KeyboardEvent | PointerEvent) => {
      if (!(macos ? event.metaKey : event.ctrlKey)) hide();
    };
    const reset = () => { composing = false; hide(); };
    const controller = new AbortController();
    const { signal } = controller;
    window.addEventListener("compositionstart", () => { composing = true; hide(); }, { signal, capture: true });
    window.addEventListener("compositionend", reset, { signal, capture: true });
    window.addEventListener("blur", reset, { signal });
    document.addEventListener("visibilitychange", reset, { signal });
    // Workspace shortcuts must run before a Sheet consumes composite navigation keys.
    window.addEventListener("keydown", keydown, { signal, capture: true });
    window.addEventListener("keyup", checkModifier, { signal, capture: true });
    window.addEventListener("pointermove", checkModifier, { signal, capture: true });
    window.addEventListener("focusin", () => { if (shortcutsBlocked()) hide(); }, { signal });
    return () => {
      controller.abort();
      hide();
    };
  }, [macos, showHints]);
  return null;
}
