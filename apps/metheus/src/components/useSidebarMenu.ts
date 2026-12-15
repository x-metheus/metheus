import { useLayoutEffect, useRef, type KeyboardEvent, type RefObject } from "react";

function openMenu(event: KeyboardEvent<HTMLElement>) {
  if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
  event.preventDefault();
  const { left, bottom } = event.currentTarget.getBoundingClientRect();
  event.currentTarget.dispatchEvent(new window.MouseEvent("contextmenu", {
    bubbles: true, cancelable: true, clientX: left, clientY: bottom,
  }));
}

export type SidebarMenuTarget = {
  ref: (button: HTMLButtonElement | null) => void;
  returnFocus: () => false;
  onKeyDown: typeof openMenu;
};

export function useSidebarMenu(items: { id: string | undefined }[], fallback: RefObject<HTMLButtonElement | null>) {
  const buttons = useRef(new Map<string | undefined, HTMLButtonElement>());
  const order = useRef(items);
  useLayoutEffect(() => { order.current = items; }, [items]);
  return function target(index: number): SidebarMenuTarget {
    const id = items[index]!.id;
    function returnFocus() {
      // Resolve after React has attached replacement buttons. Respect focus taken by an editor or dialog.
      queueMicrotask(() => {
        if (document.activeElement !== document.body) return;
        const current = order.current;
        const neighbor = current[Math.min(index, current.length - 1)];
        const button = buttons.current.get(id) ?? (neighbor && buttons.current.get(neighbor.id)) ?? fallback.current;
        button?.focus({ preventScroll: true });
      });
      return false as const;
    }
    function ref(button: HTMLButtonElement | null) {
      if (button) buttons.current.set(id, button);
      else {
        if (buttons.current.get(id) === document.activeElement) returnFocus();
        buttons.current.delete(id);
      }
    }
    return { ref, returnFocus, onKeyDown: openMenu };
  };
}
