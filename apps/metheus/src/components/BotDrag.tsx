import { AutoScroller, Cursor, PointerActivationConstraints, PreventSelection } from "@dnd-kit/dom";
import { DragDropProvider, PointerSensor, useDragDropManager, useDragDropMonitor } from "@dnd-kit/react";
import { cn } from "cn";
import { createContext, useContext, useLayoutEffect, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import type { AgentBot, BotUpdate } from "../lib/agentDaemon.ts";
import { botDrop, type BotTarget } from "../lib/botDrop.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

const sensors = [PointerSensor.configure({
  activationConstraints: [new PointerActivationConstraints.Distance({ value: 6 })],
  preventActivation: event => event.ctrlKey || event.pointerType === "touch",
})];
// Keep the source in its list. The preview follows the pointer independently,
// without the default clone, drop animation or keyboard instructions.
const plugins = [AutoScroller, Cursor, PreventSelection];
const Dragging = createContext(false);
const OverDot = createContext<string | undefined>(undefined);

export function useBotOverDot() {
  return useContext(OverDot);
}

export function PinTarget() {
  const { locale } = useDisplayLanguage();
  return useContext(Dragging) && <div data-bot-drop="pins"
    className="absolute inset-1 grid place-items-center rounded-xl border border-dashed border-sidebar-primary bg-sidebar text-center text-xs text-sidebar-foreground">
    {translate(locale, "conversation.nav.dropToPin")}
  </div>;
}

type Point = { x: number; y: number };
type Hit = { target: BotTarget; anchor?: HTMLElement; edge?: string; dot?: string; name?: string };

// Hit-test the pointer, not the preview. Rows, a wrapping grid and empty lists
// share one insertion rule, even while their scroll offsets are changing.
function hitTest({ x, y }: Point, space: string | undefined): Hit | undefined {
  const area = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-bot-drop]");
  if (!area) return;
  const kind = area.dataset.botDrop;
  if (kind === "dot") {
    const dot = area.dataset.space ?? "";
    return { target: dot ? { kind, space: dot } : { kind }, dot, name: area.getAttribute("aria-label") ?? "" };
  }
  const grid = kind === "grid";
  const target: BotTarget = kind === "rows" ? { kind: "space", ...(space && { space }) } : { kind: "pins" };
  const buttons = Array.from(area.querySelectorAll<HTMLElement>("[data-bot-id]"));
  const before = buttons.find(button => {
    const rect = button.getBoundingClientRect();
    return grid ? y < rect.top || (y <= rect.bottom && x < rect.left + rect.width / 2) : y < rect.top + rect.height / 2;
  });
  if (before?.dataset.botId) target.before = before.dataset.botId;
  const anchor = (before ?? buttons.at(-1))?.parentElement;
  if (!anchor) return { target };
  const edge = grid ? (before ? "inset-y-0 left-0 w-0.5" : "inset-y-0 right-0 w-0.5")
    : (before ? "inset-x-0 top-0 h-0.5" : "inset-x-0 bottom-0 h-0.5");
  return { target, anchor, edge };
}

function Preview({ bot, space, setDot }: {
  bot: AgentBot | undefined; space: string | undefined; setDot: (id: string | undefined) => void;
}) {
  const manager = useDragDropManager()!;
  const [point, setPoint] = useState<Point>(manager.dragOperation.position.current);
  useDragDropMonitor({ onDragMove: ({ to }) => { if (to) setPoint(to); } });
  useLayoutEffect(() => {
    if (!bot) { manager.actions.stop({ canceled: true }); return; }
    const refresh = () => setPoint({ ...manager.dragOperation.position.current });
    document.addEventListener("scroll", refresh, true);
    return () => document.removeEventListener("scroll", refresh, true);
  }, [bot, manager]);
  const hit = hitTest(point, space);
  useLayoutEffect(() => setDot(hit?.dot), [hit?.dot, setDot]);
  if (!bot) return null;
  return <>
    {hit?.anchor && createPortal(<span className={cn("pointer-events-none absolute rounded-full bg-sidebar-primary", hit.edge)} />, hit.anchor)}
    {createPortal(<div aria-hidden="true"
      className="pointer-events-none fixed z-50 max-w-48 truncate rounded-lg bg-popover px-3 py-1.5 text-sm text-popover-foreground shadow-md ring-1 ring-foreground/10"
      style={{ left: point.x + 12, top: Math.max(4, point.y - 36) }}>{hit?.name ?? bot.name}</div>, document.body)}
  </>;
}

export function BotDrag({ bots, space, place, children }: {
  bots: AgentBot[]; space: string | undefined; place: (bot: AgentBot, index: number, patch: BotUpdate) => void; children: ReactNode;
}) {
  const [dragging, setDragging] = useState<string>();
  const [dot, setDot] = useState<string>();
  return <DragDropProvider sensors={sensors} plugins={plugins}
    onDragStart={({ operation }) => { if (operation.source) setDragging(String(operation.source.id)); }}
    onDragEnd={({ operation, nativeEvent, canceled }) => {
      setDragging(undefined);
      setDot(undefined);
      if (canceled || !operation.source) return;
      const index = bots.findIndex(bot => bot.id === operation.source?.id);
      const bot = bots[index];
      const hit = hitTest(nativeEvent instanceof window.PointerEvent
        ? { x: nativeEvent.clientX, y: nativeEvent.clientY } : operation.position.current, space);
      const patch = bot && hit && botDrop(bots, bot.id, hit.target);
      if (bot && patch) place(bot, index, patch);
    }}>
    <Dragging.Provider value={!!dragging}><OverDot.Provider value={dot}>{children}</OverDot.Provider></Dragging.Provider>
    {dragging && <Preview bot={bots.find(bot => bot.id === dragging)} space={space} setDot={setDot} />}
  </DragDropProvider>;
}
