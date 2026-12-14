import { createRoot } from "react-dom/client";
import { Avatar, resolveIdentity, type AvatarFrame, type AvatarIdentity, type AvatarProps } from "@metheus/avatar";
import { pixelbot } from "@metheus/avatar/styles/pixelbot";

let root: ReturnType<typeof createRoot> | undefined;
Object.assign(window, {
  show(size: number, frame?: AvatarFrame, choices?: Partial<AvatarIdentity>, detail?: AvatarProps["detail"]) {
    root ??= createRoot(document.body);
    root.render(<Avatar definition={pixelbot} identity={resolveIdentity(pixelbot, choices)}
      size={size} detail={detail} frame={frame} label="Preview" />);
  },
  hide() {
    root?.unmount();
    root = undefined;
  },
});
