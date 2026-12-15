import { AutoScroller, Cursor, PointerActivationConstraints, PreventSelection } from "@dnd-kit/dom";
import { DragDropProvider, PointerSensor, type DragDropManager } from "@dnd-kit/react";
import { cn } from "cn";
import { createContext, useContext, useLayoutEffect, useMemo, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { SidebarMenuItem } from "@/components/ui/sidebar";
import type { BotLists } from "./useBotLists.ts";
import { botDrop, type BotTarget } from "../lib/botDrop.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

const sensors = [PointerSensor.configure({
  activationConstraints: [new PointerActivationConstraints.Distance({ value: 6 })],
  preventActivation: event => event.ctrlKey || event.pointerType === "touch",
})];
// The source stays in its list while the preview follows the pointer.
const plugins = [AutoScroller, Cursor, PreventSelection];

type DropArea = "pins" | "rows";
type DropSlot = { area: DropArea; before: string | undefined };
type SlotVariant = "row" | "tile" | "icon";

const PinDrop = createContext<"idle" | "active" | undefined>(undefined);
const OverDot = createContext<string | undefined>(undefined);
const DropSlotContext = createContext<DropSlot | undefined>(undefined);

function slotClass(variant: SlotVariant) {
  return cn(
    "pointer-events-none shrink-0 border border-dashed border-sidebar-foreground/12 bg-sidebar-accent/70",
    variant === "icon" ? "size-14 rounded-2xl" : variant === "tile" ? "h-full w-full rounded-xl" : "h-16 w-full rounded-xl",
  );
}

export function useBotOverDot() {
  return useContext(OverDot);
}

export function PinTarget() {
  const { locale } = useDisplayLanguage();
  const state = useContext(PinDrop);
  return state && <div data-bot-drop="pins" data-drop-state={state}
    className="absolute inset-1 grid place-items-center rounded-xl border border-dashed border-sidebar-foreground/12 bg-sidebar-accent px-2 text-center text-xs text-muted-foreground motion-full:transition-colors motion-full:duration-(--motion-fast) data-[drop-state=active]:border-sidebar-foreground/22 data-[drop-state=active]:bg-secondary data-[drop-state=active]:text-sidebar-foreground">
    {translate(locale, "conversation.nav.dropToPin")}
  </div>;
}

export function BotDropSlot({ area, variant }: { area: DropArea; variant: SlotVariant }) {
  const slot = useContext(DropSlotContext);
  return slot?.area === area ? <div aria-hidden="true" data-bot-drop-indicator="" className={slotClass(variant)} /> : null;
}

export function BotDropItems<T extends { id: string }>({ area, items, variant, render }: {
  area: DropArea;
  items: readonly T[];
  variant: SlotVariant;
  render: (item: T, index: number) => ReactNode;
}) {
  const slot = useContext(DropSlotContext);
  const nodes = items.map((item, index) => render(item, index));
  if (slot?.area === area) {
    const index = slot.before ? items.findIndex(item => item.id === slot.before) : items.length;
    if (index >= 0) {
      nodes.splice(index, 0, <SidebarMenuItem key="__bot-drop-slot" aria-hidden="true" data-bot-drop-indicator=""
        className={slotClass(variant)} />);
    }
  }
  return nodes;
}

type Point = { x: number; y: number };
type Hit = { target: BotTarget; hasItems: boolean };
type Drag = { id: string; point: Point; manager: DragDropManager };

// Browser hit testing respects scroll clipping. The visible list determines insertion gaps, including grid wraps.
function hitTest({ x, y }: Point, space: string | undefined): Hit | undefined {
  const area = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-bot-drop]");
  if (!area) return;
  const kind = area.dataset.botDrop;
  if (kind === "dot") {
    const dot = area.dataset.space ?? "";
    return { target: dot ? { kind, space: dot } : { kind }, hasItems: false };
  }
  const grid = kind === "grid";
  const target: BotTarget = kind === "rows" ? { kind: "space", ...(space && { space }) } : { kind: "pins" };
  const buttons = Array.from(area.querySelectorAll<HTMLElement>("[data-bot-id]"));
  const before = buttons.find(button => {
    const rect = button.getBoundingClientRect();
    return grid ? y < rect.top || (y <= rect.bottom && x < rect.left + rect.width / 2) : y < rect.top + rect.height / 2;
  });
  if (before?.dataset.botId) target.before = before.dataset.botId;
  return { target, hasItems: buttons.length > 0 };
}

function Preview({ name, point }: { name: string; point: Point }) {
  return createPortal(<div aria-hidden="true"
    className="pointer-events-none fixed z-50 max-w-48 truncate rounded-lg bg-popover px-3 py-1.5 text-sm text-popover-foreground shadow-md ring-1 ring-foreground/10"
    style={{ left: point.x + 12, top: Math.max(4, point.y - 36) }}>{name}</div>, document.body);
}

export function BotDrag({ lists, children }: { lists: BotLists; children: ReactNode }) {
  const { locale } = useDisplayLanguage();
  const { visible: bots, currentSpace: space, spaces, placement } = lists;
  const [drag, setDrag] = useState<Drag>();
  const bot = drag && bots.find(bot => bot.id === drag.id);
  const [hit, setHit] = useState<Hit>();
  const dot = hit?.target.kind === "dot" ? hit.target.space ?? "" : undefined;
  const pinDrop = drag ? (hit?.target.kind === "pins" && !hit.hasItems ? "active" : "idle") : undefined;
  const slotArea: DropArea | undefined = drag && hit && hit.target.kind !== "dot"
    && (hit.target.kind !== "pins" || hit.hasItems)
    && botDrop(bots, drag.id, hit.target)
    ? (hit.target.kind === "pins" ? "pins" : "rows")
    : undefined;
  const slotBefore = slotArea && hit?.target.kind !== "dot" ? hit?.target.before : undefined;
  const slot = useMemo<DropSlot | undefined>(
    () => slotArea ? { area: slotArea, before: slotBefore } : undefined,
    [slotArea, slotBefore],
  );
  const label = dot === "" ? translate(locale, "conversation.nav.home") : spaces.find(item => item.id === dot)?.name;
  useLayoutEffect(() => {
    if (!drag) return;
    if (!bot) { drag.manager.actions.stop({ canceled: true }); return; }
    // A list update can replace the row under a stationary pointer.
    const measure = () => setHit(hitTest(drag.point, space));
    measure();
    document.addEventListener("scroll", measure, true);
    window.addEventListener("resize", measure);
    return () => {
      document.removeEventListener("scroll", measure, true);
      window.removeEventListener("resize", measure);
    };
  }, [drag, bot, bots, space]);
  return <DragDropProvider sensors={sensors} plugins={plugins}
    onDragStart={({ operation }, manager) => {
      if (operation.source) setDrag({ id: String(operation.source.id), point: operation.position.current, manager });
    }}
    onDragMove={({ to }) => { if (to) setDrag(current => current && { ...current, point: to }); }}
    onDragEnd={({ operation, nativeEvent, canceled }) => {
      setDrag(undefined);
      setHit(undefined);
      if (canceled || !operation.source) return;
      const id = String(operation.source.id);
      const hit = hitTest(nativeEvent instanceof window.PointerEvent
        ? { x: nativeEvent.clientX, y: nativeEvent.clientY } : operation.position.current, space);
      const patch = hit && botDrop(bots, id, hit.target);
      if (patch) placement.mutate({ id, patch });
    }}>
    <PinDrop.Provider value={pinDrop}>
      <OverDot.Provider value={dot}>
        <DropSlotContext.Provider value={slot}>{children}</DropSlotContext.Provider>
      </OverDot.Provider>
    </PinDrop.Provider>
    {drag && bot && <Preview name={label ?? bot.name} point={drag.point} />}
  </DragDropProvider>;
}
