import { useState } from "react";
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
import { Field, FieldDescription, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { agentDaemon, DaemonError, type McpApp, type McpAppUpdate, type McpPermission } from "../../lib/agentDaemon.ts";
import { changeMcpConnection, filterMcpApps, mcpAppUpdate, mcpCategory, type McpAppDraft } from "../../lib/mcpApps.ts";
import { getShell } from "../../lib/shell.ts";

const statusLabels = {
  not_connected: "Not connected", connected: "Connected", unavailable: "Unavailable", authorization_required: "Authorization required",
} satisfies Record<McpApp["status"], string>;
const permissionLabels = {
  automatic_review: "Automatic review", always_allow: "Always allow", requires_approval: "Requires approval", blocked: "Blocked",
} satisfies Record<McpPermission, string>;
const permissionModes = Object.keys(permissionLabels) as McpPermission[];
const permissionGroups = [
  { field: "readPermission", label: "Read", readOnly: true },
  { field: "writePermission", label: "Write and unclassified", readOnly: false },
] as const;

const mcpListKey = (baseUrl: string) => ["mcp-apps", baseUrl];

export function ConnectApps({ baseUrl }: { baseUrl: string }) {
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
  const categories = [...new Set(apps.map(mcpCategory))].sort();
  const categoryOptions = [{ value: "", label: "All categories" }, ...categories.map(value => ({ value, label: value }))];
  const filtered = filterMcpApps(apps, search, connectedOnly, category);
  const connected = apps.filter(app => app.status === "connected").length;

  return <section aria-labelledby="settings-connect-apps" className="flex flex-col gap-4">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h2 id="settings-connect-apps" className="text-lg font-semibold tracking-tight">Connect Apps</h2>
      <Button variant="outline" size="sm" disabled={!appsQuery.data} onClick={() => setSelection({})}>
        <PlusIcon data-icon="inline-start" /> Add Custom MCP
      </Button>
    </div>
    {appsQuery.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
      <Spinner /> Loading apps…
    </p>}
    {appsQuery.isError && <>
      <McpError message="Could not load apps from the Agent Daemon." />
      <Button variant="outline" size="sm" className="self-start" disabled={appsQuery.isFetching} onClick={() => void appsQuery.refetch()}>
        <RefreshCwIcon data-icon="inline-start" /> Try again
      </Button>
    </>}
    {appsQuery.data && <>
      <FieldGroup className="flex-row flex-wrap items-end justify-between gap-4">
        <Field className="flex-[1_1_13rem]">
          <FieldLabel htmlFor="mcp-app-search" className="sr-only">Search apps</FieldLabel>
          <Input id="mcp-app-search" type="search" placeholder="Search apps" value={search} onChange={event => setSearch(event.target.value)} />
        </Field>
        <Field className="w-auto">
          <FieldLabel htmlFor="mcp-category" className="sr-only">Category</FieldLabel>
          <Select items={categoryOptions} value={category} onValueChange={value => setCategory(value ?? "")}>
            <SelectTrigger id="mcp-category"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectGroup>
                {categoryOptions.map(({ value, label }) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
              </SelectGroup>
            </SelectContent>
          </Select>
        </Field>
        <Field orientation="horizontal" className="w-auto self-center">
          <Switch id="mcp-connected-only" checked={connectedOnly} onCheckedChange={setConnectedOnly} />
          <FieldLabel htmlFor="mcp-connected-only">Connected only</FieldLabel>
        </Field>
      </FieldGroup>
      <p role="status" className="text-sm text-muted-foreground">{connected} connected · {filtered.length} of {apps.length} apps</p>
      {filtered.length > 0 ? <ul role="list" className="divide-y divide-border rounded-xl border">
        {filtered.map(app => <li key={app.id} className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-3 py-2.5 sm:px-4">
          <div className="min-w-0 flex-[1_1_14rem]">
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className="min-w-0 text-sm font-medium wrap-anywhere">{app.name}</span>
              <Badge variant="outline">{app.official ? "Official MCP" : "Custom MCP"}</Badge>
              <McpStatus app={app} />
              {app.official && <span className="text-sm text-muted-foreground">{app.official.category}</span>}
              {app.official && !!app.connectionCount && <span className="text-sm text-muted-foreground">
                {app.connectionCount} {app.connectionCount === 1 ? "connection" : "connections"}
              </span>}
            </div>
            {app.account && <p className="text-sm text-muted-foreground wrap-anywhere">{app.account}</p>}
            {app.description && <p className="line-clamp-2 text-sm text-muted-foreground wrap-anywhere">{app.description}</p>}
          </div>
          <Button variant="ghost" size="sm" aria-label={`Details for ${app.name}${app.account ? ` (${app.account})` : ""}`}
            onClick={() => setSelection({ id: app.id })}>Details</Button>
        </li>)}
      </ul> : <Empty className="rounded-xl border p-4">
        <EmptyHeader><EmptyDescription>{apps.length ? "No apps match these filters." : "No apps configured for this Agent Daemon."}</EmptyDescription></EmptyHeader>
      </Empty>}
    </>}
    {selection && <McpAppDialog baseUrl={baseUrl} initialId={selection.id} close={() => setSelection(undefined)} />}
  </section>;
}

function McpAppDialog({ baseUrl, initialId, close }: { baseUrl: string; initialId: string | undefined; close: () => void }) {
  const client = useQueryClient();
  const listKey = mcpListKey(baseUrl);
  const [id, setId] = useState(initialId);
  const [editing, setEditing] = useState(id === undefined);
  const [removal, setRemoval] = useState<string>();
  const [pending, setPending] = useState<"save" | "remove" | "oauth" | "refresh">();
  const [flow, setFlow] = useState<string>();
  const [error, setError] = useState("");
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
  const oauth = useQuery({
    queryKey: [...listKey, id, "oauth", flow],
    queryFn: id === undefined || flow === undefined ? skipToken : async ({ signal }) => {
      const status = await agentDaemon.mcpOAuthStatus(baseUrl, id, flow, signal);
      if (status.status === "connected") await client.invalidateQueries({ queryKey: [...listKey, id], exact: true });
      return status;
    },
    staleTime: Infinity,
    retry: false,
    refetchInterval: query => !query.state.error && (query.state.data?.status ?? "pending") === "pending" ? 1500 : false,
    refetchIntervalInBackground: true,
  });
  const awaitingOAuth = !!flow && !oauth.isError && (oauth.data?.status ?? "pending") === "pending";

  async function authorize(connection?: string) {
    if (id === undefined || pending) return;
    setPending("oauth");
    setError("");
    setFlow(undefined);
    try {
      const started = await agentDaemon.startMcpOAuth(baseUrl, id, connection);
      await getShell().browser.open(started.url);
      setFlow(started.id);
    } catch (error) {
      setError(error instanceof DaemonError ? error.message : "Could not open the Linear authorization page.");
    } finally {
      setPending(undefined);
    }
  }

  async function save(update: McpAppUpdate) {
    if (pending) return;
    setPending("save");
    setError("");
    try {
      const saved = id === undefined ? await agentDaemon.createMcpApp(baseUrl, update) : app?.official
        ? await agentDaemon.saveMcpPermissions(baseUrl, id, { readPermission: update.readPermission, writePermission: update.writePermission })
        : await agentDaemon.saveMcpApp(baseUrl, id, update);
      await client.cancelQueries({ queryKey: listKey, exact: true });
      client.setQueryData<McpApp[]>(listKey, apps => apps && (apps.some(app => app.id === saved.id)
        ? apps.map(app => app.id === saved.id ? saved : app) : [...apps, saved]));
      client.setQueryData([...listKey, saved.id], saved);
      setId(saved.id);
      setEditing(false);
    } catch (error) {
      setError(error instanceof DaemonError ? error.message : "Could not save the app.");
    } finally {
      setPending(undefined);
    }
  }

  async function refresh(connection: string) {
    if (pending || id === undefined) return;
    setPending("refresh");
    setError("");
    try {
      const loaded = await agentDaemon.refreshMcpConnection(baseUrl, id, connection);
      await client.cancelQueries({ queryKey: listKey });
      client.setQueryData<McpApp[]>(listKey, apps => apps?.map(app => app.id === id ? loaded : app));
      client.setQueryData([...listKey, id], loaded);
    } catch (error) {
      setError(error instanceof DaemonError ? error.message : "Could not refresh this connection.");
    } finally {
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
      setError(error instanceof DaemonError ? error.message : "Could not remove this connection.");
    } finally {
      setPending(undefined);
    }
  }

  function removalDialog(target: Pick<McpApp, "id" | "account">, connection?: string) {
    const label = target.account || app?.name;
    const verb = connection ? "Disconnect" : "Remove";
    return <AlertDialog open={removal === target.id} onOpenChange={open => {
      if (pending) return;
      setError("");
      setRemoval(open ? target.id : undefined);
    }}>
      <AlertDialogTrigger render={<Button variant="destructive" size="sm" disabled={detail.isFetching || !!pending} />}
        aria-label={`${verb} ${label}`}>{verb}</AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle className="wrap-anywhere">{verb} {label}?</AlertDialogTitle>
          <AlertDialogDescription>This removes the connection and its saved credential for all Bots on this Agent Daemon.</AlertDialogDescription>
        </AlertDialogHeader>
        {error && <McpError message={error} />}
        <AlertDialogFooter>
          <AlertDialogCancel disabled={!!pending}>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" disabled={!!pending} onClick={() => void remove(connection)}>
            {pending === "remove" && <Spinner data-icon="inline-start" />} {verb}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>;
  }

  return <Dialog open onOpenChange={open => { if (!open && !pending) close(); }}>
    <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-xl" showCloseButton={!pending}>
      <DialogHeader className="pr-7">
        <DialogTitle className="wrap-anywhere">{id === undefined ? "Add Custom MCP" : editing ? `Edit ${app?.name ?? "app"}` : app?.name ?? "App details"}</DialogTitle>
      </DialogHeader>
      {editing ? <McpAppForm app={app} saving={pending === "save"} error={error} save={update => void save(update)} cancel={() => {
        setError("");
        if (id === undefined) close();
        else setEditing(false);
      }} /> : <>
        {detail.isFetching && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
          <Spinner /> {app?.official ? "Loading app details…" : "Checking connection and loading tools…"}
        </p>}
        {detail.isError && <McpError message="Could not load app details from the Agent Daemon." />}
        {app && <McpAppDetails app={app} openSource={async () => {
          if (!app.official) return;
          setError("");
          try {
            await getShell().browser.open(app.official.documentationUrl);
          } catch {
            setError("Could not open the official MCP documentation.");
          }
        }} />}
        {app?.official && <section aria-labelledby="mcp-connections" className="flex flex-col gap-2">
          <h3 id="mcp-connections" className="font-medium">Connections</h3>
          {app.connections?.length ? <ul role="list" className="divide-y divide-border rounded-xl border">
            {app.connections.map(connection => <li key={connection.id} className="flex min-w-0 flex-col gap-3 p-3">
              <div className="flex flex-wrap items-center gap-2">
                <h4 className="font-medium wrap-anywhere">{connection.account}</h4>
                <McpStatus app={connection} />
              </div>
              <div className="flex flex-wrap gap-2" aria-label={`Manage ${connection.account}`} role="group">
                {!app.official?.setupReason && <>
                  <Button variant="outline" size="sm" disabled={detail.isFetching || !!pending} onClick={() => void refresh(connection.id)}>
                    <RefreshCwIcon data-icon="inline-start" /> Refresh
                  </Button>
                  <Button variant="outline" size="sm" disabled={detail.isFetching || !!pending || awaitingOAuth} onClick={() => void authorize(connection.id)}>Reconnect</Button>
                </>}
                {removalDialog(connection, connection.id)}
              </div>
              <McpTools tools={connection.tools} />
            </li>)}
          </ul> : <Empty className="p-3">
            <EmptyHeader><EmptyDescription>No connections yet.</EmptyDescription></EmptyHeader>
          </Empty>}
        </section>}
        {pending === "refresh" && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
          <Spinner /> Refreshing connection…
        </p>}
        {awaitingOAuth && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
          <Spinner /> Complete authorization in your browser.
        </p>}
        {!removal && (error || oauth.data?.status === "failed" || oauth.isError) && <McpError message={error || (oauth.data?.status === "failed" ? oauth.data.message
          : oauth.error instanceof DaemonError ? oauth.error.message : "Could not check authorization status. Refresh the connection.")} />}
        <DialogFooter>
          {app && !app.official && <Button variant="outline" size="sm" disabled={detail.isFetching || !!pending} onClick={() => void detail.refetch()}>
            <RefreshCwIcon data-icon="inline-start" /> Refresh connection
          </Button>}
          {app && <>
            <Button variant={app.official ? "outline" : "default"} size="sm" disabled={detail.isFetching || !!pending} onClick={() => setEditing(true)}>{app.official ? "Edit permissions" : "Edit"}</Button>
            {app.official && !app.official.setupReason && <Button size="sm" disabled={detail.isFetching || !!pending || awaitingOAuth} onClick={() => void authorize()}>
              {pending === "oauth" ? <Spinner data-icon="inline-start" /> : <PlusIcon data-icon="inline-start" />} Add connection
            </Button>}
            {!app.official && removalDialog(app)}
          </>}
        </DialogFooter>
      </>}
    </DialogContent>
  </Dialog>;
}

function McpStatus({ app }: { app: Pick<McpApp, "status" | "official"> }) {
  const label = app.official?.setupReason && app.status === "not_connected" ? "Authorization unavailable" : statusLabels[app.status];
  return <Badge variant={app.status === "connected" ? "secondary" : "outline"}>{label}</Badge>;
}

function McpError({ message }: { message: string }) {
  return <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>{message}</AlertDescription></Alert>;
}

function McpAppDetails({ app, openSource }: { app: McpApp; openSource: () => Promise<void> }) {
  const authorizationNotice = app.official?.setupReason ?? (app.official?.stagingValidation
    ? "Linear authorization is enabled for staging validation. Production support is pending verification."
    : undefined);
  return <div className="flex min-w-0 flex-col gap-4">
    {app.description && <p className="wrap-anywhere">{app.description}</p>}
    {app.official && <a href={app.official.documentationUrl} className="self-start underline underline-offset-4"
      onAuxClick={event => event.preventDefault()} onClick={event => { event.preventDefault(); void openSource(); }}>Official MCP documentation</a>}
    <dl className="grid grid-cols-[max-content_minmax(0,1fr)] items-start gap-x-4 gap-y-2">
      <dt className="text-muted-foreground">Status</dt><dd><McpStatus app={app} /></dd>
      <dt className="text-muted-foreground">Endpoint</dt><dd className="wrap-anywhere">{app.endpoint}</dd>
      {!app.official && <><dt className="text-muted-foreground">Account</dt><dd className="wrap-anywhere">{app.account ?? "None specified"}</dd></>}
      <dt className="text-muted-foreground">Authentication</dt><dd>{app.authentication === "oauth" ? "OAuth" : app.authentication === "none" ? "None" : app.hasCredential ? "Bearer token saved" : "Bearer token missing"}</dd>
    </dl>
    {authorizationNotice && <Alert><CircleAlertIcon /><AlertDescription>{authorizationNotice}</AlertDescription></Alert>}
    {!app.official && app.status === "authorization_required" && <Alert><CircleAlertIcon /><AlertDescription>
      Edit this connection to supply a bearer token for this endpoint and account.
    </AlertDescription></Alert>}
    <section aria-labelledby="mcp-tools-and-permissions" className="flex flex-col gap-3">
      <h3 id="mcp-tools-and-permissions" className="font-medium">{app.official ? "Tool permissions" : "Tools and permissions"}</h3>
      {permissionGroups.map(group => {
        const tools = app.tools.filter(tool => tool.readOnly === group.readOnly);
        return <div key={group.field} className="flex flex-col gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <h4 className="font-medium">{group.label}</h4>
            <Badge variant="secondary">{permissionLabels[app[group.field]]}</Badge>
          </div>
          {!app.official && <McpTools tools={tools} />}
        </div>;
      })}
    </section>
  </div>;
}

function McpTools({ tools }: { tools: McpApp["tools"] }) {
  return tools.length ? <ul role="list" className="divide-y divide-border rounded-xl border">
    {tools.map(tool => <li key={tool.name} className="flex flex-col gap-1 px-3 py-2 wrap-anywhere">
      <span className="font-medium">{tool.name}</span>
      {tool.description && <p className="text-muted-foreground">{tool.description}</p>}
    </li>)}
  </ul> : <Empty className="p-2">
    <EmptyHeader><EmptyDescription>No tools discovered.</EmptyDescription></EmptyHeader>
  </Empty>;
}

function McpAppForm({ app, saving, error, save, cancel }: {
  app: McpApp | undefined;
  saving: boolean;
  error: string;
  save: (app: McpAppUpdate) => void;
  cancel: () => void;
}) {
  const [draft, setDraft] = useState<McpAppDraft>(() => ({
    name: app?.name ?? "", description: app?.description ?? "", endpoint: app?.endpoint ?? "", account: app?.account ?? "",
    authentication: app?.authentication === "bearer" ? "bearer" : "none", credential: "",
    readPermission: app?.readPermission ?? "automatic_review", writePermission: app?.writePermission ?? "automatic_review",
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
        <FieldLabel htmlFor="mcp-name">Name</FieldLabel>
        <Input id="mcp-name" required disabled={saving} value={draft.name} onChange={event => setDraft({ ...draft, name: event.target.value })} />
      </Field>
      <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-description">Description</FieldLabel>
        <Textarea id="mcp-description" rows={2} disabled={saving} value={draft.description}
          onChange={event => setDraft({ ...draft, description: event.target.value })} />
      </Field>
      <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-endpoint">MCP endpoint</FieldLabel>
        <Input id="mcp-endpoint" type="url" required disabled={saving} value={draft.endpoint} aria-describedby="mcp-endpoint-help"
          onChange={event => setDraft(changeMcpConnection(draft, { endpoint: event.target.value }))} />
        <FieldDescription id="mcp-endpoint-help">Use an HTTP or HTTPS endpoint reachable from the Agent Daemon.</FieldDescription>
      </Field>
      <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-account">Account or workspace</FieldLabel>
        <Input id="mcp-account" disabled={saving} value={draft.account} aria-describedby="mcp-account-help"
          onChange={event => setDraft(changeMcpConnection(draft, { account: event.target.value }))} />
        <FieldDescription id="mcp-account-help">Optional. Use a name you can refer to in Chat.</FieldDescription>
      </Field>
      <Field data-disabled={saving}>
        <FieldLabel id="mcp-authentication">Authentication</FieldLabel>
        <ToggleGroup aria-labelledby="mcp-authentication" size="sm" variant="outline" spacing={0}
          disabled={saving} value={[draft.authentication]} onValueChange={([authentication]) => {
            if (authentication === "none" || authentication === "bearer") setDraft(changeMcpConnection(draft, { authentication }));
          }}>
          <ToggleGroupItem value="none">None</ToggleGroupItem>
          <ToggleGroupItem value="bearer">Bearer token</ToggleGroupItem>
        </ToggleGroup>
      </Field>
      {draft.authentication === "bearer" && <Field data-disabled={saving}>
        <FieldLabel htmlFor="mcp-credential">{canKeepCredential ? "Replacement bearer token" : "Bearer token"}</FieldLabel>
        <Input id="mcp-credential" type="password" autoComplete="new-password" disabled={saving} value={draft.credential}
          aria-describedby="mcp-credential-help" onChange={event => setDraft({ ...draft, credential: event.target.value })} />
        <FieldDescription id="mcp-credential-help">{canKeepCredential ? "Leave blank to keep the saved token for this endpoint and account."
          : "Enter a token for this endpoint and account to connect. You can also save and add a token later."}</FieldDescription>
      </Field>}
      </>}
      <FieldSet>
        <FieldLegend>Tool permissions</FieldLegend>
        {permissionGroups.map(group => <Field key={group.field} data-disabled={saving}>
          <FieldLabel id={group.field}>{group.label}</FieldLabel>
          <ToggleGroup aria-labelledby={group.field} className="flex-wrap" size="sm" variant="outline" disabled={saving}
            value={[draft[group.field]]} onValueChange={([selected]) => {
              const permission = permissionModes.find(mode => mode === selected);
              if (permission) setDraft({ ...draft, [group.field]: permission });
            }}>
            {permissionModes.map(mode => <ToggleGroupItem key={mode} value={mode}>{permissionLabels[mode]}</ToggleGroupItem>)}
          </ToggleGroup>
        </Field>)}
      </FieldSet>
      {error && <McpError message={error} />}
      <DialogFooter>
        <Button type="button" variant="outline" disabled={saving} onClick={cancel}>Cancel</Button>
        <Button type="submit" disabled={!canSave}>{saving && <Spinner data-icon="inline-start" />} {app ? "Save changes" : "Add app"}</Button>
      </DialogFooter>
    </FieldGroup>
  </form>;
}
