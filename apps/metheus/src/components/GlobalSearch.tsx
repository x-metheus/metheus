import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { LinkIcon, MessageSquareIcon, SearchIcon } from "lucide-react";
import { useRef, useState, useSyncExternalStore } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon, supportsMessageSearch, type AgentBot } from "../lib/agentDaemon.ts";
import { waitFor } from "../lib/daemonIpc.ts";
import { subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import { daemonQueries } from "../lib/daemonQueries.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { filterMcpApps } from "../lib/mcpApps.ts";
import { problemFromError } from "../lib/problems.ts";
import { BotAvatar } from "./BotAvatar.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { McpAppLogo } from "./settings/McpAppLogo.tsx";

type SearchProps = {
  scope: ConnectionScope;
  bots: AgentBot[];
  onSelect: (bot: AgentBot, messageId?: string) => void;
  onConnector: (id: string) => void;
};

export function GlobalSearch({ collapsed, scope, bots, onSelect, onConnector }: SearchProps & { collapsed: boolean }) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  const label = translate(locale, "conversation.search.title");
  return <Dialog open={open} onOpenChange={setOpen}>
    <DialogTrigger render={<Button variant="ghost" size="icon" className={collapsed ? "size-11" : "relative"}
      aria-label={label} title={label} />}><SearchIcon /></DialogTrigger>
    {open && <SearchContent bots={bots} scope={scope}
      onSelect={(bot, messageId) => { setOpen(false); onSelect(bot, messageId); }}
      onConnector={id => { setOpen(false); onConnector(id); }} />}
  </Dialog>;
}

function useHistory(scope: ConnectionScope, query: string, kind: "links" | "messages") {
  return useInfiniteQuery({
    queryKey: ["conversation-search", query, kind],
    enabled: !!query,
    initialPageParam: null as string | null,
    gcTime: 0,
    retry: false,
    queryFn: async ({ signal, pageParam }) => {
      if (!pageParam) await waitFor(200, signal);
      signal.throwIfAborted();
      return agentDaemon.searchMessages({ query, before: pageParam, kind }, signal, scope);
    },
    getNextPageParam: page => page.nextBefore,
  });
}

function SearchContent({ scope, bots, onSelect, onConnector }: SearchProps) {
  const { locale } = useDisplayLanguage();
  const supported = useSyncExternalStore(subscribeDaemonHealthProtocol, () => supportsMessageSearch(scope));
  if (!supported) return <DialogContent closeLabel={translate(locale, "conversation.close")}>
    <DialogHeader><DialogTitle>{translate(locale, "connection.upgrade.daemonTitle")}</DialogTitle></DialogHeader>
    <p role="status">{translate(locale, "conversation.search.upgrade")}</p>
  </DialogContent>;
  return <SearchResults scope={scope} bots={bots} onSelect={onSelect} onConnector={onConnector} />;
}

function SearchResults({ scope, bots, onSelect, onConnector }: SearchProps) {
  const { locale } = useDisplayLanguage();
  const input = useRef<HTMLInputElement>(null);
  const [value, setValue] = useState("");
  const query = value.trim();
  const term = query.toLocaleLowerCase(locale);
  const matches = bots.filter(bot => bot.name.toLocaleLowerCase(locale).includes(term));
  const apps = useQuery({ ...daemonQueries.mcpApps(scope), enabled: !!query });
  const connectors = query ? filterMcpApps(apps.data ?? [], query, false, "", locale) : [];
  const links = useHistory(scope, query, "links");
  const history = useHistory(scope, query, "messages");
  // Fetch in parallel, but don't insert a late group above clickable results.
  const showLinks = !apps.isPending;
  const showHistory = showLinks && !links.isPending;
  const byId = new Map(bots.map(bot => [bot.id, bot]));
  const heading = "px-2 py-1 text-xs font-medium text-muted-foreground";
  const title = translate(locale, "conversation.search.title");
  const placeholder = translate(locale, "conversation.search.placeholder");

  function messageGroup(result: typeof history, kind: "links" | "messages") {
    const Icon = kind === "links" ? LinkIcon : MessageSquareIcon;
    const hits = result.data?.pages.flatMap(page => page.items) ?? [];
    return <>
      {hits.length > 0 && <h3 className={heading}>{translate(locale, `conversation.search.${kind}`)}</h3>}
      {hits.map(({ bot: id, messageId, snippet }) => {
        const bot = byId.get(id);
        return bot && <Button key={messageId} variant="ghost" className="h-auto shrink-0 justify-start px-2 py-2 text-left"
          onClick={() => onSelect(bot, String(messageId))}>
          <Icon data-icon="inline-start" />
          <span className="flex min-w-0 flex-col">
            <span className="truncate text-xs text-muted-foreground">{bot.name}</span>
            <span className={kind === "links" ? "wrap-anywhere whitespace-pre-line" : "line-clamp-3 wrap-anywhere whitespace-normal"}>{snippet}</span>
          </span>
        </Button>;
      })}
      {result.isError ? <ProblemDisplay problem={problemFromError(result.error)} actions={{ retry: () => {
        if (result.isFetchNextPageError) void result.fetchNextPage();
        else void result.refetch();
      } }} /> : result.hasNextPage && <Button variant="ghost" size="sm" className="shrink-0" disabled={result.isFetching}
        onClick={() => void result.fetchNextPage({ cancelRefetch: false })}>
        {result.isFetchingNextPage && <Spinner data-icon="inline-start" />}
        {translate(locale, kind === "links" ? "conversation.search.moreLinks" : "conversation.search.moreMessages")}
      </Button>}
    </>;
  }

  return <DialogContent initialFocus={input} closeLabel={translate(locale, "conversation.close")}
    className="grid-cols-1 gap-4 sm:max-w-lg">
    <DialogHeader><DialogTitle>{title}</DialogTitle></DialogHeader>
    <Input ref={input} type="search" aria-label={title} placeholder={placeholder} maxLength={128} autoComplete="off"
      value={value} onChange={event => setValue(event.target.value)} />
    <div key={query} className="flex h-[min(24rem,50dvh)] flex-col gap-1 overflow-y-auto overscroll-contain" onScroll={event => {
      const { scrollHeight, scrollTop, clientHeight } = event.currentTarget;
      if (showHistory && scrollHeight - scrollTop - clientHeight < 96 && history.hasNextPage && !history.isFetching && !history.isError) {
        void history.fetchNextPage({ cancelRefetch: false });
      }
    }}>
      {matches.length > 0 && <h3 className={heading}>{translate(locale, "conversation.nav.title")}</h3>}
      {matches.map(bot => <Button key={bot.id} variant="ghost" className="h-10 shrink-0 justify-start px-2" onClick={() => onSelect(bot)}>
        <BotAvatar botId={bot.id} avatar={bot.avatar} size={24} /><span className="truncate">{bot.name}</span>
      </Button>)}
      {connectors.length > 0 && <h3 className={heading}>{translate(locale, "conversation.search.connectors")}</h3>}
      {connectors.map(app => <Button key={app.id} variant="ghost" className="h-10 shrink-0 justify-start px-2" onClick={() => onConnector(app.id)}>
        <McpAppLogo app={app} size="small" /><span className="truncate">{app.name}</span>
      </Button>)}
      {apps.isError && query && <ProblemDisplay problem={problemFromError(apps.error)} actions={{ retry: () => void apps.refetch() }} />}
      {showLinks && messageGroup(links, "links")}
      {showHistory && messageGroup(history, "messages")}
      {(history.isLoading || links.isLoading || apps.isLoading) && <p role="status" className="flex items-center gap-2 p-2 text-muted-foreground">
        <Spinner />{translate(locale, "conversation.activityStatus.searching")}
      </p>}
      {!matches.length && !connectors.length && apps.isSuccess && history.isSuccess && links.isSuccess &&
        !history.data.pages[0]?.items.length && !links.data.pages[0]?.items.length && <p role="status" className="p-2 text-muted-foreground">
          {translate(locale, "conversation.search.empty")}
        </p>}
    </div>
  </DialogContent>;
}
