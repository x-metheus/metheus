import { Avatar, resolveIdentity, type AvatarProps } from "@metheus/avatar";
import { catalog } from "@metheus/avatar/catalog";
import { memo } from "react";

const defaultStyle = catalog.get("pixelbot")!;

type BotAvatarProps = Pick<AvatarProps, "size" | "detail"> & { botId: string };

/** Decorative still beside the Bot name or the host's localized status. */
export const BotAvatar = memo(function BotAvatar({ botId, ...display }: BotAvatarProps) {
  const identity = resolveIdentity(defaultStyle, { seed: botId });
  return <Avatar definition={defaultStyle} identity={identity} {...display} />;
});
