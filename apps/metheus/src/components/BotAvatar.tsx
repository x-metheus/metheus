import { Avatar, resolveIdentity, type AvatarFrame, type AvatarProps } from "@metheus/avatar";
import { catalog } from "@metheus/avatar/catalog";
import { memo, useMemo } from "react";

const defaultStyle = catalog.get("pixelbot")!;

type BotAvatarProps = Pick<AvatarProps, "size" | "detail"> & { botId: string; frame?: AvatarFrame | undefined };

/** Decorative and still unless the host supplies a live Conversation frame. */
export const BotAvatar = memo(function BotAvatar({ botId, frame, ...display }: BotAvatarProps) {
  const identity = useMemo(() => resolveIdentity(defaultStyle, { seed: botId }), [botId]);
  return <Avatar definition={defaultStyle} identity={identity} {...display} {...(frame && { frame })}
    mode={frame?.pose === "unknown" ? "static" : "full"} />;
});
