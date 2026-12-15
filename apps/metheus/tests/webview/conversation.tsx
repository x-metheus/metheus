import "../../src/index.css";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { ConversationMessage } from "@/components/AgentConversation";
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

const output = document.querySelector("output")!;
checkScroll().then(() => { output.value = "PASS"; }, error => {
  output.value = `FAIL — ${error.message}`;
  throw error;
});
