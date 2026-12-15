import "../../src/index.css";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { createRef } from "react";
import { ConversationMessage } from "@/components/AgentConversation";
import { ConversationInput } from "@/components/ConversationInput";
import { InputGroupButton } from "@/components/ui/input-group";
import { MessageScroller, MessageScrollerContent, MessageScrollerItem, MessageScrollerProvider, MessageScrollerViewport } from "@/components/ui/message-scroller";
import { DisplayLanguageProvider } from "@/lib/i18n/displayLanguage";

const root = createRoot(document.querySelector("main")!);
function render(count: number) {
  flushSync(() => root.render(<DisplayLanguageProvider preferredLanguages={["en"]}>
    <MessageScrollerProvider autoScroll defaultScrollPosition="end">
      <MessageScroller>
        <MessageScrollerViewport preserveScrollOnPrepend className="flex flex-col">
          <MessageScrollerContent className="min-h-0 flex-[1_0_auto] gap-6 px-4 pt-14 pb-6">
            {Array.from({ length: count }, (_, index) => {
              const id = String(100 - count + index);
              return <MessageScrollerItem key={id} messageId={id}>
                <ConversationMessage message={{ role: "assistant", text: `Message ${id}` }} />
              </MessageScrollerItem>;
            })}
          </MessageScrollerContent>
        </MessageScrollerViewport>
      </MessageScroller>
    </MessageScrollerProvider>
  </DisplayLanguageProvider>));
}

async function settle() {
  for (let frame = 0; frame < 6; frame++) await new Promise(requestAnimationFrame);
}

async function checkScroll() {
  render(30);
  await document.fonts.ready;
  await settle();
  const viewport = document.querySelector<HTMLElement>('[data-slot="message-scroller-viewport"]')!;
  const rows = [...viewport.querySelectorAll('[data-slot="message-scroller-item"]')];
  if (viewport.scrollTop < 80) throw new Error("Expected to start at the end of a scrollable conversation");

  // Track the same visible row, since a change in scrollTop alone can be valid anchoring.
  for (let step = 0; step < 60 && viewport.scrollTop > 0; step++) {
    const row = rows.find(item => item.getBoundingClientRect().top >= viewport.getBoundingClientRect().top)!;
    const top = row.getBoundingClientRect().top;
    const distance = Math.min(viewport.scrollTop, 80);
    viewport.scrollTop -= distance;
    await settle();
    const moved = row.getBoundingClientRect().top - top;
    if (Math.abs(moved - distance) > 1) throw new Error(`Scrolled up ${distance}px but the message moved ${moved}px`);
  }
  if (viewport.scrollTop > 1) throw new Error("Did not reach the oldest message");
  const anchor = rows[0]!;
  const top = anchor.getBoundingClientRect().top;
  render(60);
  await settle();
  if (Math.abs(anchor.getBoundingClientRect().top - top) > 1) throw new Error("Prepending history moved the first visible message");
}

async function checkComposer() {
  const ref = createRef<HTMLTextAreaElement>();
  function draft(value: string, width = 360) {
    flushSync(() => root.render(<div style={{ width }}>
      <ConversationInput ref={ref} value={value} onChange={() => {}} placeholder="Message Bot…">
        <InputGroupButton size="icon-sm">+</InputGroupButton>
        <InputGroupButton size="icon-sm">↑</InputGroupButton>
      </ConversationInput>
    </div>));
  }
  draft("");
  const input = ref.current!;
  const group = input.parentElement!;
  const [attach, send] = group.querySelectorAll("button");
  function checkLayout(expanded: boolean) {
    const text = input.getBoundingClientRect();
    const left = attach!.getBoundingClientRect();
    const right = send!.getBoundingClientRect();
    const fits = expanded ? text.bottom <= left.top : left.right <= text.left && text.right <= right.left && text.top < left.bottom;
    if (!fits || left.top !== right.top) throw new Error(`Expected ${expanded ? "stacked" : "inline"} composer buttons`);
  }
  checkLayout(false);
  const height = input.clientHeight;
  const border = () => [getComputedStyle(group).borderColor, getComputedStyle(group).boxShadow].join();
  const resting = border();
  input.focus();
  await settle();
  if (border() !== resting) throw new Error("Focusing the composer changed its border or shadow");
  draft("1");
  checkLayout(false);
  draft("1\n");
  checkLayout(true);
  if (input.clientHeight < 2 * height) throw new Error("A trailing newline did not add a line");
  draft("1");
  checkLayout(false);
  const long = "M".repeat(36);
  draft(long);
  checkLayout(true);
  if (input.clientHeight <= height) throw new Error("Wrapped text did not grow the composer");
  draft(long, 640);
  await settle();
  checkLayout(false);
  draft(long);
  await settle();
  checkLayout(true);
  draft("line\n".repeat(30));
  if (input.scrollHeight <= input.clientHeight) throw new Error("Long drafts should scroll within the composer");
  draft("");
  checkLayout(false);
  if (input.clientHeight !== height || document.activeElement !== input) throw new Error("The composer did not shrink with focus intact");
}

const output = document.querySelector("output")!;
checkScroll().then(checkComposer).then(() => { output.value = "PASS"; }, error => {
  output.value = `FAIL — ${error.message}`;
  throw error;
});
