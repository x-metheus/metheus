import { useEffect, useRef, useState } from "react";
import { skipToken, useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleAlertIcon, PlusIcon, RefreshCwIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription,
  AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Empty, EmptyDescription, EmptyHeader } from "@/components/ui/empty";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { agentDaemon, DaemonError, type McpApp, type McpAppUpdate, type McpPermission } from "../../lib/agentDaemon.ts";
import type { ProblemBody } from "../../lib/generated/problems.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import {
  authorizeMcpApp, changeMcpConnection, filterMcpApps, mcpAppDescription, mcpAppKindKey, mcpAppUpdate, mcpCategory,
  mcpCategoryLabel, type McpAppDraft,
} from "../../lib/mcpApps.ts";
import { decodeShellProblem, shellNotice, type ShellNotice } from "../../lib/problems.ts";
import { getShell } from "../../lib/shell.ts";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

const permissionModes = ["automatic_review", "always_allow", "requires_approval", "blocked"] as const satisfies readonly McpPermission[];
const mcpListKey = (baseUrl: string) => ["mcp-apps", baseUrl];

export function ConnectApps({ baseUrl }: { baseUrl: string }) {
  const { locale } = useDisplayLanguage();
  const appsQuery = useQuery({
    queryKey: mcpListKey(baseUrl),
    queryFn: ({ signal }) => agentDaemon.mcpApps(baseUrl, signal),
    refetchOnMount: "always",
  });
  const [search, setSearch] = useState("");
  const [connectedOnly, setConnectedOnly] = useState(false);
  const [category, setCategory] = useState("");
  const [selection, setSelection] = useState<{ id?: string }>();
  const apps = appsQuery.data ?? [];
  const categories = [...new Set(apps.map(mcpCategory))].map(value => ({ value, label: mcpCategoryLabel(locale, value) }));
  const collator = new Intl.Collator(locale);
  categories.sort((a, b) => collator.compare(a.label, b.label));
  const categoryOptions = [{ value: "", label: translate(locale, "mcpStore.allCategories") }, ...categories];
  const filtered = filterMcpApps(apps, search, connectedOnly, category, locale);
  const connected = apps.filter(app => app.status === "connected").length;
  const numbers = new Intl.NumberFormat(locale);
  const plurals = new Intl.PluralRules(locale);

  return <section aria-labelledby="settings-connect-apps" className="flex flex-col gap-4">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h2 id="settings-connect-apps" tabIndex={-1} className="text-lg font-semibold tracking-tight">MCP App Store</h2>
      <Button variant="outline" size="sm" disabled={!appsQuery.data} onClick={() => setSelection({})}>
        <PlusIcon data-icon="inline-start" /> {translate(locale, "mcpStore.addCustomMcp")}
      </Button>
    </div>
    {appsQuery.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
      <Spinner aria-hidden /> {translate(locale, "mcpStore.loadingApps")}
    </p>}
    {appsQuery.isError && (appsQuery.error instanceof DaemonError && appsQuery.error.problem
      ? <ProblemDisplay problem={appsQuery.error.problem} actions={{ retry: () => void appsQuery.refetch() }} busy={appsQuery.isFetching} />
      : <>
        <ProblemDisplay problem="Could not load apps from the Agent Daemon." />
        <Button variant="outline" size="sm" className="self-start" disabled={appsQuery.isFetching} onClick={() => void appsQuery.refetch()}>
          <RefreshCwIcon data-icon="inline-start" /> {translate(locale, "mcpStore.tryAgain")}
        </Button>
      </>)}
    {appsQuery.data && <>
      <FieldGroup className="flex-row flex-wrap items-end justify-between gap-4">
        <Field className="flex-[1_1_13rem]">
          <FieldLabel htmlFor="mcp-app-search" className="sr-only">{translate(locale, "mcpStore.searchApps")}</FieldLabel>
          <Input id="mcp-app-search" type="search" placeholder={translate(locale, "mcpStore.searchApps")} value={search} onChange={event => setSearch(event.target.value)} />
        </Field>
        <Field className="w-auto">
          <FieldLabel htmlFor="mcp-category" className="sr-only">{translate(locale, "mcpStore.category")}</FieldLabel>
          <Select items={categoryOptions} value={category} onValueChange={value => setCategory(value ?? "")}>
            <SelectTrigger id="mcp-category">
              <SelectValue>{category ? mcpCategoryLabel(locale, category) : translate(locale, "mcpStore.allCategories")}</SelectValue>
            </SelectTrigger>
            <SelectContent>
              <SelectGroup>
                {categoryOptions.map(({ value, label }) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
              </SelectGroup>
            </SelectContent>
          </Select>
        </Field>
        <Field orientation="horizontal" className="w-auto self-center">
          <Switch id="mcp-connected-only" checked={connectedOnly} onCheckedChange={setConnectedOnly} />
          <FieldLabel htmlFor="mcp-connected-only">{translate(locale, "mcpStore.connectedOnly")}</FieldLabel>
        </Field>
      </FieldGroup>
      <p role="status" className="text-sm text-muted-foreground">
        {translate(locale, plurals.select(apps.length) === "one" ? "mcpStore.listSummaryOne" : "mcpStore.listSummaryOther", {
          connected: numbers.format(connected), visible: numbers.format(filtered.length), total: numbers.format(apps.length),
        })}
      </p>
      {filtered.length > 0 ? <ul role="list" className="divide-y divide-border rounded-xl border">
        {filtered.map(app => {
          const description = mcpAppDescription(locale, app);
          const detailsLabel = app.account
            ? translate(locale, "mcpStore.detailsForAccount", { name: app.name, account: app.account })
            : translate(locale, "mcpStore.detailsFor", { name: app.name });
          return <li key={app.id} className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-3 py-2.5 sm:px-4">
            <div className="min-w-0 flex-[1_1_14rem]">
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <span className="min-w-0 text-sm font-medium wrap-anywhere">{app.name}</span>
                <Badge variant="outline">{translate(locale, mcpAppKindKey(app))}</Badge>
                <McpStatus app={app} />
                {app.official && <span className="text-sm text-muted-foreground">{mcpCategoryLabel(locale, app.official.category)}</span>}
                {app.official && !!app.connectionCount && <span className="text-sm text-muted-foreground">
                  {translate(locale, plurals.select(app.connectionCount) === "one" ? "mcpStore.connectionCountOne" : "mcpStore.connectionCountOther", {
                    count: numbers.format(app.connectionCount),
                  })}
                </span>}
              </div>
              {app.account && <p className="text-sm text-muted-foreground wrap-anywhere">{app.account}</p>}
              {description && <p className="line-clamp-2 text-sm text-muted-foreground wrap-anywhere">{description}</p>}
            </div>
            <Button variant="ghost" size="sm" aria-label={detailsLabel}
              onClick={() => setSelection({ id: app.id })}>{translate(locale, "mcpStore.details")}</Button>
          </li>;
        })}
      </ul> : <Empty className="rounded-xl border p-4">
        <EmptyHeader><EmptyDescription>{translate(locale, apps.length ? "mcpStore.noMatchingApps" : "mcpStore.noApps")}</EmptyDescription></EmptyHeader>
      </Empty>}
    </>}
    {selection && <McpAppDialog baseUrl={baseUrl} initialId={selection.id} close={() => setSelection(undefined)} />}
  </section>;
}

function McpAppDialog({ baseUrl, initialId, close }: { baseUrl: string; initialId: string | undefined; close: () => void }) {
  const { locale } = useDisplayLanguage();
  const client = useQueryClient();
  const listKey = mcpListKey(baseUrl);
  const [id, setId] = useState(initialId);
  const [editing, setEditing] = useState(id === undefined);
  const [removal, setRemoval] = useState<string>();
  const [pending, setPending] = useState<"save" | "remove" | "authorize">();
  const [error, setError] = useState<string | ProblemBody | ShellNotice>("");
  const authorization = useRef<AbortController>(null);
  useEffect(() => () => authorization.current?.abort(), []);
  const detail = useQuery<McpApp>({
    queryKey: [...listKey, id],
    queryFn: id === undefined ? skipToken : async ({ signal }) => {
      const loaded = await agentDaemon.mcpApp(baseUrl, id, signal);
      if (!signal.aborted) {
        client.setQueryData<McpApp[]>(listKey, apps => apps?.map(app => app.id === loaded.id ? loaded : app));
      }
      return loaded;
    },
    enabled: !editing,
    staleTime: 0,
    retry: false,
    refetchOnMount: "always",
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  const app = detail.data;

  async function save(update: McpAppUpdate) {
    if (pending) return;
    setPending("save");
    setError("");
    try {
      const saved = id === undefined ? await agentDaemon.createMcpApp(baseUrl, update) : app?.official
        ? await agentDaemon.saveMcpPermissions(baseUrl, id, update.permission)
        : await agentDaemon.saveMcpApp(baseUrl, id, update);
      await client.cancelQueries({ queryKey: listKey, exact: true });
      client.setQueryData<McpApp[]>(listKey, apps => apps && (apps.some(app => app.id === saved.id)
        ? apps.map(app => app.id === saved.id ? saved : app) : [...apps, saved]));
      client.setQueryData([...listKey, saved.id], saved);
      setId(saved.id);
      setEditing(false);
    } catch (error) {
      setError(error instanceof DaemonError ? error.problem ?? error.message : "Could not save the app.");
    } finally {
      setPending(undefined);
    }
  }

  async function authorize(connection?: string) {
    if (!app?.official?.authorizationMode || pending || authorization.current) return;
    const attempt = new AbortController();
    authorization.current = attempt;
    setPending("authorize");
    setError("");
    try {
      await authorizeMcpApp(baseUrl, app, connection, attempt.signal);
      await client.invalidateQueries({ queryKey: listKey });
    } catch (error) {
      if (!attempt.signal.aborted) {
        setError(decodeShellProblem(error) ?? ((error instanceof DaemonError && error.problem) || (error instanceof Error ? error.message : "Could not authorize this connection.")));
      }
    } finally {
      authorization.current = null;
      setPending(undefined);
    }
  }

  async function remove(connection: string | undefined) {
    if (pending || id === undefined) return;
    setPending("remove");
    setError("");
    try {
      if (connection) {
        await agentDaemon.removeMcpConnection(baseUrl, id, connection);
        setRemoval(undefined);
        await client.invalidateQueries({ queryKey: listKey });
        return;
      }
      await agentDaemon.removeMcpApp(baseUrl, id);
      await client.cancelQueries({ queryKey: listKey, exact: true });
      client.setQueryData<McpApp[]>(listKey, apps => apps?.filter(app => app.id !== id));
      client.removeQueries({ queryKey: [...listKey, id], exact: true });
      close();
    } catch (error) {
      setError(error instanceof DaemonError ? error.problem ?? error.message : "Could not remove this connection.");
    } finally {
      setPending(undefined);
    }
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
    return <AlertDialog open={removal === target.id} onOpenChange={open => {
      if (pending) return;
      setError("");
      setRemoval(open ? target.id : undefined);
    }}>
      <AlertDialogTrigger render={<Button variant="destructive" size="sm" disabled={detail.isFetching || !!pending} />}
        aria-label={label}>{verb}</AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle className="wrap-anywhere">{title}</AlertDialogTitle>
          <AlertDialogDescription>{translate(locale, "mcpStore.removeConnectionDescription")}</AlertDialogDescription>
        </AlertDialogHeader>
        {error && <ProblemDisplay problem={error} actions={{ retry: () => void remove(connection) }} busy={!!pending} />}
        <AlertDialogFooter>
          <AlertDialogCancel disabled={!!pending}>{translate(locale, "mcpStore.cancel")}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" disabled={!!pending} onClick={() => void remove(connection)}>
            {pending === "remove" && <Spinner data-icon="inline-start" aria-hidden />} {verb}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>;
  }

  const title = id === undefined ? translate(locale, "mcpStore.addCustomMcp")
    : editing ? (app ? translate(locale, "mcpStore.editNamedApp", { name: app.name }) : translate(locale, "mcpStore.editApp"))
    : app?.name ?? translate(locale, "mcpStore.appDetails");

  return <Dialog open onOpenChange={open => { if (!open && !pending) close(); }}>
    <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-xl" showCloseButton={!pending}
      closeLabel={translate(locale, "mcpStore.close")}>
      <DialogHeader className="pr-7">
        <DialogTitle className="wrap-anywhere">{title}</DialogTitle>
      </DialogHeader>
      {editing ? <McpAppForm app={app} saving={pending === "save"} error={error} save={update => void save(update)} cancel={() => {
        setError("");
        if (id === undefined) close();
        else setEditing(false);
      }} /> : <>
        {detail.isFetching && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
          <Spinner aria-hidden /> {translate(locale, app?.official ? "mcpStore.loadingDetails" : "mcpStore.loadingConnection")}
        </p>}
        {detail.isError && <ProblemDisplay
          problem={(detail.error instanceof DaemonError && detail.error.problem) || "Could not load app details from the Agent Daemon."}
          actions={{ retry: () => void detail.refetch() }} busy={detail.isFetching} />}
        {app && <McpAppDetails app={app} openSource={async () => {
          if (!app.official) return;
          setError("");
          try {
            await getShell().browser.open(app.official.documentationUrl);
          } catch (error) {
            setError(shellNotice(error, { code: "shell_browser_open_failed" }));
          }
        }} />}
        {app?.official && <section aria-labelledby="mcp-connections" className="flex flex-col gap-2">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h3 id="mcp-connections" className="font-medium">{translate(locale, "mcpStore.connections")}</h3>
            {app.official.authorizationMode && !app.connections?.length &&
              <Button size="sm" disabled={detail.isFetching || !!pending} onClick={() => void authorize()}>{translate(locale, "mcpStore.connectAccount")}</Button>}
          </div>
          {pending === "authorize" && <div className="flex flex-wrap items-center gap-2">
            <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner aria-hidden /> {translate(locale, "mcpStore.completeAuthorization")}</p>
            <Button variant="outline" size="sm" onClick={() => authorization.current?.abort()}>{translate(locale, "mcpStore.cancel")}</Button>
          </div>}
          {app.connections?.length ? <ul role="list" className="divide-y divide-border rounded-xl border">
            {app.connections.map(connection => <li key={connection.id} className="flex min-w-0 flex-col gap-3 p-3">
              <div className="flex flex-wrap items-center gap-2">
                <h4 className="font-medium wrap-anywhere">{connection.account}</h4>
                <McpStatus app={connection} />
              </div>
              <div className="flex flex-wrap gap-2" aria-label={translate(locale, "mcpStore.manageAccount", { name: connection.account ?? app.name })} role="group">
                {app.official?.authorizationMode && <Button variant="outline" size="sm" disabled={detail.isFetching || !!pending}
                  onClick={() => void authorize(connection.id)}>{translate(locale, "mcpStore.reconnect")}</Button>}
                {removalDialog(connection, app.name, connection.id)}
              </div>
              <McpTools tools={connection.tools} />
            </li>)}
          </ul> : <Empty className="p-3">
            <EmptyHeader><EmptyDescription>{translate(locale, "mcpStore.noConnections")}</EmptyDescription></EmptyHeader>
          </Empty>}
        </section>}
        {!removal && error && <ProblemDisplay problem={error} />}
        <DialogFooter>
          {app && !app.official && <Button variant="outline" size="sm" disabled={detail.isFetching || !!pending} onClick={() => void detail.refetch()}>
            <RefreshCwIcon data-icon="inline-start" /> {translate(locale, "mcpStore.refreshConnection")}
          </Button>}
          {app && <>
            <Button variant={app.official ? "outline" : "default"} size="sm" disabled={detail.isFetching || !!pending} onClick={() => setEditing(true)}>
              {translate(locale, app.official ? "mcpStore.editPermissions" : "mcpStore.edit")}
            </Button>
            {!app.official && removalDialog(app, app.name)}
          </>}
        </DialogFooter>
      </>}
    </DialogContent>
  </Dialog>;
}

function McpStatus({ app }: { app: Pick<McpApp, "status" | "official"> }) {
  const { locale } = useDisplayLanguage();
  const label = app.official?.setupReason && app.status === "not_connected"
    ? translate(locale, "mcpStore.authorizationUnavailable") : translate(locale, `mcpStore.status.${app.status}`);
  return <Badge variant={app.status === "connected" ? "secondary" : "outline"}>{label}</Badge>;
}

function McpAppDetails({ app, openSource }: { app: McpApp; openSource: () => Promise<void> }) {
  const { locale } = useDisplayLanguage();
  const description = mcpAppDescription(locale, app);
  const authentication = app.authentication === "oauth" ? "OAuth"
    : translate(locale, app.authentication === "none" ? "mcpStore.noAuthentication"
      : app.hasCredential ? "mcpStore.bearerTokenSaved" : "mcpStore.bearerTokenMissing");

  return <div className="flex min-w-0 flex-col gap-4">
    {description && <p className="wrap-anywhere">{description}</p>}
    {app.official && <a href={app.official.documentationUrl} className="self-start underline underline-offset-4"
      onAuxClick={event => event.preventDefault()} onClick={event => { event.preventDefault(); void openSource(); }}>
      {translate(locale, "mcpStore.officialDocumentation")}
    </a>}
    <dl className="grid grid-cols-[max-content_minmax(0,1fr)] items-start gap-x-4 gap-y-2">
      <dt className="text-muted-foreground">{translate(locale, "mcpStore.status")}</dt><dd><McpStatus app={app} /></dd>
      <dt className="text-muted-foreground">{translate(locale, "mcpStore.endpoint")}</dt><dd className="wrap-anywhere">{app.endpoint}</dd>
      {!app.official && <>
        <dt className="text-muted-foreground">{translate(locale, "mcpStore.account")}</dt>
        <dd className="wrap-anywhere">{app.account ?? translate(locale, "mcpStore.noAccount")}</dd>
      </>}
      <dt className="text-muted-foreground">{translate(locale, "mcpStore.authentication")}</dt><dd>{authentication}</dd>
    </dl>
    {app.official?.setupReason && <Alert><CircleAlertIcon /><AlertDescription>{app.official.setupReason}</AlertDescription></Alert>}
    {!app.official && app.status === "authorization_required" && <Alert><CircleAlertIcon /><AlertDescription>
      {translate(locale, "mcpStore.editConnectionTokenHelp")}
    </AlertDescription></Alert>}
    <div className="flex flex-wrap items-center gap-2">
      <h3 className="font-medium">{translate(locale, "mcpStore.permissions")}</h3>
      <Badge variant="secondary">{translate(locale, `mcpStore.permission.${app.permission}`)}</Badge>
    </div>
    {!app.official && <section aria-labelledby="mcp-tools" className="flex flex-col gap-2">
      <h3 id="mcp-tools" className="font-medium">{translate(locale, "mcpStore.tools")}</h3>
      <McpTools tools={app.tools} />
    </section>}
  </div>;
}

function McpTools({ tools }: { tools: McpApp["tools"] }) {
  const { locale } = useDisplayLanguage();
  return tools.length ? <ul role="list" className="divide-y divide-border rounded-xl border">
    {tools.map(tool => <li key={tool.name} className="flex flex-col gap-1 px-3 py-2 wrap-anywhere">
      <span className="font-medium">{tool.name}</span>
      {tool.description && <p className="text-muted-foreground">{tool.description}</p>}
    </li>)}
  </ul> : <Empty className="p-2">
    <EmptyHeader><EmptyDescription>{translate(locale, "mcpStore.noTools")}</EmptyDescription></EmptyHeader>
  </Empty>;
}

function McpAppForm({ app, saving, error, save, cancel }: {
  app: McpApp | undefined;
  saving: boolean;
  error: string | ProblemBody | ShellNotice;
  save: (app: McpAppUpdate) => void;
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

  return <form onSubmit={event => {
    event.preventDefault();
    if (canSave) save(update);
  }}>
    <FieldGroup className="gap-4">
      {!app?.official && <>
      <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-name">{translate(locale, "mcpStore.name")}</FieldLabel>
        <Input id="mcp-name" required disabled={saving} value={draft.name} onChange={event => setDraft({ ...draft, name: event.target.value })} />
      </Field>
      <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-description">{translate(locale, "mcpStore.description")}</FieldLabel>
        <Textarea id="mcp-description" rows={2} disabled={saving} value={draft.description}
          onChange={event => setDraft({ ...draft, description: event.target.value })} />
      </Field>
      <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-endpoint">{translate(locale, "mcpStore.mcpEndpoint")}</FieldLabel>
        <Input id="mcp-endpoint" type="url" required disabled={saving} value={draft.endpoint} aria-describedby="mcp-endpoint-help"
          onChange={event => setDraft(changeMcpConnection(draft, { endpoint: event.target.value }))} />
        <FieldDescription id="mcp-endpoint-help">{translate(locale, "mcpStore.endpointHelp")}</FieldDescription>
      </Field>
      <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-account">{translate(locale, "mcpStore.accountOrWorkspace")}</FieldLabel>
        <Input id="mcp-account" disabled={saving} value={draft.account} aria-describedby="mcp-account-help"
          onChange={event => setDraft(changeMcpConnection(draft, { account: event.target.value }))} />
        <FieldDescription id="mcp-account-help">{translate(locale, "mcpStore.accountHelp")}</FieldDescription>
      </Field>
      <Field data-disabled={saving}>
        <FieldLabel id="mcp-authentication">{translate(locale, "mcpStore.authentication")}</FieldLabel>
        <ToggleGroup aria-labelledby="mcp-authentication" size="sm" variant="outline" spacing={0}
          disabled={saving} value={[draft.authentication]} onValueChange={([authentication]) => {
            if (authentication === "none" || authentication === "bearer") setDraft(changeMcpConnection(draft, { authentication }));
          }}>
          <ToggleGroupItem value="none">{translate(locale, "mcpStore.noAuthentication")}</ToggleGroupItem>
          <ToggleGroupItem value="bearer">{translate(locale, "mcpStore.bearerToken")}</ToggleGroupItem>
        </ToggleGroup>
      </Field>
      {draft.authentication === "bearer" && <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-credential">{translate(locale, canKeepCredential ? "mcpStore.replacementBearerToken" : "mcpStore.bearerToken")}</FieldLabel>
        <Input id="mcp-credential" type="password" autoComplete="new-password" disabled={saving} value={draft.credential}
          aria-describedby="mcp-credential-help" onChange={event => setDraft({ ...draft, credential: event.target.value })} />
        <FieldDescription id="mcp-credential-help">{translate(locale, canKeepCredential ? "mcpStore.keepTokenHelp" : "mcpStore.enterTokenHelp")}</FieldDescription>
      </Field>}
      </>}
      <Field data-disabled={saving}>
        <FieldLabel id="mcp-permission">{translate(locale, "mcpStore.permissions")}</FieldLabel>
        <ToggleGroup aria-labelledby="mcp-permission" className="flex-wrap" size="sm" variant="outline" disabled={saving}
          value={[draft.permission]} onValueChange={([selected]) => {
            const permission = permissionModes.find(mode => mode === selected);
            if (permission) setDraft({ ...draft, permission });
          }}>
          {permissionModes.map(mode => <ToggleGroupItem key={mode} value={mode}>{translate(locale, `mcpStore.permission.${mode}`)}</ToggleGroupItem>)}
        </ToggleGroup>
      </Field>
      {error && <ProblemDisplay problem={error} actions={{ retry: () => { if (canSave) save(update); } }} busy={!canSave} />}
      <DialogFooter>
        <Button type="button" variant="outline" disabled={saving} onClick={cancel}>{translate(locale, "mcpStore.cancel")}</Button>
        <Button type="submit" disabled={!canSave}>
          {saving && <Spinner data-icon="inline-start" aria-hidden />} {translate(locale, app ? "mcpStore.saveChanges" : "mcpStore.addApp")}
        </Button>
      </DialogFooter>
    </FieldGroup>
  </form>;
}
