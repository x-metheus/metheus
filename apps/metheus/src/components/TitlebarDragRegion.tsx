import { cn } from "cn";

/**
 * Moves the window where the WebView replaces the native title bar (macOS).
 * Render it before overlapping controls and position those controls, so they stay clickable above it.
 */
export function TitlebarDragRegion({ className }: { className?: string }) {
  return <div data-tauri-drag-region="" aria-hidden="true"
    className={cn("absolute inset-x-0 top-0 hidden h-8 titlebar-overlay:block", className)} />;
}
