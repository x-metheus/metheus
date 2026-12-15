import { useRef, type KeyboardEvent } from "react";

function openMenu(event: KeyboardEvent<HTMLElement>) {
  if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
  event.preventDefault();
  const { left, bottom } = event.currentTarget.getBoundingClientRect();
  event.currentTarget.dispatchEvent(new window.MouseEvent("contextmenu", {
    bubbles: true, cancelable: true, clientX: left, clientY: bottom,
  }));
}

export function useSidebarMenu(neighbor: () => HTMLElement | null) {
  const button = useRef<HTMLButtonElement>(null);
  const returnFocus = () => button.current ?? neighbor();
  return { button, returnFocus, openMenu };
}
