import { cn } from "cn";
import type { McpApp } from "../../lib/agentDaemon.ts";

declare const __MCP_LOGOS__: Record<string, string>;
const logos = new Map(Object.entries(typeof __MCP_LOGOS__ === "undefined" ? {} : __MCP_LOGOS__));

export function McpAppLogo({ app, size = "default" }: { app: McpApp; size?: "small" | "default" | "large" }) {
  const logo = app.official && logos.get(app.official.serviceId);
  return <span aria-hidden="true" className={cn(
    "flex shrink-0 items-center justify-center overflow-hidden border font-medium",
    size === "small" ? "size-5 rounded-md p-0.5 text-xs"
      : size === "large" ? "size-14 rounded-2xl p-2.5 text-xl" : "size-10 rounded-xl p-1.5 text-lg",
    logo ? "bg-white" : "bg-secondary text-secondary-foreground",
  )}>
    {logo ? <img src={logo} alt="" className="size-full object-contain" /> : Array.from(app.name.trim())[0] ?? "?"}
  </span>;
}
