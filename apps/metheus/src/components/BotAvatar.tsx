import { Avatar, DefinitionError, resolveIdentity, type AvatarProps } from "@metheus/avatar";
import { catalog } from "@metheus/brand-avatars/catalog";
import { memo } from "react";
import type { AgentBot } from "../lib/agentDaemon.ts";

const defaultStyle = catalog.get("pixelbot")!;

type BotAvatarProps = Pick<AvatarProps, "size" | "detail"> & { botId: string; avatar?: AgentBot["avatar"] };

export function botAppearance(botId: string, avatar: AgentBot["avatar"]) {
  const definition = avatar && catalog.get(avatar.style);
  if (definition) {
    try {
      return { definition, identity: resolveIdentity(definition, avatar) };
    } catch (error) {
      // A newer client can save choices this catalog cannot render yet.
      if (!(error instanceof DefinitionError)) throw error;
    }
  }
  return { definition: defaultStyle, identity: resolveIdentity(defaultStyle, { seed: botId }) };
}

/** Decorative still beside the Bot name or the host's localized status. */
export const BotAvatar = memo(function BotAvatar({ botId, avatar, ...display }: BotAvatarProps) {
  return <Avatar {...botAppearance(botId, avatar)} {...display} />;
});
