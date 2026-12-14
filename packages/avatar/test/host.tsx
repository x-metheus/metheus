import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import { Avatar, AvatarClock, type AvatarFrame, type AvatarProps } from "@metheus/avatar";
import { pixelbot } from "@metheus/avatar/styles/pixelbot";

let root: ReturnType<typeof createRoot> | undefined;
Object.assign(window, {
  AvatarClock,
  show(size: number, frame?: AvatarFrame, options: Partial<AvatarProps> = {}) {
    root ??= createRoot(document.body);
    flushSync(() => root!.render(<Avatar definition={pixelbot} size={size} frame={frame} label="Preview" {...options} />));
  },
  hide() {
    root?.unmount();
    root = undefined;
  },
});
