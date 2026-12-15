import { useEffect, useRef, useState, type ComponentType } from "react";
import { ArrowLeftIcon, InfoIcon, SearchIcon } from "lucide-react";
import { cn } from "cn";
import { CpuIcon, KeyRoundIcon, LinkIcon, SettingsIcon, XIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Dialog, DialogClose, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Empty, EmptyDescription, EmptyHeader } from "@/components/ui/empty";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from "@/components/ui/input-group";
import { Sidebar, SidebarContent, SidebarHeader, SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "@/components/ui/sidebar";
import { closeSettings, openSettings, selectSettingsSection, useAppUi, type SettingsSectionId } from "../../lib/appUiStore.ts";
import type { ConnectionScope } from "../../lib/generated/bindings.ts";
import { translate, type PlainMessageKey } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../../lib/i18n/locale.ts";
import type { LocalDaemonController } from "../../lib/localDaemon.ts";
import { AboutSettings } from "../About.tsx";
import { BotPermissions } from "./BotPermissions.tsx";
import { ConnectApps } from "./ConnectApps.tsx";
import { CredentialVault } from "./CredentialVault.tsx";
import { GeneralSettings } from "./GeneralSettings.tsx";
import { ProviderSettings } from "./ProviderSettings.tsx";

type SettingsProps = { scope: ConnectionScope; local: LocalDaemonController };
type SettingsItem = { id: string; titleKey: PlainMessageKey; keywordsKey: PlainMessageKey };
type SettingsSection = {
  id: SettingsSectionId;
  titleKey: PlainMessageKey;
  Icon: ComponentType;
  View: ComponentType<SettingsProps & { initialConnectorId?: string | undefined }>;
  items: readonly SettingsItem[];
};
type SettingsMatch = { section: SettingsSection; item: SettingsItem; sectionTitle: string; itemTitle: string };

const general: SettingsSection = {
  id: "general", titleKey: "general.title", Icon: SettingsIcon, View: GeneralSettings,
  items: [
    { id: "autostart", titleKey: "general.autostart", keywordsKey: "settings.keywords.autostart" },
    { id: "appearance-label", titleKey: "general.appearance", keywordsKey: "settings.keywords.appearance" },
    { id: "motion-label", titleKey: "general.motion", keywordsKey: "settings.keywords.motion" },
    { id: "display-language-label", titleKey: "general.language", keywordsKey: "settings.keywords.language" },
  ],
};
const sections: readonly SettingsSection[] = [
  general,
  {
    id: "providers", titleKey: "settings.provider.title", Icon: CpuIcon, View: ProviderSettings,
    items: [{ id: "settings-providers", titleKey: "settings.provider.configurations", keywordsKey: "settings.keywords.provider" }],
  },
  {
    id: "connect-apps", titleKey: "settings.mcpStore.title", Icon: LinkIcon, View: ConnectApps,
    items: [{ id: "settings-connect-apps", titleKey: "settings.mcpStore.title", keywordsKey: "settings.keywords.mcpStore" }],
  },
  {
    id: "credential-vault", titleKey: "settings.vault.title", Icon: KeyRoundIcon,
    View: ({ scope }) => <CredentialVault key={scope.expectedOrigin} scope={scope} />,
    items: [{ id: "settings-credential-vault", titleKey: "settings.vault.title", keywordsKey: "settings.keywords.vault" }],
  },
  {
    id: "bot", titleKey: "settings.bot.title", Icon: KeyRoundIcon, View: BotPermissions,
    items: [
      { id: "bot-approval-mode", titleKey: "settings.bot.hostTools", keywordsKey: "settings.keywords.botMode" },
      { id: "rules-always-ask", titleKey: "settings.bot.alwaysAsk", keywordsKey: "settings.keywords.botRules" },
      { id: "rules-allow", titleKey: "settings.bot.allowWithoutAsking", keywordsKey: "settings.keywords.botRules" },
    ],
  },
  {
    id: "about", titleKey: "about.title", Icon: InfoIcon, View: AboutSettings,
    items: [
      { id: "settings-about", titleKey: "native.menu.about", keywordsKey: "settings.keywords.about" },
      { id: "about-app-updates", titleKey: "about.appUpdates", keywordsKey: "about.checkForUpdates" },
      { id: "automatic-update-checks", titleKey: "about.automaticUpdateChecks", keywordsKey: "about.automaticUpdateChecks" },
      { id: "about-diagnostics", titleKey: "about.diagnostics", keywordsKey: "diagnostics.reportProblem" },
    ],
  },
];

const settingsHash = "#/settings";

export function resolveSettingsSection(hash: string) {
  if (hash !== settingsHash && !hash.startsWith(`${settingsHash}/`)) return null;
  const [segment] = hash.slice(settingsHash.length + 1).split("/");
  return sections.find(section => section.id === segment) ?? general;
}

export function searchSettingsItems(query: string, locale: Locale = "en"): SettingsMatch[] {
  const terms = query.toLowerCase().match(/\S+/g);
  if (!terms) return [];
  const matches: SettingsMatch[] = [];
  for (const section of sections) {
    const sectionTitle = translate(locale, section.titleKey);
    for (const item of section.items) {
      const itemTitle = translate(locale, item.titleKey);
      const keywords = translate(locale, item.keywordsKey);
      const englishKeywords = translate("en", item.keywordsKey);
      const text = `${itemTitle} ${sectionTitle} ${keywords} ${englishKeywords}`.toLowerCase();
      if (terms.every(term => text.includes(term))) matches.push({ section, item, sectionTitle, itemTitle });
    }
  }
  return matches;
}

export function useSettingsDialog() {
  const state = useAppUi(state => state.settings);
  useEffect(() => {
    function followLink(event?: HashChangeEvent) {
      const section = resolveSettingsSection(window.location.hash);
      if (section) openSettings(section.id, null);
      else if (event && resolveSettingsSection(new URL(event.oldURL).hash)) closeSettings();
    }
    followLink();
    window.addEventListener("hashchange", followLink);
    return () => window.removeEventListener("hashchange", followLink);
  }, []);

  function close() {
    if (resolveSettingsSection(window.location.hash)) {
      const { pathname, search } = window.location;
      window.history.replaceState(window.history.state, "", `${pathname}${search}`);
    }
    closeSettings();
  }

  return {
    ...state,
    section: sections.find(section => section.id === state.section) ?? general,
    close,
  };
}

export function SettingsDialog({ scope, local, settings, returnFocus }: SettingsProps & {
  settings: ReturnType<typeof useSettingsDialog>;
  returnFocus: () => HTMLElement | null;
}) {
  const { open, section, close } = settings;
  const { locale } = useDisplayLanguage();
  const searchLabel = translate(locale, "settings.search");
  const searchInput = useRef<HTMLInputElement>(null);
  const searchTrigger = useRef<HTMLButtonElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [query, setQuery] = useState("");
  const [searchExpanded, setSearchExpanded] = useState(false);
  const [pendingItem, setPendingItem] = useState<SettingsItem>();
  const searching = Boolean(query.trim());
  const results = searchSettingsItems(query, locale);
  const { View } = section;

  function searchControl() {
    return searchTrigger.current?.getClientRects().length ? searchTrigger.current : searchInput.current;
  }

  useEffect(() => {
    if (searchExpanded) searchInput.current?.focus();
  }, [searchExpanded]);

  useEffect(() => {
    const pane = content.current;
    if (!open || !pendingItem || !section.items.includes(pendingItem) || !pane) return;
    pane.focus({ preventScroll: true });

    const revealItem = () => {
      const target = pane.querySelector<HTMLElement>(`#${pendingItem.id}`);
      if (!target) return;
      observer.disconnect();
      if (document.activeElement === pane) {
        target.scrollIntoView({ block: "nearest" });
        target.focus({ preventScroll: true });
      }
      setPendingItem(undefined);
    };

    // Some settings only appear once the daemon responds.
    const observer = new MutationObserver(revealItem);
    observer.observe(pane, { childList: true, subtree: true });
    revealItem();
    return () => observer.disconnect();
  }, [open, pendingItem, section]);

  function dismissSearch() {
    setSearchExpanded(false);
    setQuery("");
    requestAnimationFrame(() => searchControl()?.focus());
  }

  function choose(next: SettingsSection, item?: SettingsItem) {
    selectSettingsSection(next.id);
    setPendingItem(item);
    setSearchExpanded(false);
    setQuery("");
  }

  return <Dialog open={open} onOpenChange={(next, event) => {
    if (next) return;
    if (event.reason === "escape-key" && searchExpanded) {
      event.cancel();
      dismissSearch();
      return;
    }
    close();
  }} onOpenChangeComplete={next => {
    if (next) return;
    setQuery("");
    setSearchExpanded(false);
    setPendingItem(undefined);
  }}>
    <DialogContent
      showCloseButton={false} initialFocus={searchControl} finalFocus={() => settings.returnFocus?.() ?? returnFocus()}
      className={cn(
        "h-dvh max-w-none grid-cols-[3.5rem_minmax(0,1fr)] grid-rows-1 gap-0 overflow-hidden p-0",
        "max-sm:inset-0 max-sm:translate-none max-sm:rounded-none max-sm:ring-0",
        "max-sm:titlebar-overlay:pt-10 sm:titlebar-overlay:h-[min(46rem,calc(100dvh-5.5rem))]",
        "sm:h-[min(46rem,calc(100dvh-2rem))] sm:w-[calc(100%-2rem)] sm:max-w-5xl",
        "min-[900px]:grid-cols-[clamp(10rem,24%,13.5rem)_minmax(0,1fr)]",
      )}
    >
      <DialogTitle className="sr-only">{translate(locale, "settings.title")}</DialogTitle>
      <Sidebar collapsible="none" className={cn(
        "col-start-1 row-start-1 h-full min-h-0 w-full border-r border-sidebar-border",
        searchExpanded && [
          "max-[900px]:absolute max-[900px]:inset-y-0 max-[900px]:left-0 max-[900px]:z-10",
          "max-[900px]:w-[min(22rem,calc(100%-3.5rem))] max-[900px]:shadow-lg",
        ],
      )}>
        <SidebarHeader className="h-14 shrink-0 flex-row items-center justify-center gap-1 p-2 min-[900px]:px-3">
          {!searchExpanded && <Button ref={searchTrigger} type="button" variant="ghost" size="icon-sm"
            className="min-[900px]:hidden" aria-label={searchLabel} onClick={() => setSearchExpanded(true)}>
            <SearchIcon />
          </Button>}
          {searchExpanded && <Button type="button" variant="ghost" size="icon-sm"
            className="min-[900px]:hidden" aria-label={translate(locale, "settings.backToSections")} onClick={dismissSearch}>
            <ArrowLeftIcon />
          </Button>}
          <form role="search" className={cn("min-w-0 flex-1", !searchExpanded && "max-[900px]:hidden")} onSubmit={event => {
            event.preventDefault();
            const first = results[0];
            if (first) choose(first.section, first.item);
          }}>
            <InputGroup>
              <InputGroupInput ref={searchInput} type="search" aria-label={searchLabel} placeholder={searchLabel}
                autoComplete="off" spellCheck={false} className="[&::-webkit-search-cancel-button]:hidden"
                value={query} onChange={event => {
                  setSearchExpanded(true);
                  setQuery(event.target.value);
                }} />
              <InputGroupAddon><SearchIcon aria-hidden="true" /></InputGroupAddon>
              {query && <InputGroupAddon align="inline-end">
                <InputGroupButton size="icon-xs" aria-label={translate(locale, "settings.clearSearch")} onClick={() => {
                  setQuery("");
                  searchInput.current?.focus();
                }}><XIcon /></InputGroupButton>
              </InputGroupAddon>}
            </InputGroup>
          </form>
        </SidebarHeader>
        <SidebarContent className="px-2 pb-2">
          {searching ? <nav aria-label={translate(locale, "settings.searchResults")}>
            {results.length ? <SidebarMenu>{results.map((match, index) => <SidebarMenuItem key={match.item.id}>
              <SidebarMenuButton type="button" isActive={index === 0} className="h-auto items-start py-2"
                aria-label={translate(locale, "settings.searchResultLabel", { item: match.itemTitle, section: match.sectionTitle })}
                onClick={() => choose(match.section, match.item)}>
                <match.section.Icon />
                <span className="flex min-w-0 flex-col">
                  <span className="truncate">{match.itemTitle}</span>
                  <span className="truncate text-xs text-muted-foreground">{match.sectionTitle}</span>
                </span>
              </SidebarMenuButton>
            </SidebarMenuItem>)}</SidebarMenu> : <Empty role="status" className="p-3">
              <EmptyHeader><EmptyDescription>{translate(locale, "settings.noMatchingSettings")}</EmptyDescription></EmptyHeader>
            </Empty>}
          </nav> : <nav aria-label={translate(locale, "settings.sections")}>
            <SidebarMenu>{sections.map(next => {
              const title = translate(locale, next.titleKey);
              return <SidebarMenuItem key={next.id}>
                <SidebarMenuButton type="button" isActive={next === section} aria-current={next === section ? "true" : undefined}
                  title={title} className={cn(!searchExpanded && "max-[900px]:justify-center max-[900px]:px-0!")}
                  onClick={() => choose(next)}>
                  <next.Icon /><span className={cn(!searchExpanded && "max-[900px]:sr-only")}>{title}</span>
                </SidebarMenuButton>
              </SidebarMenuItem>;
            })}</SidebarMenu>
          </nav>}
        </SidebarContent>
      </Sidebar>
      <div className="col-start-2 row-start-1 grid min-h-0 min-w-0 grid-rows-[auto_minmax(0,1fr)]">
        <div className="flex h-14 items-center justify-end px-3">
          <DialogClose render={<Button variant="ghost" size="icon-sm" />} aria-label={translate(locale, "settings.closeSettings")}><XIcon /></DialogClose>
        </div>
        <div ref={content} key={section.id} role="region" aria-label={translate(locale, section.titleKey)} tabIndex={-1}
          className="min-h-0 min-w-0 overflow-y-auto overscroll-contain outline-none">
          <div className="mx-auto max-w-3xl px-4 pt-2 pb-6 sm:px-6 min-[900px]:px-8">
            <View scope={scope} local={local} initialConnectorId={settings.connectorId} />
          </div>
        </div>
      </div>
    </DialogContent>
  </Dialog>;
}
