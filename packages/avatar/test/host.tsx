import { createRoot } from "react-dom/client";
import { Avatar, type AvatarFrame } from "@metheus/avatar";
import { pixelbot } from "@metheus/avatar/styles/pixelbot";

let root: ReturnType<typeof createRoot> | undefined;
Object.assign(window, {
  show(size: number, frame?: AvatarFrame) {
    root ??= createRoot(document.body);
    root.render(<Avatar definition={pixelbot} size={size} frame={frame} label="Preview" />);
  },
  hide() {
    root?.unmount();
    root = undefined;
  },
});
