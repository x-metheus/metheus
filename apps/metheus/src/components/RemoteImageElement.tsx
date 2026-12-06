import type { ComponentProps, ReactNode } from "react";
import { remoteImageUrl } from "../lib/remoteImageUrl.ts";

type RemoteImageProps = Omit<ComponentProps<"img">, "referrerPolicy" | "srcSet"> & {
  src: string;
  fallback?: ReactNode;
};

export function RemoteImageElement({ src, fallback = null, ...props }: RemoteImageProps) {
  const url = remoteImageUrl(src);
  return url ? <img {...props} src={url} referrerPolicy="no-referrer" /> : fallback;
}
