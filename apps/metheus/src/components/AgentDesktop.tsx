import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { BotIcon, CircleAlertIcon, ClockIcon, EllipsisIcon, MessageSquareIcon, PencilIcon, PlusIcon, RefreshCwIcon, SettingsIcon, Trash2Icon } from "@/components/icons";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { AlertDialog, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { Field, FieldContent, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Sidebar, SidebarContent, SidebarFooter, SidebarGroup, SidebarGroupContent, SidebarGroupLabel, SidebarHeader, SidebarInset, SidebarMenu, SidebarMenuButton, SidebarMenuItem, SidebarProvider, SidebarTrigger, useSidebar } from "@/components/ui/sidebar";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { agentDaemon, followMessageHistory, type AgentBot, type BotUpdate, type CredentialRecovery } from "../lib/agentDaemon.ts";
import { conversationFeed, receiveCredentialRequest, receiveSharedMessage, type ConversationFeed } from "../lib/conversationSession.ts";
import { syncConversations } from "../lib/conversationSync.ts";
import type { CredentialRequest } from "../lib/credentialRequests.ts";
import { useLocalDaemon, type LocalDaemonController } from "../lib/localDaemon.ts";
import { getShell, type LocalAgentDaemon } from "../lib/shell.ts";
import { AddService } from "./AddService.tsx";
import { AgentConversationView } from "./AgentConversation.tsx";
import { ScheduledTasks, scheduledTasksKey } from "./ScheduledTasks.tsx";
import { SettingsDialog, useSettingsDialog } from "./settings/Settings.tsx";

export function AgentDesktop({ daemon, paired, baseUrl }: {
  daemon: LocalAgentDaemon;
  paired: boolean;
  baseUrl: string;
}) {
  const local = useLocalDaemon(daemon, paired);
  return paired && (!daemon.paired || local.attached)
    ? <AgentWorkspace key={baseUrl} baseUrl={baseUrl} local={local} />
    : <AddService local={local} />;
}

type BotAction = { kind: "create" } | { kind: "edit" | "delete"; bot: AgentBot };

function AgentWorkspace({ baseUrl, local }: { baseUrl: string; local: LocalDaemonController }) {
  const queryClient = useQueryClient();
  const bots = useQuery({ queryKey: ["agent-bots", baseUrl], queryFn: ({ signal }) => agentDaemon.bots(signal) });
  const selectedKey = `metheus.agent-bot:${baseUrl}`;
  const [selected, setSelected] = useState(() => {
    try { return localStorage.getItem(selectedKey) ?? ""; } catch { return ""; }
  });
  const [target, setTarget] = useState<{ bot: string; messageId: string }>();
  const settings = useSettingsDialog();
  const settingsButton = useRef<HTMLButtonElement>(null);
  const sidebarButton = useRef<HTMLButtonElement>(null);
  const [tasksOpen, setTasksOpen] = useState(false);
  const tasksButton = useRef<HTMLButtonElement>(null);
  const refreshTasks = useCallback((botId: string) => {
    void queryClient.invalidateQueries({ queryKey: scheduledTasksKey(baseUrl, botId) });
  }, [baseUrl, queryClient]);
  const [action, setAction] = useState<BotAction>();
  const feeds = useRef(new Map<string, ConversationFeed>());
  const [credentialRequests, setCredentialRequests] = useState<ReadonlyMap<string, CredentialRequest>>(() => new Map());
  const [credentialFailures, setCredentialFailures] = useState<CredentialRecovery[]>([]);
  const credentialFailure = credentialFailures[0];
  const bot = bots.data?.find(candidate => candidate.id === selected) ?? bots.data?.[0];
  const feed = bot && conversationFeed(feeds.current, bot.id);

  useEffect(() => {
    const controller = new AbortController();
    void syncConversations(
      (cursor, signal, receive) => followMessageHistory(baseUrl, cursor, signal, receive),
      controller.signal,
      {
        receive: ({ data }) => receiveSharedMessage(feeds.current, data),
        notify: notification => {
          void getShell().notifications.show(notification).catch(() => {
            console.warn("Could not show a Device Notification.");
          });
        },
        recoveries: {
          loadPending: signal => agentDaemon.pendingCredentialRecoveries(baseUrl, signal),
          attention: pending => {
            setCredentialFailures(pending);
            const key = ["agent-bots", baseUrl];
            const known = queryClient.getQueryData<AgentBot[]>(key);
            if (pending.some(entry => !known?.some(bot => bot.id === entry.bot))) {
              void queryClient.invalidateQueries({ queryKey: key });
            }
          },
        },
        credentials: {
          loadPending: signal => agentDaemon.pendingCredentialRequests(baseUrl, signal),
          receive: request => {
            const pending = receiveCredentialRequest(feeds.current, request);
            const key = ["agent-bots", baseUrl];
            if (pending && !queryClient.getQueryData<AgentBot[]>(key)?.some(bot => bot.id === request.bot)) {
              void queryClient.invalidateQueries({ queryKey: key });
            }
            return pending;
          },
          attention: setCredentialRequests,
        },
      },
    );
    return () => controller.abort();
  }, [baseUrl, queryClient]);

  const select = useCallback((id: string, messageId?: string) => {
    setTarget(messageId ? { bot: id, messageId } : undefined);
    setSelected(id);
    try { localStorage.setItem(selectedKey, id); } catch { /* Selection is still available this session. */ }
  }, [selectedKey]);

  useEffect(() => getShell().notifications.onOpen(({ bot, requestId, toolId }) => {
    if (requestId || toolId) {
      select(bot, requestId ? `credential-request-${requestId}` : `tool-${toolId}`);
      void queryClient.invalidateQueries({ queryKey: ["agent-bots", baseUrl] });
    }
  }), [baseUrl, queryClient, select]);

  const forget = useCallback((id: string) => {
    feeds.current.delete(id);
    queryClient.setQueryData<AgentBot[]>(["agent-bots", baseUrl], current => current?.filter(bot => bot.id !== id));
    void queryClient.invalidateQueries({ queryKey: ["agent-bots", baseUrl] });
  }, [baseUrl, queryClient]);

  const create = () => setAction({ kind: "create" });

  return <SidebarProvider className="h-dvh overflow-hidden">
    <AgentBotNav bots={bots.data ?? []} selected={bot?.id} select={select} baseUrl={baseUrl}
      credentialRequests={credentialRequests}
      settingsButton={settingsButton} settingsOpen={settings.open} showSettings={settings.show} create={create} />
    <SidebarInset className="min-w-0 overflow-hidden">
      <header className="flex min-h-16 shrink-0 items-center gap-3 border-b px-4 sm:px-6">
        <SidebarTrigger ref={sidebarButton} />
        {bot ? <>
          <h1 className="min-w-0 flex-1 truncate text-base font-semibold" title={bot.name}>{bot.name}</h1>
          <Button ref={tasksButton} variant="ghost" size="icon" aria-label="Scheduled Tasks" title="Scheduled Tasks"
            aria-expanded={tasksOpen} aria-controls={tasksOpen ? "scheduled-tasks" : undefined}
            onClick={() => setTasksOpen(open => !open)}><ClockIcon /></Button>
          <DropdownMenu>
            <DropdownMenuTrigger render={<Button variant="ghost" size="icon" aria-label="Bot actions" title="Bot actions" />}>
              <EllipsisIcon />
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuGroup>
                <DropdownMenuItem onClick={() => setAction({ kind: "edit", bot })}><PencilIcon /> Edit Bot</DropdownMenuItem>
              </DropdownMenuGroup>
              <DropdownMenuSeparator />
              <DropdownMenuGroup>
                <DropdownMenuItem variant="destructive" onClick={() => setAction({ kind: "delete", bot })}><Trash2Icon /> Delete Bot</DropdownMenuItem>
              </DropdownMenuGroup>
            </DropdownMenuContent>
          </DropdownMenu>
        </> : <h1 className="text-base font-semibold">Bots</h1>}
      </header>
      {credentialFailure && <Alert className="mx-4 mt-4 w-auto sm:mx-6" role="status">
        <CircleAlertIcon />
        <AlertTitle>{credentialFailure.botName} needs credential recovery</AlertTitle>
        <AlertDescription>
          <Button type="button" variant="outline" size="sm" onClick={() => {
            select(credentialFailure.bot, `tool-${credentialFailure.toolId}`);
            setCredentialFailures(current => current.filter(entry => entry.toolId !== credentialFailure.toolId));
          }}>View Conversation activity</Button>
        </AlertDescription>
      </Alert>}
      <div className="flex min-h-0 flex-1">
        <div className="min-w-0 flex-1">
        {bot && feed ? <AgentConversationView key={bot.id} bot={bot} feed={feed} onMissing={forget} onScheduledTasksChanged={refreshTasks}
          target={target?.bot === bot.id ? target : undefined} /> :
          <div className="grid h-full place-items-center overflow-auto p-4">
            {bots.isPending ? <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> Loading Bots…</p> :
              <Empty>
                <EmptyHeader>
                  <EmptyMedia variant="icon">{bots.isError ? <CircleAlertIcon /> : <BotIcon />}</EmptyMedia>
                  <EmptyTitle>{bots.isError ? "Could not load Bots" : "Create your first Bot"}</EmptyTitle>
                  <EmptyDescription>{bots.isError ? "Check the connection to the Agent Daemon." : "Each Bot has an ongoing job and its own Conversation."}</EmptyDescription>
                </EmptyHeader>
                <EmptyContent>{bots.isError ? <Button variant="outline" onClick={() => void bots.refetch()} disabled={bots.isFetching}>
                  {bots.isFetching ? <Spinner data-icon="inline-start" /> : <RefreshCwIcon data-icon="inline-start" />} Try again
                </Button> : <Button onClick={create}><PlusIcon data-icon="inline-start" /> New Bot</Button>}</EmptyContent>
              </Empty>}
          </div>}
        </div>
        {bot && tasksOpen && <ScheduledTasks key={bot.id} baseUrl={baseUrl} botId={bot.id} close={() => {
          setTasksOpen(false);
          tasksButton.current?.focus();
        }} />}
      </div>
    </SidebarInset>
    <SettingsDialog baseUrl={baseUrl} local={local} settings={settings} returnFocus={() =>
      settingsButton.current?.getClientRects().length ? settingsButton.current : sidebarButton.current
    } />
    {action && <BotDialog action={action} close={() => setAction(undefined)} submit={async (name, update) => {
      if (action.kind === "delete") {
        await agentDaemon.remove(action.bot.id);
        forget(action.bot.id);
      } else {
        const changed = action.kind === "create" ? await agentDaemon.create(name) : await agentDaemon.updateBot(action.bot.id, update);
        await queryClient.cancelQueries({ queryKey: ["agent-bots", baseUrl] });
        queryClient.setQueryData<AgentBot[]>(["agent-bots", baseUrl], current => action.kind === "create"
          ? [...(current ?? []), changed]
          : current?.map(candidate => candidate.id === changed.id ? changed : candidate));
        if (action.kind === "create") select(changed.id);
        void queryClient.invalidateQueries({ queryKey: ["agent-bots", baseUrl] });
      }
      setAction(undefined);
    }} />}
  </SidebarProvider>;
}

function AgentBotNav({ bots, selected, select, create, settingsButton, settingsOpen, showSettings, baseUrl, credentialRequests }: {
  bots: AgentBot[]; selected: string | undefined; select: (id: string, messageId?: string) => void; create: () => void;
  credentialRequests: ReadonlyMap<string, CredentialRequest>;
  settingsButton: RefObject<HTMLButtonElement | null>; settingsOpen: boolean; showSettings: () => void; baseUrl: string;
}) {
  const { setOpenMobile } = useSidebar();
  function navigate(action: () => void) {
    setOpenMobile(false);
    action();
  }
  const host = new URL(baseUrl).host;
  return <Sidebar collapsible="icon">
    <SidebarHeader>
      <div className="flex min-w-0 items-center gap-2 p-2 group-data-[collapsible=icon]:p-0">
        <div className="grid size-8 shrink-0 place-items-center rounded-xl bg-primary text-primary-foreground">
          <BotIcon className="size-4" aria-hidden="true" />
        </div>
        <div className="min-w-0 group-data-[collapsible=icon]:hidden">
          <p className="truncate text-sm font-semibold">Metheus</p>
          <p className="truncate text-xs text-muted-foreground" title={host}>{host}</p>
        </div>
      </div>
      <SidebarMenu>
        <SidebarMenuItem><SidebarMenuButton tooltip="New Bot" aria-label="New Bot"
          onClick={() => navigate(create)} render={<Button variant="outline" className="justify-start" />}>
          <PlusIcon /><span>New Bot</span>
        </SidebarMenuButton></SidebarMenuItem>
      </SidebarMenu>
    </SidebarHeader>
    <SidebarContent>
      <SidebarGroup>
        <SidebarGroupLabel>Bots</SidebarGroupLabel>
        <SidebarGroupContent>
          <nav aria-label="Bots">
            <SidebarMenu>{bots.map(bot => {
              const request = credentialRequests.get(bot.id);
              const label = request ? `${bot.name} · Credential requested` : bot.name;
              return <SidebarMenuItem key={bot.id}>
                <SidebarMenuButton render={<button type="button" />} isActive={bot.id === selected} aria-current={bot.id === selected ? "page" : undefined}
                  aria-label={label} title={request ? label : undefined} tooltip={label}
                  onClick={() => navigate(() => select(bot.id, request && `credential-request-${request.id}`))}>
                  {request ? <CircleAlertIcon /> : <MessageSquareIcon />}<span>{bot.name}</span>
                </SidebarMenuButton>
              </SidebarMenuItem>;
            })}</SidebarMenu>
          </nav>
        </SidebarGroupContent>
      </SidebarGroup>
    </SidebarContent>
    <SidebarFooter>
      <SidebarMenu><SidebarMenuItem>
        <SidebarMenuButton ref={settingsButton} type="button" isActive={settingsOpen} aria-haspopup="dialog" aria-expanded={settingsOpen}
          aria-label="Settings" tooltip="Settings" onClick={() => navigate(showSettings)}>
          <SettingsIcon /><span>Settings</span>
        </SidebarMenuButton>
      </SidebarMenuItem></SidebarMenu>
    </SidebarFooter>
  </Sidebar>;
}

function BotDialog({ action, close, submit }: { action: BotAction; close: () => void; submit: (name: string, update: BotUpdate) => Promise<void> }) {
  const [name, setName] = useState(action.kind === "create" ? "" : action.bot.name);
  const originalAllowance = action.kind === "create" ? true : (action.bot.allowAutonomousTaskCreation ?? true);
  const [allowAutonomousTaskCreation, setAllowAutonomousTaskCreation] = useState(originalAllowance);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const cancelRef = useRef<HTMLButtonElement>(null);
  const deleting = action.kind === "delete";

  async function save() {
    if (busy || (!deleting && !name.trim())) return;
    setBusy(true);
    setError("");
    const trimmed = name.trim();
    const update: BotUpdate = {};
    if (action.kind === "edit" && trimmed !== action.bot.name) update.name = trimmed;
    if (allowAutonomousTaskCreation !== originalAllowance) update.allowAutonomousTaskCreation = allowAutonomousTaskCreation;
    try { await submit(trimmed, update); }
    catch (cause) { setError(cause instanceof Error ? cause.message : "The Agent Daemon request failed."); }
    finally { setBusy(false); }
  }

  const closeOnDismiss = (open: boolean) => { if (!open && !busy) close(); };
  const notice = error && <Alert variant="destructive"><CircleAlertIcon /><AlertDescription>{error}</AlertDescription></Alert>;
  if (deleting) return <AlertDialog open onOpenChange={closeOnDismiss}>
    <AlertDialogContent initialFocus={cancelRef}>
      <AlertDialogHeader>
        <AlertDialogTitle>Delete {action.bot.name}?</AlertDialogTitle>
        <AlertDialogDescription>The daemon will permanently delete this Bot and its Conversation.</AlertDialogDescription>
      </AlertDialogHeader>
      {notice}
      <AlertDialogFooter>
        <Button ref={cancelRef} variant="outline" onClick={close} disabled={busy}>Cancel</Button>
        <Button variant="destructive" disabled={busy} onClick={() => void save()}>
          {busy ? <Spinner data-icon="inline-start" /> : <Trash2Icon data-icon="inline-start" />} Delete Bot permanently
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>;

  return <Dialog open onOpenChange={closeOnDismiss}>
    <DialogContent showCloseButton={!busy}>
      <DialogHeader>
        <DialogTitle>{action.kind === "create" ? "New Bot" : "Edit Bot"}</DialogTitle>
        {action.kind === "create" && <DialogDescription>Choose a name for your assistant.</DialogDescription>}
      </DialogHeader>
      <form className="flex flex-col gap-4" onSubmit={event => { event.preventDefault(); void save(); }}>
        {notice}
        <FieldGroup>
          <Field data-disabled={busy}>
            <FieldLabel htmlFor="bot-name">Bot name</FieldLabel>
            <Input id="bot-name" value={name} onChange={event => setName(event.target.value)} required disabled={busy} />
          </Field>
          {action.kind === "edit" && <Field orientation="horizontal" data-disabled={busy}>
            <FieldContent>
              <FieldLabel htmlFor="bot-autonomous-tasks">Allow autonomous task creation</FieldLabel>
              <FieldDescription id="bot-autonomous-tasks-description">Let this Bot create read-only Scheduled Tasks from its saved duties. Existing tasks follow their own switches.</FieldDescription>
            </FieldContent>
            <Switch id="bot-autonomous-tasks" aria-describedby="bot-autonomous-tasks-description"
              checked={allowAutonomousTaskCreation} onCheckedChange={setAllowAutonomousTaskCreation} disabled={busy}
              nativeButton render={<button type="button" />} />
          </Field>}
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" onClick={close} disabled={busy}>Cancel</Button>
          <Button type="submit" disabled={busy || !name.trim()}>
            {busy && <Spinner data-icon="inline-start" />}{action.kind === "create" ? "Create Bot" : "Save changes"}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
