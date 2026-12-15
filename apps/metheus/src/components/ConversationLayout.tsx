import { useState, type ReactNode } from "react";
import { usePanelRef } from "react-resizable-panels";
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable";
import { Sidebar, SidebarInset, SidebarProvider, useSidebar } from "@/components/ui/sidebar";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function ConversationLayout({ sidebar, content, details, children }: {
  sidebar: ReactNode; content: ReactNode; details: ReactNode; children: ReactNode;
}) {
  const panel = usePanelRef();
  const [open, setOpen] = useState(true);

  // Both the sidebar shortcut and the separator resize the panel. Only its layout determines the rail.
  return <SidebarProvider className="conversation-theme relative h-full min-h-0 overflow-hidden bg-background text-foreground"
    open={open} onOpenChange={expand => {
      if (expand) panel.current?.expand();
      else panel.current?.collapse();
    }}>
    <ResizablePanelGroup orientation="horizontal" onLayoutChange={() => {
      if (panel.current) setOpen(!panel.current.isCollapsed());
    }}>
      <NavigationPanel panel={panel}>{sidebar}</NavigationPanel>
      <ResizablePanel>
        <SidebarInset className="h-full min-w-0 flex-row overflow-hidden [--sidebar-width:clamp(23rem,30vw,32rem)]">
          {content}
          {details}
        </SidebarInset>
      </ResizablePanel>
    </ResizablePanelGroup>
    {children}
  </SidebarProvider>;
}

function NavigationPanel({ panel, children }: { panel: ReturnType<typeof usePanelRef>; children: ReactNode }) {
  const { locale } = useDisplayLanguage();
  const { isMobile, open } = useSidebar();
  const label = translate(locale, "conversation.nav.sidebar");
  if (isMobile) return <Sidebar mobileTitle={label} mobileDescription={translate(locale, "conversation.nav.sidebarDescription")}>
    {children}
  </Sidebar>;

  return <>
    <ResizablePanel id="bot-navigation" panelRef={panel} defaultSize="16rem" minSize="11.5rem" maxSize="24rem"
      groupResizeBehavior="preserve-pixel-size" collapsible collapsedSize={88} collapsedThreshold="2.5rem">
      <Sidebar collapsible="none" className="group w-full" data-collapsible={open ? "" : "icon"}>
        {children}
      </Sidebar>
    </ResizablePanel>
    <ResizableHandle aria-label={label} />
  </>;
}
