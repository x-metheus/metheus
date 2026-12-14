import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { Avatar, AvatarClock, resolveIdentity, type AvatarFrame, type AvatarIdentity, type AvatarProps } from "@metheus/avatar";
import { pixelbot } from "@metheus/avatar/styles/pixelbot";

let root: ReturnType<typeof createRoot> | undefined;
Object.assign(window, {
  AvatarClock,
  show(size: number, frame?: AvatarFrame, choices?: Partial<AvatarIdentity>, detail?: AvatarProps["detail"],
    options?: Partial<AvatarProps>) {
    root ??= createRoot(document.body);
    flushSync(() => root!.render(<Avatar definition={pixelbot} identity={resolveIdentity(pixelbot, choices)}
      size={size} detail={detail ?? "auto"} {...(frame && { frame })} label="Preview" {...options} />));
  },
  hide() {
    root?.unmount();
    root = undefined;
  },
});
