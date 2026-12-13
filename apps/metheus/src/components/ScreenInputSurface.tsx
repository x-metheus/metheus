import { useEffect, useRef, type KeyboardEvent, type PointerEvent } from "react";
import type { ScreenInput } from "../lib/agentDaemon.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

type Props = { jpeg: string; actual: boolean; send: (input: ScreenInput) => void; disconnect: () => void };

function coordinates(image: HTMLImageElement, event: { clientX: number; clientY: number }, dragging = false) {
  const rect = image.getBoundingClientRect();
  const scale = Math.min(rect.width / 1280, rect.height / 800);
  if (!scale) return;
  const x = Math.floor((event.clientX - rect.left - (rect.width - 1280 * scale) / 2) / scale);
  const y = Math.floor((event.clientY - rect.top - (rect.height - 800 * scale) / 2) / scale);
  if (!dragging && (x < 0 || y < 0 || x >= 1280 || y >= 800)) return;
  return { x: Math.max(0, Math.min(1279, x)), y: Math.max(0, Math.min(799, y)) };
}

const physicalKey = /^(?:Key[A-Z]|Digit[0-9]|F(?:[1-9]|1[012])|Arrow(?:Left|Right|Up|Down)|(?:Control|Shift|Alt|Meta)(?:Left|Right)|Enter|NumpadEnter|Space|Tab|Escape|Backspace|Delete|Home|End|PageUp|PageDown|Insert|Minus|Equal|Backquote|BracketLeft|BracketRight|Backslash|Semicolon|Quote|Comma|Period|Slash)$/;

export function ScreenInputSurface({ jpeg, actual, send, disconnect }: Props) {
  const { locale } = useDisplayLanguage();
  const image = useRef<HTMLImageElement>(null);
  const keyboard = useRef<HTMLTextAreaElement>(null);
  const keys = useRef(new Set<string>());
  const buttons = useRef(new Set<number>());
  useEffect(() => {
    const target = image.current!;
    function wheel(event: WheelEvent) {
      const point = coordinates(target, event);
      if (!point || (!event.deltaX && !event.deltaY)) return;
      event.preventDefault();
      send({ action: "event", event: { kind: "wheel", ...point, dx: Math.sign(event.deltaX), dy: Math.sign(event.deltaY) } });
    }
    const field = keyboard.current!;
    function commit() {
      const chars = Array.from(field.value);
      field.value = "";
      for (let i = 0; i < chars.length; i += 16) send({ action: "input", text: chars.slice(i, i + 16).join("") });
    }
    function input(event: Event) {
      if (!(event as InputEvent).isComposing) commit();
    }
    // Some WebViews send the final input before compositionend, still
    // marked as composing. Consume the field once in either event order.
    function composed(event: CompositionEvent) {
      if (!event.data) field.value = "";
      else commit();
    }
    field.addEventListener("input", input);
    field.addEventListener("compositionend", composed);
    target.addEventListener("wheel", wheel, { passive: false });
    return () => {
      target.removeEventListener("wheel", wheel);
      field.removeEventListener("input", input);
      field.removeEventListener("compositionend", composed);
    };
  }, [send]);

  function pointer(event: PointerEvent<HTMLImageElement>) {
    const held = buttons.current;
    const point = coordinates(event.currentTarget, event, held.size > 0);
    if (!point) return;
    if (event.type === "pointermove") return send({ action: "event", event: { kind: "move", ...point } });
    if (event.button < 0 || event.button > 2) return;
    event.preventDefault();
    const button = event.button + 1;
    const pressed = event.type === "pointerdown";
    if (pressed) {
      keyboard.current?.focus({ preventScroll: true });
      event.currentTarget.setPointerCapture?.(event.pointerId);
      held.add(button);
    } else if (!held.delete(button)) return;
    send({ action: "event", event: { kind: "button", ...point, button, pressed } });
  }

  function key(event: KeyboardEvent<HTMLTextAreaElement>) {
    event.stopPropagation();
    const { code } = event;
    const pressed = event.type === "keydown";
    if (pressed) {
      // Let the platform IME and local keyboard layout produce printable text.
      if (event.nativeEvent.isComposing || event.key === "Process" || event.key === "Dead") return;
      if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey && !keys.current.size) return;
      if (!physicalKey.test(code)) return;
      keys.current.add(code);
    } else if (!keys.current.delete(code)) return;
    event.preventDefault();
    send({ action: "event", event: { kind: "key", code, pressed } });
  }

  return <>
    <img ref={image} alt={translate(locale, "botScreen.title")} draggable={false}
      className={actual ? "m-auto max-w-none shrink-0 touch-none" : "size-full touch-none object-contain"}
      src={`data:image/jpeg;base64,${jpeg}`} onError={disconnect}
      onContextMenu={event => event.preventDefault()} onPointerMove={pointer} onPointerDown={pointer} onPointerUp={pointer}
      onPointerCancel={disconnect} onLostPointerCapture={() => { if (buttons.current.size) disconnect(); }} />
    {/* Override sr-only's nowrap so WebKit preserves typed spaces as U+0020. */}
    <textarea ref={keyboard} className="sr-only whitespace-pre-wrap" aria-label={translate(locale, "botScreen.title")}
      autoComplete="off" autoCapitalize="off" spellCheck={false} onKeyDown={key} onKeyUp={key}
      onBlur={() => {
        for (const code of keys.current) send({ action: "event", event: { kind: "key", code, pressed: false } });
        keys.current.clear();
      }} />
  </>;
}
