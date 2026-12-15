import { useEffect, useEffectEvent, useLayoutEffect, useRef, useState } from "react";
import { ArrowLeftIcon, ChevronRightIcon, CircleCheckIcon, SearchIcon } from "lucide-react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleAlertIcon, PlusIcon, RefreshCwIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Empty, EmptyDescription, EmptyHeader } from "@/components/ui/empty";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { agentDaemon, type McpApp, type McpAppUpdate, type McpPermission } from "../../lib/agentDaemon.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../../lib/i18n/locale.ts";
import type { DisplayProblem } from "../../lib/i18n/problems/types.ts";
import {
  authorizeMcpApp, changeMcpConnection, filterMcpApps, mcpAppDescription, mcpAppKindKey, mcpAppUpdate, mcpCategory,
  mcpCategoryLabel, type McpAppDraft,
} from "../../lib/mcpApps.ts";
import { problemField, problemFromError, shellNotice } from "../../lib/problems.ts";
import { daemonQueries } from "../../lib/daemonQueries.ts";
import { resultOf } from "../../lib/daemonIpc.ts";
import { commands, type ConnectionScope } from "../../lib/generated/bindings.ts";
import { useMutationGuard } from "../../lib/useMutationGuard.ts";
import { McpOfficialInformation } from "./McpOfficialInformation.tsx";
import { McpAppLogo } from "./McpAppLogo.tsx";
import { ConfirmDialog } from "../ConfirmDialog.tsx";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

const permissionModes = ["automatic_review", "always_allow", "requires_approval", "blocked"] as const satisfies readonly McpPermission[];

const bearerTokenRequired = { code: "desktop_mcp_bearer_token_required", field: "credential" } as const;

export function ConnectApps({ scope, initialConnectorId }: { scope: ConnectionScope; initialConnectorId?: string | undefined }) {
  const { locale } = useDisplayLanguage();
  const appsQuery = useQuery(daemonQueries.mcpApps(scope));
  const [search, setSearch] = useState("");
  const [connectedOnly, setConnectedOnly] = useState(false);
  const [category, setCategory] = useState("");
  const [selection, setSelection] = useState<{ id: string | undefined; connect: boolean } | undefined>(
    initialConnectorId ? { id: initialConnectorId, connect: false } : undefined,
  );
  const list = useRef<HTMLElement>(null);
  const returnTo = useRef<{ scrollTop: number; target: string }>(null);

  function openPage(id?: string, connect = false) {
    const pane = list.current?.closest<HTMLElement>('[role="region"]');
    returnTo.current = { scrollTop: pane?.scrollTop ?? 0, target: id ? `mcp-details-${id}` : "mcp-add" };
    setSelection({ id, connect });
  }

  useLayoutEffect(() => {
    if (selection || !returnTo.current || !list.current) return;
    const { scrollTop, target } = returnTo.current;
    returnTo.current = null;
    const pane = list.current.closest<HTMLElement>('[role="region"]');
    if (pane) pane.scrollTop = scrollTop;
    // A removed or filtered-out connector no longer has a listing to focus.
    (document.getElementById(target) ?? document.getElementById("settings-connect-apps"))?.focus({ preventScroll: true });
  }, [selection]);

  if (selection) return <McpAppPage scope={scope} initialId={selection.id} connect={selection.connect}
    back={() => setSelection(undefined)} />;

  const apps = appsQuery.data ?? [];
  const categories = [...new Set(apps.map(mcpCategory))].map(value => ({ value, label: mcpCategoryLabel(locale, value) }));
  const collator = new Intl.Collator(locale);
  categories.sort((a, b) => collator.compare(a.label, b.label));
  const categoryOptions = [{ value: "", label: translate(locale, "mcpStore.allCategories") }, ...categories];
  const filtered = filterMcpApps(apps, search, connectedOnly, category, locale);
  const connected = apps.filter(app => app.status === "connected");
  const numbers = new Intl.NumberFormat(locale);
  const plurals = new Intl.PluralRules(locale);

  return <section ref={list} aria-labelledby="settings-connect-apps" className="@container flex flex-col gap-5">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h2 id="settings-connect-apps" tabIndex={-1} className="text-lg font-semibold tracking-tight">{translate(locale, "settings.mcpStore.title")}</h2>
      {appsQuery.data && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
        {connected.length > 0 && <span className="flex [&>:not(:first-child)]:-ms-1">
          {connected.slice(0, 4).map(app => <McpAppLogo key={app.id} app={app} size="small" />)}
        </span>}
        {translate(locale, plurals.select(apps.length) === "one" ? "mcpStore.listSummaryOne" : "mcpStore.listSummaryOther", {
          connected: numbers.format(connected.length), visible: numbers.format(filtered.length), total: numbers.format(apps.length),
        })}
      </p>}
    </div>
    {appsQuery.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
      <Spinner aria-hidden /> {translate(locale, "mcpStore.loadingApps")}
    </p>}
    {appsQuery.isError && <ProblemDisplay problem={problemFromError(appsQuery.error)}
      actions={{ retry: () => void appsQuery.refetch() }} busy={appsQuery.isFetching} />}
    <div className="flex flex-wrap items-center gap-2">
      <InputGroup className="flex-[1_1_12rem]">
        <InputGroupInput id="mcp-app-search" type="search" aria-label={translate(locale, "mcpStore.searchApps")}
          placeholder={translate(locale, "mcpStore.searchApps")} value={search} disabled={!appsQuery.data}
          onChange={event => setSearch(event.target.value)} />
        <InputGroupAddon><SearchIcon aria-hidden="true" /></InputGroupAddon>
      </InputGroup>
      <Button id="mcp-add" variant="outline" disabled={!appsQuery.data} onClick={() => openPage()}>
        <PlusIcon data-icon="inline-start" /> {translate(locale, "mcpStore.addCustomMcp")}
      </Button>
    </div>
    {appsQuery.data && <>
      <FieldGroup className="flex-row flex-wrap items-center gap-x-4 gap-y-2">
        <Field className="w-auto">
          <FieldLabel htmlFor="mcp-category" className="sr-only">{translate(locale, "mcpStore.category")}</FieldLabel>
          <Select items={categoryOptions} value={category} onValueChange={value => setCategory(value ?? "")}>
            <SelectTrigger id="mcp-category">
              <SelectValue>{category ? mcpCategoryLabel(locale, category) : translate(locale, "mcpStore.allCategories")}</SelectValue>
            </SelectTrigger>
            <SelectContent className="w-max min-w-(--anchor-width) max-w-(--available-width)">
              <SelectGroup>
                {categoryOptions.map(({ value, label }) => <SelectItem key={value} value={value}>
                  <span className="wrap-anywhere whitespace-normal">{label}</span>
                </SelectItem>)}
              </SelectGroup>
            </SelectContent>
          </Select>
        </Field>
        <Field orientation="horizontal" className="w-auto self-center">
          <Switch id="mcp-connected-only" checked={connectedOnly} onCheckedChange={setConnectedOnly} />
          <FieldLabel htmlFor="mcp-connected-only">{translate(locale, "mcpStore.connectedOnly")}</FieldLabel>
        </Field>
      </FieldGroup>
      {filtered.length > 0 ? (["mcpStore.officialMcp", "mcpStore.customMcp"] as const).map(kind => {
        const entries = filtered.filter(app => mcpAppKindKey(app) === kind);
        if (!entries.length) return null;
        return <div key={kind} className="flex flex-col gap-4 py-1">
          {kind === "mcpStore.customMcp" && <h3 className="font-medium">{translate(locale, kind)}</h3>}
          <ul role="list" className="grid grid-cols-1 -mx-2 gap-x-4 gap-y-1 @xl:grid-cols-2">
            {entries.map(app => <McpListing key={app.id} app={app} onSelect={connect => openPage(app.id, connect)} />)}
          </ul>
        </div>;
      }) : <Empty className="rounded-xl border p-4">
        <EmptyHeader><EmptyDescription>{translate(locale, apps.length ? "mcpStore.noMatchingApps" : "mcpStore.noApps")}</EmptyDescription></EmptyHeader>
      </Empty>}
    </>}
  </section>;
}

function McpListing({ app, onSelect }: { app: McpApp; onSelect: (connect: boolean) => void }) {
  const { locale } = useDisplayLanguage();
  const description = mcpAppDescription(locale, app);
  const detailsLabel = app.account
    ? translate(locale, "mcpStore.detailsForAccount", { name: app.name, account: app.account })
    : translate(locale, "mcpStore.detailsFor", { name: app.name });
  const status = mcpStatusLabel(locale, app);
  const connected = app.status === "connected";
  const connectLabel = translate(locale, "mcpStore.connectTo", { name: app.name });
  const metadata = [mcpCategoryLabel(locale, mcpCategory(app)), status];
  if (app.official && app.connectionCount) {
    const singular = new Intl.PluralRules(locale).select(app.connectionCount) === "one";
    metadata.push(translate(locale, singular ? "mcpStore.connectionCountOne" : "mcpStore.connectionCountOther", {
      count: new Intl.NumberFormat(locale).format(app.connectionCount),
    }));
  }
  const summary = metadata.join(" · ");

  return <Item render={<li />} className="relative min-w-0 flex-nowrap gap-2.5 p-2 hover:bg-muted/60 focus-within:bg-muted/60">
    <ItemMedia><McpAppLogo app={app} /></ItemMedia>
    <ItemContent className="min-w-0 gap-0.5">
      <ItemTitle className="max-w-full">
        <button type="button" className="cursor-pointer truncate text-left outline-none after:absolute after:inset-0 after:rounded-2xl focus-visible:after:ring-2 focus-visible:after:ring-ring"
          id={`mcp-details-${app.id}`} aria-label={detailsLabel} title={[description, summary].filter(Boolean).join("\n")} onClick={() => onSelect(false)}>
          {app.name}{app.account && ` · ${app.account}`}
        </button>
        <span className="sr-only">{summary}</span>
      </ItemTitle>
      {description && <ItemDescription className="line-clamp-1">{description}</ItemDescription>}
    </ItemContent>
    <ItemActions>
      {connected ? <CircleCheckIcon aria-hidden="true" className="pointer-events-none mx-1.5 size-5 text-muted-foreground" />
        : <Button variant="secondary" size="icon" className="relative cursor-pointer rounded-full" aria-label={connectLabel}
            title={connectLabel} onClick={() => onSelect(true)}><PlusIcon aria-hidden="true" /></Button>}
    </ItemActions>
  </Item>;
}

function McpAppPage({ scope, initialId, connect, back }: {
  scope: ConnectionScope; initialId: string | undefined; connect: boolean; back: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const client = useQueryClient();
  const listKey = daemonQueries.mcpApps(scope).queryKey;
  const [id, setId] = useState(initialId);
  const [editing, setEditing] = useState(id === undefined);
  const heading = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => {
    const pane = heading.current?.closest<HTMLElement>('[role="region"]');
    if (pane) pane.scrollTop = 0;
    heading.current?.focus({ preventScroll: true });
  }, [editing]);
  const [removal, setRemoval] = useState<string>();
  const [authorizing, setAuthorizing] = useState(false);
  const [externalFeedback, setExternalFeedback] = useState<{ problem: DisplayProblem; retry?: () => void }>();
  const authorization = useRef<AbortController>(null);
  useEffect(() => () => authorization.current?.abort(), []);
  const detail = useQuery({
    ...daemonQueries.mcpApp(scope, id, loaded => {
      client.setQueryData(listKey, apps => apps?.map(app => app.id === loaded.id ? loaded : app));
    }),
    enabled: !editing,
  });
  const app = detail.data;
  const detailProblem = detail.isError ? problemFromError(detail.error) : undefined;
  const write = useMutationGuard();
  const submission = useRef<McpAppUpdate>(null);
  const saveApp = useMutation({
    gcTime: 0,
    networkMode: "always",
    mutationFn: () => {
      // The update can contain a bearer token.
      const update = submission.current;
      submission.current = null;
      if (!update) throw new Error("Missing MCP app update");
      if (id === undefined) return agentDaemon.createMcpApp(update, scope);
      if (app?.official) return agentDaemon.saveMcpPermissions(id, update.permission, scope);
      return agentDaemon.saveMcpApp(id, update, scope);
    },
    onSuccess: async saved => {
      await client.cancelQueries({ queryKey: listKey, exact: true });
      client.setQueryData(listKey, apps => apps && (apps.some(app => app.id === saved.id)
        ? apps.map(app => app.id === saved.id ? saved : app) : [...apps, saved]));
      client.setQueryData(daemonQueries.mcpApp(scope, saved.id).queryKey, saved);
      setId(saved.id);
      setEditing(false);
      saveApp.reset();
    },
  });
  const removeApp = useMutation({
    networkMode: "always",
    mutationFn: ({ appId, connection }: { appId: string; connection: string | undefined }) => connection
      ? agentDaemon.removeMcpConnection(appId, connection, scope)
      : agentDaemon.removeMcpApp(appId, scope),
    onSuccess: async (_, { appId, connection }) => {
      if (connection) {
        setRemoval(undefined);
        await client.invalidateQueries({ queryKey: listKey });
        return;
      }
      await client.cancelQueries({ queryKey: listKey, exact: true });
      client.setQueryData(listKey, apps => apps?.filter(app => app.id !== appId));
      client.removeQueries({ queryKey: daemonQueries.mcpApp(scope, appId).queryKey, exact: true });
      back();
    },
  });
  const pending = authorizing ? "authorize" : saveApp.isPending ? "save" : removeApp.isPending ? "remove" : undefined;
  const failure = removeApp.isError ? removeApp.variables : undefined;
  const feedback = externalFeedback ?? (failure
    ? { problem: problemFromError(removeApp.error), retry: () => remove(failure.connection) }
    : saveApp.isError ? { problem: problemFromError(saveApp.error) } : undefined);
  const retryAction = feedback?.retry ? { retry: feedback.retry } : {};

  function clearFeedback() {
    setExternalFeedback(undefined);
    if (saveApp.isError) saveApp.reset();
    if (removeApp.isError) removeApp.reset();
  }

  function reload() {
    clearFeedback();
    setRemoval(undefined);
    const missingApp = [feedback?.problem, detailProblem].some(problem =>
      problem?.code === "mcp_app_not_found");
    const closeDetails = id === undefined || missingApp;
    void client.invalidateQueries({ queryKey: listKey, exact: closeDetails });
    if (closeDetails) back();
    else setEditing(false);
  }

  function save(update: McpAppUpdate) {
    if (authorization.current) return;
    void write.run(() => {
      clearFeedback();
      submission.current = update;
      return saveApp.mutateAsync();
    });
  }

  async function authorize(connection?: string) {
    if (!app?.official?.authorizationMode || write.isRunning() || authorization.current) return;
    const attempt = new AbortController();
    authorization.current = attempt;
    setAuthorizing(true);
    clearFeedback();
    const retry = () => void authorize(connection);
    try {
      const problem = await authorizeMcpApp(scope, app, connection, attempt.signal);
      if (attempt.signal.aborted) return;
      if (problem) setExternalFeedback({ problem, retry });
      else await client.invalidateQueries({ queryKey: listKey });
    } catch (error) {
      if (!attempt.signal.aborted) setExternalFeedback({ problem: problemFromError(error), retry });
    } finally {
      authorization.current = null;
      setAuthorizing(false);
    }
  }

  // Consume the shortcut once, only after refreshing the account and OAuth setup.
  const connectOnLoad = useRef(connect);
  const startConnection = useEffectEvent(() => {
    if (!app || app.status === "connected" || app.official?.setupProblem) return;
    if (app.official) {
      const connections = app.connections ?? [];
      if (connections.length <= 1) void authorize(connections[0]?.id);
    } else if (app.authentication === "bearer" && (!app.hasCredential || app.status === "authorization_required")) {
      setEditing(true);
    }
  });
  useEffect(() => {
    if (!connectOnLoad.current || !detail.isFetchedAfterMount || detail.isFetching) return;
    connectOnLoad.current = false;
    if (detail.isSuccess) startConnection();
  }, [detail.isFetchedAfterMount, detail.isFetching, detail.isSuccess]);

  function remove(connection: string | undefined) {
    if (authorization.current || id === undefined) return;
    void write.run(() => {
      clearFeedback();
      return removeApp.mutateAsync({ appId: id, connection });
    });
  }

  function removalDialog(target: Pick<McpApp, "id" | "account">, appName: string, connection?: string) {
    const name = target.account || appName;
    const messages = connection ? {
      action: "mcpStore.disconnect", label: "mcpStore.disconnectAccount", title: "mcpStore.confirmDisconnectAccount",
    } as const : {
      action: "mcpStore.remove", label: "mcpStore.removeApp", title: "mcpStore.confirmRemoveApp",
    } as const;
    const verb = translate(locale, messages.action);
    const label = translate(locale, messages.label, { name });
    const title = translate(locale, messages.title, { name });
    return <ConfirmDialog open={removal === target.id} onOpenChange={open => {
      if (write.isRunning()) return;
      clearFeedback();
      setRemoval(open ? target.id : undefined);
    }} disabled={!!pending}
      trigger={<Button variant="destructive" size="sm" disabled={detail.isFetching || !!pending} aria-label={label}>{verb}</Button>}
      title={title} titleClassName="wrap-anywhere"
      description={translate(locale, "mcpStore.removeConnectionDescription")}
      cancelLabel={translate(locale, "mcpStore.cancel")} confirmVariant="destructive"
      confirmLabel={<>{pending === "remove" && <Spinner data-icon="inline-start" aria-hidden />} {verb}</>}
      onConfirm={() => remove(connection)}>
      {feedback && <ProblemDisplay problem={feedback.problem} actions={{ ...retryAction, reload }} busy={!!pending} />}
    </ConfirmDialog>;
  }

  async function openSource(url: string) {
    if (!app?.official) return;
    clearFeedback();
    try {
      await resultOf(commands.openBrowser(url));
    } catch (error) {
      setExternalFeedback({ problem: shellNotice(error, { code: "shell_browser_open_failed" }), retry: () => void openSource(url) });
    }
  }

  // Use the listing for presentation only. Actions still depend on the detail query.
  const preview = app ?? client.getQueryData(listKey)?.find(entry => entry.id === id);
  const title = id === undefined ? translate(locale, "mcpStore.addCustomMcp")
    : editing ? (app ? translate(locale, "mcpStore.editNamedApp", { name: app.name }) : translate(locale, "mcpStore.editApp"))
    : preview?.name ?? translate(locale, "mcpStore.appDetails");

  const busy = detail.isFetching || !!pending;
  const description = preview && mcpAppDescription(locale, preview);
  const canConnect = app?.official?.authorizationMode && !app.official.setupProblem && !app.connections?.length;
  const editButton = app && <Button variant={app.official ? "outline" : "default"} size="sm" disabled={busy} onClick={() => {
    clearFeedback();
    setEditing(true);
  }}>
    {translate(locale, app.official ? "mcpStore.editPermissions" : "mcpStore.edit")}
  </Button>;

  return <section aria-labelledby="mcp-page-title" className="flex min-w-0 flex-col gap-5">
    <Button id="settings-connect-apps" variant="ghost" size="sm" className="-ms-2 self-start" disabled={!!pending}
      onClick={() => { if (!write.isRunning() && !authorization.current) back(); }}>
      <ArrowLeftIcon data-icon="inline-start" />{translate(locale, "mcpStore.backToConnectors")}
    </Button>
    <header className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-3">
        {!editing && preview && <McpAppLogo app={preview} size="large" />}
        <h2 id="mcp-page-title" ref={heading} tabIndex={-1} className="min-w-0 flex-1 text-lg font-semibold tracking-tight wrap-anywhere outline-none">{title}</h2>
        {!editing && detail.isFetching && <span role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
          <Spinner aria-hidden /> <span className="sr-only">{translate(locale, preview?.official ? "mcpStore.loadingDetails" : "mcpStore.loadingConnection")}</span>
        </span>}
        {!editing && canConnect && <Button variant="secondary" disabled={busy} onClick={() => void authorize()}>
          <PlusIcon data-icon="inline-start" />{translate(locale, "mcpStore.connectAccount")}
        </Button>}
      </div>
      {!editing && description && <p className="text-muted-foreground wrap-anywhere">{description}</p>}
    </header>
    {editing ? <McpAppForm app={app} saving={pending === "save"} problem={feedback?.problem} save={save}
      clearProblem={clearFeedback} reload={reload} cancel={() => {
        if (write.isRunning()) return;
        clearFeedback();
        if (id === undefined) back();
        else setEditing(false);
      }} /> : <>
      {detailProblem && <ProblemDisplay
        problem={detailProblem}
        actions={{ retry: () => void detail.refetch(), reload }} busy={detail.isFetching} />}
      {!removal && feedback && <ProblemDisplay problem={feedback.problem} actions={{ ...retryAction, reload }} busy={!!pending} />}
      {app?.official && <section aria-labelledby="mcp-connections" className="flex flex-col gap-2">
        <h3 id="mcp-connections" className="px-3 text-xs text-muted-foreground">{translate(locale, "mcpStore.connections")}</h3>
        {app.official.setupProblem && <Alert><AlertDescription>
          <ProblemDisplay problem={app.official.setupProblem} variant="inline" />
        </AlertDescription></Alert>}
        {pending === "authorize" && <div className="flex flex-wrap items-center gap-2">
          <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner aria-hidden /> {translate(locale, "mcpStore.completeAuthorization")}</p>
          <Button variant="outline" size="sm" onClick={() => authorization.current?.abort()}>{translate(locale, "mcpStore.cancel")}</Button>
        </div>}
        <div className="divide-y divide-border rounded-xl border">
          {app.connections?.length ? <ul role="list" className="divide-y divide-border">
            {app.connections.map(connection => <li key={connection.id} className="flex min-w-0 flex-wrap items-center gap-2 p-4">
              <h4 className="font-medium wrap-anywhere">{connection.account || app.name}</h4>
              <McpStatus app={connection} />
              <div className="ml-auto flex flex-wrap gap-2" aria-label={translate(locale, "mcpStore.manageAccount", { name: connection.account ?? app.name })} role="group">
                {app.official?.authorizationMode && <Button variant="outline" size="sm" disabled={busy}
                  onClick={() => void authorize(connection.id)}>{translate(locale, "mcpStore.reconnect")}</Button>}
                {removalDialog(connection, app.name, connection.id)}
              </div>
            </li>)}
          </ul> : <div className="flex flex-wrap items-center justify-between gap-2 p-4">
            <span>{translate(locale, "mcpStore.noConnections")}</span><McpStatus app={app} />
          </div>}
          <p className="px-4 py-3 text-xs text-muted-foreground wrap-anywhere">OAuth · {app.endpoint}</p>
        </div>
      </section>}
      {app && !app.official && <CustomConnection app={app} />}
      {app && <section aria-labelledby="mcp-permissions" className="flex flex-col gap-2">
        <h3 id="mcp-permissions" className="px-3 text-xs text-muted-foreground">{translate(locale, "mcpStore.toolPermissions")}</h3>
        <div className="divide-y divide-border rounded-xl border">
          <div className="flex flex-wrap items-center justify-between gap-2 p-4">
            <Badge variant="secondary">{translate(locale, `mcpStore.permission.${app.permission}`)}</Badge>
            {app.official && editButton}
          </div>
          {app.official ? app.connections?.map(connection => <div key={connection.id}>
            {app.connectionCount > 1 && <h4 className="px-4 pt-3 font-medium wrap-anywhere">{connection.account}</h4>}
            <McpTools tools={connection.tools} />
          </div>) : <McpTools tools={app.tools} />}
        </div>
      </section>}
      {app?.official && <McpOfficialInformation official={app.official} openSource={openSource} />}
      {app && !app.official && <footer className="flex flex-wrap justify-end gap-2">
        <Button variant="outline" size="sm" disabled={busy} onClick={() => void detail.refetch()}>
          <RefreshCwIcon data-icon="inline-start" /> {translate(locale, "mcpStore.refreshConnection")}
        </Button>
        {editButton}
        {removalDialog(app, app.name)}
      </footer>}
    </>}
  </section>;
}

function mcpStatusLabel(locale: Locale, app: Pick<McpApp, "status" | "official">) {
  return app.official?.setupProblem && app.status === "not_connected"
    ? translate(locale, "mcpStore.authorizationUnavailable") : translate(locale, `mcpStore.status.${app.status}`);
}

function McpStatus({ app }: { app: Pick<McpApp, "status" | "official"> }) {
  const { locale } = useDisplayLanguage();
  return <Badge variant={app.status === "connected" ? "secondary" : "outline"}>{mcpStatusLabel(locale, app)}</Badge>;
}

function CustomConnection({ app }: { app: McpApp }) {
  const { locale } = useDisplayLanguage();
  const authentication = translate(locale, app.authentication === "none" ? "mcpStore.noAuthentication"
    : app.hasCredential ? "mcpStore.bearerTokenSaved" : "mcpStore.bearerTokenMissing");

  return <div className="flex min-w-0 flex-col gap-4">
    <dl className="grid grid-cols-[max-content_minmax(0,1fr)] items-start gap-x-4 gap-y-2 rounded-xl border p-4">
      <dt className="text-muted-foreground">{translate(locale, "mcpStore.status")}</dt><dd><McpStatus app={app} /></dd>
      <dt className="text-muted-foreground">{translate(locale, "mcpStore.endpoint")}</dt><dd className="wrap-anywhere">{app.endpoint}</dd>
      <dt className="text-muted-foreground">{translate(locale, "mcpStore.account")}</dt>
      <dd className="wrap-anywhere">{app.account ?? translate(locale, "mcpStore.noAccount")}</dd>
      <dt className="text-muted-foreground">{translate(locale, "mcpStore.authentication")}</dt><dd>{authentication}</dd>
    </dl>
    {app.status === "authorization_required" && <Alert><CircleAlertIcon /><AlertDescription>
      <ProblemDisplay problem={bearerTokenRequired} variant="inline" />
    </AlertDescription></Alert>}
  </div>;
}

function McpTools({ tools }: { tools: McpApp["tools"] }) {
  const { locale } = useDisplayLanguage();
  if (!tools.length) return <Empty className="p-3">
    <EmptyHeader><EmptyDescription>{translate(locale, "mcpStore.noTools")}</EmptyDescription></EmptyHeader>
  </Empty>;

  return <div className="divide-y divide-border">
    {[true, false].map(readOnly => {
      const group = tools.filter(tool => tool.readOnly === readOnly);
      if (!group.length) return null;
      return <Collapsible key={String(readOnly)}>
        <CollapsibleTrigger className="flex w-full cursor-pointer items-center gap-2 rounded-xl p-4 text-left hover:bg-muted/60 aria-expanded:[&>svg]:rotate-90">
          <ChevronRightIcon aria-hidden="true" className="size-4 text-muted-foreground transition-transform" />
          {translate(locale, readOnly ? "mcpStore.reads" : "mcpStore.writes")}
          <span className="text-muted-foreground">{new Intl.NumberFormat(locale).format(group.length)}</span>
        </CollapsibleTrigger>
        <CollapsibleContent>
          <ul role="list" className="divide-y divide-border px-4 pb-2">
            {group.map(tool => <li key={tool.name} className="flex flex-col gap-1 py-2 wrap-anywhere">
              <span className="font-medium">{tool.name}</span>
              {tool.description && <p className="text-muted-foreground">{tool.description}</p>}
            </li>)}
          </ul>
        </CollapsibleContent>
      </Collapsible>;
    })}
  </div>;
}

function McpAppForm({ app, saving, problem, save, clearProblem, reload, cancel }: {
  app: McpApp | undefined;
  saving: boolean;
  problem: DisplayProblem | undefined;
  save: (app: McpAppUpdate) => void;
  clearProblem: () => void;
  reload: () => void;
  cancel: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const [draft, setDraft] = useState<McpAppDraft>(() => ({
    name: app?.name ?? "", description: app?.description ?? "", endpoint: app?.endpoint ?? "", account: app?.account ?? "",
    authentication: app?.authentication === "bearer" ? "bearer" : "none", credential: "",
    permission: app?.permission ?? "automatic_review",
  }));
  const update = mcpAppUpdate(draft);
  const canSave = !saving && (app?.official || !!update.name && !!update.endpoint);
  const canKeepCredential = app?.hasCredential && app.endpoint === update.endpoint && app.account === update.account;

  function change(next: McpAppDraft) {
    setDraft(next);
    clearProblem();
  }

  function field(name: keyof McpAppDraft, helpId?: string, notice = problem) {
    const { error, id, control } = problemField(notice, name, `mcp-${name}`, helpId);
    return { invalid: control["aria-invalid"], control, error: error && <ProblemDisplay problem={error} id={id} variant="field" /> };
  }

  const name = field("name");
  const description = field("description");
  const endpoint = field("endpoint", "mcp-endpoint-help");
  const account = field("account", "mcp-account-help");
  const authentication = field("authentication");
  const missingCredential = app?.status === "authorization_required" && !canKeepCredential && !update.credential;
  const credential = field("credential", "mcp-credential-help", problem ?? (missingCredential ? bearerTokenRequired : undefined));
  const permission = field("permission");
  const inlineProblem = permission.invalid || !app?.official && (
    name.invalid || description.invalid || endpoint.invalid || account.invalid || authentication.invalid
    || draft.authentication === "bearer" && credential.invalid
  );

  return <form noValidate onSubmit={event => {
    event.preventDefault();
    if (canSave) save(update);
  }}>
    <FieldGroup className="gap-4">
      {!app?.official && <>
        <Field data-disabled={saving} data-invalid={name.invalid}>
          <FieldLabel htmlFor="mcp-name">{translate(locale, "mcpStore.name")}</FieldLabel>
          <Input id="mcp-name" required disabled={saving} value={draft.name} {...name.control}
            onChange={event => change({ ...draft, name: event.target.value })} />
          {name.error}
        </Field>
        <Field data-disabled={saving} data-invalid={description.invalid}>
          <FieldLabel htmlFor="mcp-description">{translate(locale, "mcpStore.description")}</FieldLabel>
          <Textarea id="mcp-description" rows={2} disabled={saving} value={draft.description} {...description.control}
            onChange={event => change({ ...draft, description: event.target.value })} />
          {description.error}
        </Field>
        <Field data-disabled={saving} data-invalid={endpoint.invalid}>
          <FieldLabel htmlFor="mcp-endpoint">{translate(locale, "mcpStore.mcpEndpoint")}</FieldLabel>
          <Input id="mcp-endpoint" type="url" required disabled={saving} value={draft.endpoint} {...endpoint.control}
            onChange={event => change(changeMcpConnection(draft, { endpoint: event.target.value }))} />
          <FieldDescription id="mcp-endpoint-help">{translate(locale, "mcpStore.endpointHelp")}</FieldDescription>
          {endpoint.error}
        </Field>
        <Field data-disabled={saving} data-invalid={account.invalid}>
          <FieldLabel htmlFor="mcp-account">{translate(locale, "mcpStore.accountOrWorkspace")}</FieldLabel>
          <Input id="mcp-account" disabled={saving} value={draft.account} {...account.control}
            onChange={event => change(changeMcpConnection(draft, { account: event.target.value }))} />
          <FieldDescription id="mcp-account-help">{translate(locale, "mcpStore.accountHelp")}</FieldDescription>
          {account.error}
        </Field>
        <Field data-disabled={saving} data-invalid={authentication.invalid}>
          <FieldLabel id="mcp-authentication">{translate(locale, "mcpStore.authentication")}</FieldLabel>
          <ToggleGroup aria-labelledby="mcp-authentication" size="sm" variant="outline" spacing={0} {...authentication.control}
            disabled={saving} value={[draft.authentication]} onValueChange={([authentication]) => {
              if (authentication === "none" || authentication === "bearer") change(changeMcpConnection(draft, { authentication }));
            }}>
            <ToggleGroupItem value="none">{translate(locale, "mcpStore.noAuthentication")}</ToggleGroupItem>
            <ToggleGroupItem value="bearer">{translate(locale, "mcpStore.bearerToken")}</ToggleGroupItem>
          </ToggleGroup>
          {authentication.error}
        </Field>
        {draft.authentication === "bearer" && <Field data-disabled={saving} data-invalid={credential.invalid}>
          <FieldLabel htmlFor="mcp-credential">{translate(locale, canKeepCredential ? "mcpStore.replacementBearerToken" : "mcpStore.bearerToken")}</FieldLabel>
          <Input id="mcp-credential" type="password" autoComplete="new-password" disabled={saving} value={draft.credential}
            {...credential.control} onChange={event => change({ ...draft, credential: event.target.value })} />
          <FieldDescription id="mcp-credential-help">{translate(locale, canKeepCredential ? "mcpStore.keepTokenHelp" : "mcpStore.enterTokenHelp")}</FieldDescription>
          {credential.error}
        </Field>}
      </>}
      <Field data-disabled={saving} data-invalid={permission.invalid}>
        <FieldLabel id="mcp-permission">{translate(locale, "mcpStore.permissions")}</FieldLabel>
        <ToggleGroup aria-labelledby="mcp-permission" className="flex-wrap" size="sm" variant="outline" disabled={saving}
          {...permission.control} value={[draft.permission]} onValueChange={([selected]) => {
            const permission = permissionModes.find(mode => mode === selected);
            if (permission) change({ ...draft, permission });
          }}>
          {permissionModes.map(mode => <ToggleGroupItem key={mode} value={mode}>{translate(locale, `mcpStore.permission.${mode}`)}</ToggleGroupItem>)}
        </ToggleGroup>
        {permission.error}
      </Field>
      {problem && !inlineProblem && <ProblemDisplay problem={problem} actions={{ retry: () => { if (canSave) save(update); }, reload }} busy={!canSave} />}
      <footer className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="outline" disabled={saving} onClick={cancel}>{translate(locale, "mcpStore.cancel")}</Button>
        <Button type="submit" disabled={!canSave}>
          {saving && <Spinner data-icon="inline-start" aria-hidden />} {translate(locale, app ? "mcpStore.saveChanges" : "mcpStore.addApp")}
        </Button>
      </footer>
    </FieldGroup>
  </form>;
}
