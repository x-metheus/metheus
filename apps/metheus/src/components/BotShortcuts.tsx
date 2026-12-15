import { useEffect, useEffectEvent, type ComponentProps } from "react";
import { useOpenBot, type AgentBotNav } from "./AgentBotNav.tsx";
import { stepSpace, type SpaceNavigation } from "./spaceNavigation.ts";

type Props = Pick<ComponentProps<typeof AgentBotNav>, "bots" | "select" | "credentialRequests"> & SpaceNavigation & {
  macos: boolean;
  showHints: (visible: boolean) => void;
};

function blocked() {
  // ScreenDisplay gives the controlled noVNC canvas an application region.
  return document.activeElement?.closest('[role="application"]') || document.querySelector(
    '[role="dialog"]:not([data-sidebar="sidebar"]), [role="alertdialog"], [role="menu"], [role="listbox"]',
  );
}

export function BotShortcuts({ macos, bots, select, credentialRequests, showHints, ...navigation }: Props) {
  const openBot = useOpenBot(select, credentialRequests);
  const handleKey = useEffectEvent((event: KeyboardEvent) => {
    if (event.altKey) {
      if (navigation.spaces.length && (event.key === "ArrowLeft" || event.key === "ArrowRight")) {
        event.preventDefault();
        stepSpace(navigation, event.key === "ArrowLeft" ? -1 : 1);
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
    let timer: ReturnType<typeof setTimeout> | undefined;
    const hide = () => {
      if (!timer) return;
      clearTimeout(timer);
      timer = undefined;
      showHints(false);
    };
    const keydown = (event: KeyboardEvent) => {
      hide();
      if (event.metaKey !== macos || event.ctrlKey === macos || event.shiftKey || event.defaultPrevented
        || event.isComposing || composing || blocked()) return;
      if (event.key === (macos ? "Meta" : "Control") && !event.altKey && !event.repeat) {
        timer = setTimeout(() => {
          if (blocked()) return;
          showHints(true);
          // System shortcuts can swallow keyup without blurring the window.
          timer = setTimeout(hide, 8000);
        }, 250);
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
    window.addEventListener("keydown", keydown, { signal });
    window.addEventListener("keyup", checkModifier, { signal, capture: true });
    window.addEventListener("pointermove", checkModifier, { signal, capture: true });
    window.addEventListener("focusin", () => { if (timer && blocked()) hide(); }, { signal });
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [macos, showHints]);
  return null;
}
