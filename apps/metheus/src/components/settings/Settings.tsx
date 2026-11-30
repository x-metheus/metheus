import { useEffect, useRef, useSyncExternalStore, type ComponentType } from "react";
import { BotIcon, ChevronRightIcon, CpuIcon, KeyRoundIcon, LinkIcon, SettingsIcon } from "@/components/icons";
import { Item, ItemActions, ItemContent, ItemDescription, ItemGroup, ItemMedia, ItemTitle } from "@/components/ui/item";
import type { LocalDaemonController } from "../../lib/localDaemon.ts";
import { BotPermissions } from "./BotPermissions.tsx";
import { ConnectApps } from "./ConnectApps.tsx";
import { GeneralSettings } from "./GeneralSettings.tsx";
import { ProviderSettings } from "./ProviderSettings.tsx";

type SettingsPageProps = { baseUrl: string; local: LocalDaemonController };
type SettingsPage = { title: string } & (
  { children: readonly SettingsCategory[] } | { View: ComponentType<SettingsPageProps> }
);
type SettingsCategory = SettingsPage & { segment: string; description: string; Icon: typeof SettingsIcon };
type SettingsLink = { href: string; title: string };
type SettingsMatch = { href: string; page: SettingsPage; parents: readonly SettingsLink[] };

export const settingsHref = "#/settings";

const settings: SettingsPage = {
  title: "Settings",
  children: [
    { segment: "general", title: "General", description: "Appearance and local daemon startup", Icon: SettingsIcon, View: GeneralSettings },
    { segment: "providers", title: "Providers", description: "Model providers and current model", Icon: CpuIcon, View: ProviderSettings },
    {
      segment: "bot", title: "Bot", description: "Bot tool approvals", Icon: BotIcon,
      children: [
        { segment: "permissions", title: "Permissions", description: "Approval mode and rules for Bot tools", Icon: KeyRoundIcon, View: BotPermissions },
      ],
    },
    { segment: "connect-apps", title: "Connect Apps", description: "Discover apps and manage MCP connections", Icon: LinkIcon, View: ConnectApps },
  ],
};

export function resolveSettingsRoute(hash: string): SettingsMatch | null {
  const prefix = `${settingsHref}/`;
  if (hash !== settingsHref && !hash.startsWith(prefix)) return null;

  let href: string = settingsHref;
  let page: SettingsPage = settings;
  const parents: SettingsLink[] = [];
  for (const segment of hash.slice(prefix.length).split("/")) {
    const child: SettingsCategory | undefined = "children" in page
      ? page.children.find(category => category.segment === segment)
      : undefined;
    if (!child) break;
    parents.push({ href, title: page.title });
    href = `${href}/${segment}`;
    page = child;
  }
  return { href, page, parents };
}

function subscribeToHash(onChange: () => void) {
  window.addEventListener("hashchange", onChange);
  return () => window.removeEventListener("hashchange", onChange);
}

function currentHash() {
  return window.location.hash;
}

export function useSettingsRoute() {
  return resolveSettingsRoute(useSyncExternalStore(subscribeToHash, currentHash));
}

export function SettingsHeading({ route }: { route: SettingsMatch }) {
  const heading = useRef<HTMLHeadingElement>(null);
  const { href, page, parents } = route;
  useEffect(() => { heading.current?.focus({ preventScroll: true }); }, [href]);

  const title = <h1 ref={heading} tabIndex={-1} className="text-base font-semibold outline-none">{page.title}</h1>;
  if (!parents.length) return title;
  return <nav aria-label="Settings breadcrumb">
    <ol className="flex flex-wrap items-center gap-x-2 gap-y-1">
      {parents.map(parent => <li key={parent.href} className="flex items-center gap-2 text-sm text-muted-foreground">
        <a href={parent.href} className="rounded-sm hover:underline focus-visible:ring-2 focus-visible:ring-ring">{parent.title}</a>
        <ChevronRightIcon size={14} animateOnInteraction={false} />
      </li>)}
      <li aria-current="page">{title}</li>
    </ol>
  </nav>;
}

export function SettingsContent({ route, baseUrl, local }: SettingsPageProps & { route: SettingsMatch }) {
  const { href, page } = route;
  return <div key={href} className="min-h-0 flex-1 overflow-y-auto">
    <div className="mx-auto max-w-3xl px-4 py-6 sm:px-8">
      {"View" in page ? <page.View baseUrl={baseUrl} local={local} /> :
        <nav aria-label={`${page.title} categories`}>
          <ItemGroup>
            {page.children.map(({ segment, title, description, Icon }) => <div role="listitem" key={segment}>
              <Item variant="outline" render={<a href={`${href}/${segment}`} />}>
                <ItemMedia variant="icon"><Icon /></ItemMedia>
                <ItemContent>
                  <ItemTitle>{title}</ItemTitle>
                  <ItemDescription>{description}</ItemDescription>
                </ItemContent>
                <ItemActions><ChevronRightIcon size={16} /></ItemActions>
              </Item>
            </div>)}
          </ItemGroup>
        </nav>}
    </div>
  </div>;
}
