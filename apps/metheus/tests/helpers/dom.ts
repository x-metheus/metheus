import { Window } from "happy-dom";

// Base UI enables its layout effects only when a document exists at module load time.
// Tests that render into the DOM install and restore their own Window.
const browser = new Window();
Object.assign(globalThis, { document: browser.document, HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node });

// React DOM detects support for input events when it loads.
const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
Object.assign(globalThis, { window: browser });
try {
  await import("react-dom/client");
} finally {
  if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
  else Reflect.deleteProperty(globalThis, "window");
}
