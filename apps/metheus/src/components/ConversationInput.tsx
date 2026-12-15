import { useLayoutEffect, type ComponentProps, type ReactElement, type ReactNode, type RefObject } from "react";
import { InputGroup, InputGroupAddon, InputGroupTextarea } from "@/components/ui/input-group";

type ConversationInputProps = Omit<ComponentProps<typeof InputGroupTextarea>, "ref" | "value" | "className" | "rows" | "children"> & {
  ref: RefObject<HTMLTextAreaElement | null>;
  value: string;
  attachments?: ReactNode;
  children: [attach: ReactElement, send: ReactElement];
};

function fitDraft(input: HTMLTextAreaElement) {
  if (input.style.height) input.style.height = "";
  if (!input.value) {
    input.removeAttribute("data-expanded");
    return;
  }
  // Leave a scrolling draft alone while it still wraps at full width.
  if (input.hasAttribute("data-expanded") && input.clientHeight > Math.round(parseFloat(getComputedStyle(input).lineHeight))) return;

  // Test the space between the buttons. Moving them below the draft makes it wider.
  input.removeAttribute("data-expanded");
  if (input.scrollHeight <= input.clientHeight) return;
  input.setAttribute("data-expanded", "");
  if (!CSS.supports("field-sizing", "content")) input.style.height = `${input.scrollHeight}px`;
}

export function ConversationInput({ ref, value, attachments, children, ...props }: ConversationInputProps) {
  useLayoutEffect(() => {
    if (ref.current) fitDraft(ref.current);
  }, [ref, value]);

  useLayoutEffect(() => {
    const input = ref.current;
    if (!input?.parentElement || typeof ResizeObserver === "undefined") return;
    let width = 0;
    let frame = 0;
    const observer = new ResizeObserver(([entry]) => {
      if (!entry || width === entry.contentRect.width) return;
      width = entry.contentRect.width;
      // Changing the group's height during observer delivery would trigger a resize loop.
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => fitDraft(input));
    });
    observer.observe(input.parentElement);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [ref]);

  return <InputGroup className="grid grid-flow-dense grid-cols-[auto_minmax(0,1fr)_auto] gap-1.5 overflow-hidden rounded-3xl bg-muted p-1.5 has-[[data-slot=input-group-control]:focus-visible]:border-transparent has-[[data-slot=input-group-control]:focus-visible]:ring-0">
    {attachments && <InputGroupAddon align="block-start" className="col-span-full min-w-0 px-1 py-0.5">{attachments}</InputGroupAddon>}
    <InputGroupTextarea {...props} ref={ref} value={value} rows={1}
      className="col-start-2 h-[1lh] max-h-40 min-h-0 min-w-0 overflow-hidden p-0 data-expanded:col-span-full data-expanded:mt-1 data-expanded:h-auto data-expanded:overflow-y-auto data-expanded:px-1" />
    <InputGroupAddon align="block-end" className="contents [&>button:last-child]:col-start-3">{children}</InputGroupAddon>
  </InputGroup>;
}
