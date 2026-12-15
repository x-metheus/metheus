import { cn } from "cn";
import type { ComponentProps } from "react";
import { Button } from "@/components/ui/button";
import { useSidebar } from "@/components/ui/sidebar";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";

/**
 * Icon-only chrome action shared across the sidebar header and collapsed icon rail.
 * Keeps ghost button styling, titlebar stacking, collapsed hit-target sizing, and
 * tooltip placement consistent across sidebar triggers.
 */
export function SidebarActionButton({
  label,
  ref,
  className,
  disabled,
  children,
  ...props
}: Omit<ComponentProps<"button">, "aria-label"> & {
  label: string;
}) {
  const { isMobile, state } = useSidebar();
  const collapsed = !isMobile && state === "collapsed";
  return <Tooltip>
    <TooltipTrigger disabled={disabled}
      render={<Button ref={ref} variant="ghost" size="icon" disabled={disabled}
        className={cn(collapsed ? "size-11 [&_svg:not([class*='size-'])]:size-5" : "relative", className)}
        aria-label={label} />}
      {...props}>
      {children}
    </TooltipTrigger>
    <TooltipContent side={collapsed ? "right" : "bottom"} hidden={isMobile}>{label}</TooltipContent>
  </Tooltip>;
}
