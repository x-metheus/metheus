import { act } from "react";

// Happy DOM has no layout engine and assigning scrollTop doesn't emit a scroll event.
export function scrollGeometry(view: HTMLElement, { scrollHeight, clientHeight }: Pick<HTMLElement, "scrollHeight" | "clientHeight">) {
  Object.defineProperties(view, {
    scrollHeight: { configurable: true, value: scrollHeight },
    clientHeight: { configurable: true, value: clientHeight },
  });
  return async (top: number) => {
    await act(async () => {
      view.scrollTop = top;
      view.dispatchEvent(new window.Event("scroll"));
    });
  };
}
