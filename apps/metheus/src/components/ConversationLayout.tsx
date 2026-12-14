import { useLayoutEffect, type ReactNode } from "react";
import { usePanelRef } from "react-resizable-panels";
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable";
import { Sidebar, SidebarInset, useSidebar } from "@/components/ui/sidebar";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function ConversationLayout({ sidebar, children }: { sidebar: ReactNode; children: ReactNode }) {
  const { locale } = useDisplayLanguage();
  const { isMobile, open, setOpen } = useSidebar();
  const panel = usePanelRef();
  const label = translate(locale, "conversation.nav.sidebar");

  // Only drive the panel for changes to the sidebar state. A panel rejoining the
  // group after mobile layout must register its constraints before it can resize.
  useLayoutEffect(() => {
    if (open) panel.current?.expand();
    else panel.current?.collapse();
  }, [open, panel]);

  return <ResizablePanelGroup orientation="horizontal">
    {isMobile ? <Sidebar mobileTitle={label} mobileDescription={translate(locale, "conversation.nav.sidebarDescription")}>
      {sidebar}
    </Sidebar> : <ResizablePanel id="bot-navigation" panelRef={panel} defaultSize="16rem" minSize="11.5rem" maxSize="24rem"
      groupResizeBehavior="preserve-pixel-size" collapsible collapsedSize="5.5rem" collapsedThreshold="2.5rem"
      onResize={() => {
        if (!panel.current) return;
        const expanded = !panel.current.isCollapsed();
        if (expanded !== open) setOpen(expanded);
      }}>
      <Sidebar collapsible="none" className="group w-full" data-collapsible={open ? "" : "icon"}>
        {sidebar}
      </Sidebar>
    </ResizablePanel>}
    {!isMobile && <ResizableHandle aria-label={label} />}
    <ResizablePanel>
      <SidebarInset className="h-full min-w-0 flex-row overflow-hidden">{children}</SidebarInset>
    </ResizablePanel>
  </ResizablePanelGroup>;
}
