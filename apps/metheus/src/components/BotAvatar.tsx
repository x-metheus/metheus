import { Avatar, DefinitionError, resolveIdentity, type AvatarFrame, type AvatarProps } from "@metheus/avatar";
import { catalog } from "@metheus/brand-avatars/catalog";
import { memo, useMemo } from "react";
import type { AgentBot } from "../lib/agentDaemon.ts";
import { useAppUi } from "../lib/appUiStore.ts";

const defaultStyle = catalog.get("pixelbot")!;
export const botAvatarInteraction = { trackPointer: true, hover: true, press: true } as const;

type BotAvatarProps = Pick<AvatarProps, "size" | "detail"> & {
  botId: string;
  avatar?: AgentBot["avatar"];
  frame?: AvatarFrame | undefined;
  interactive?: boolean;
};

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

export function useBotAvatarMotion() {
  return useAppUi(state => state.animateBotAvatars) ? "full" : "static";
}

/** Only a live Conversation frame drives continuous motion. */
export const BotAvatar = memo(function BotAvatar({ botId, avatar, frame, interactive, ...display }: BotAvatarProps) {
  const motion = useBotAvatarMotion();
  const appearance = useMemo(() => botAppearance(botId, avatar), [botId, avatar]);
  return <Avatar {...appearance} {...display} {...(frame && { frame })}
    {...(interactive && { interaction: botAvatarInteraction })} mode={frame?.pose === "unknown" ? "static" : motion} />;
});
