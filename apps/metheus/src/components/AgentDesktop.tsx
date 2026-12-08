import { useCallback, useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode, type RefObject } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { BotIcon, CircleAlertIcon, ClockIcon, EllipsisIcon, MessageSquareIcon, PencilIcon, PlusIcon, SettingsIcon, Trash2Icon } from "@/components/icons";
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
import { agentDaemon, followConversationSync, subscribeProviderUnconfigured, type AgentBot, type AgentSettings, type BotUpdate, type CredentialRecovery, type DeviceNotification } from "../lib/agentDaemon.ts";
import {
  consumeNotificationTarget, openSettings, restoreSelectedBot, selectBot, setBotAction, setTasksOpen, useAppUi, useNotificationTarget,
  useProviderStepSkipped, type BotAction,
} from "../lib/appUiStore.ts";
import { conversationFeed, receiveCredentialRequest, type ConversationFeed } from "../lib/conversationSession.ts";
import { syncConversations } from "../lib/conversationSync.ts";
import type { CredentialRequest } from "../lib/credentialRequests.ts";
import {
  clearProtocolMismatch, probeDaemonProtocol, ProtocolMismatch, protocolMismatch, subscribeProtocolMismatch,
} from "../lib/daemonProtocol.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { composeDeviceNotification } from "../lib/deviceNotifications.ts";
import { commands, type ConnectionGeneration, type ConnectionScope, type LocalDaemonInfo } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { desktopTimelineCache } from "../lib/indexedTimelineCache.ts";
import { useLocalDaemon, type LocalDaemonController } from "../lib/localDaemon.ts";
import { disconnectService, isCurrentConnection, retryDisableLocalLoginStartup } from "../lib/pairing.ts";
import { problemField, problemFromError, shellNotice, type ShellNotice } from "../lib/problems.ts";
import { agentSettingsKey, useAgentSettings } from "../lib/providerSettings.ts";
import { AddService } from "./AddService.tsx";
import { AgentConversationView } from "./AgentConversation.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { ProviderOnboarding } from "./ProviderOnboarding.tsx";
import { ProviderSetupAction, ProviderSetupAlert } from "./ProviderSetupAction.tsx";
import { ProtocolUpgrade } from "./ProtocolUpgrade.tsx";
import { ScheduledTasks, scheduledTasksKey } from "./ScheduledTasks.tsx";
import { SettingsDialog, useSettingsDialog } from "./settings/Settings.tsx";

function resolveDesktopPhase(paired: boolean, connectionReady: boolean, settings: AgentSettings | undefined,
  settingsFailed: boolean, providerStepSkipped: boolean, enteredWorkspace: boolean) {
  if (!paired) return "pairing";
  if (!connectionReady) return "checking";
  if (enteredWorkspace || providerStepSkipped || settings?.active != null) return "workspace";
  if (settings) return "provider-setup";
  return settingsFailed ? "settings-error" : "settings-loading";
}

export function AgentDesktop({ daemon, paired, baseUrl, connectionGeneration = "0", cacheAvailable = true,
  pairingError, pairingPending = false, menuProblem, notificationOpenProblem }: {
  daemon: LocalDaemonInfo;
  paired: boolean;
  baseUrl: string;
  connectionGeneration?: ConnectionGeneration;
  cacheAvailable?: boolean;
  pairingError?: DisplayProblem | undefined;
  pairingPending?: boolean;
  menuProblem?: ShellNotice | undefined;
  notificationOpenProblem?: ShellNotice | undefined;
}) {
  const { locale } = useDisplayLanguage();
  const local = useLocalDaemon(daemon, paired, connectionGeneration);
  const scope = useMemo(() => ({ expectedOrigin: baseUrl, connectionGeneration }), [baseUrl, connectionGeneration]);
  // Keep Conversation drafts across a blocked reconnect to the same daemon.
  const feeds = useMemo(() => new Map<string, ConversationFeed>(), [scope, paired]);
  const getMismatch = () => protocolMismatch(baseUrl, connectionGeneration) ?? (paired ? undefined : protocolMismatch(daemon.baseUrl, connectionGeneration));
  const mismatch = useSyncExternalStore(subscribeProtocolMismatch, getMismatch, getMismatch);
  const localMismatch = mismatch?.baseUrl === daemon.baseUrl;
  const { check, checking } = local;
  const retryDelay = useRef(2000);
  const [toolsProblem, setToolsProblem] = useState<ShellNotice>();
  const compatibility = useQuery({
    queryKey: ["daemon-protocol", baseUrl],
    queryFn: ({ signal }) => probeDaemonProtocol(baseUrl, { signal, pairedScope: scope }),
    enabled: paired && !daemon.paired && !mismatch,
    retry: (attempt, error) => attempt === 0 && !(error instanceof ProtocolMismatch),
  });
  const connectionReady = paired && !mismatch && (daemon.paired ? local.attached : compatibility.data === true);
  const settings = useAgentSettings(scope, connectionReady);
  const queryClient = useQueryClient();
  useEffect(() => subscribeProviderUnconfigured(origin => {
    if (origin.expectedOrigin === baseUrl && origin.connectionGeneration === connectionGeneration) {
      void queryClient.invalidateQueries({ queryKey: agentSettingsKey(scope) });
    }
  }), [baseUrl, connectionGeneration, queryClient, scope]);
  const providerStepSkipped = useProviderStepSkipped(connectionGeneration);
  const [enteredGeneration, setEnteredGeneration] = useState<ConnectionGeneration>();
  const phase = resolveDesktopPhase(paired, connectionReady, settings.data, settings.isError,
    providerStepSkipped, enteredGeneration === connectionGeneration);
  useLayoutEffect(() => {
    if (phase === "workspace") setEnteredGeneration(connectionGeneration);
  }, [phase, connectionGeneration]);

  useEffect(() => {
    if (!paired || !cacheAvailable) return;
    const cleanup = () => { if (isCurrentConnection(scope)) void desktopTimelineCache.cleanup(baseUrl); };
    cleanup();
    const timer = setInterval(cleanup, 60 * 60 * 1000);
    return () => clearInterval(timer);
  }, [baseUrl, cacheAvailable, paired, scope]);

  useEffect(() => {
    let current = true;
    void resultOf(commands.setDesktopToolsEnabled(connectionReady, connectionGeneration)).then(
      () => { if (current) setToolsProblem(undefined); },
      error => { if (current) setToolsProblem(shellNotice(error)); },
    );
    return () => { current = false; };
  }, [connectionGeneration, connectionReady]);

  useEffect(() => {
    if (!mismatch || !localMismatch || mismatch.daemonVersion >= mismatch.appVersion) {
      retryDelay.current = 2000;
      return;
    }
    if (checking) return;
    const timer = setTimeout(() => {
      retryDelay.current = Math.min(retryDelay.current * 2, 30_000);
      void check(!paired, true);
    }, retryDelay.current);
    return () => clearTimeout(timer);
  }, [check, checking, localMismatch, mismatch, paired]);

  const shellProblems = <>
    {menuProblem && <ProblemDisplay problem={menuProblem} />}
    {toolsProblem && <ProblemDisplay problem={toolsProblem} />}
    {notificationOpenProblem && <ProblemDisplay problem={notificationOpenProblem} />}
  </>;
  const pairingProblem = pairingError && <PairingProblem problem={pairingError} />;
  if (mismatch) return <ProtocolUpgrade key={mismatch.baseUrl} mismatch={mismatch} local={localMismatch}
    actions={paired ? <DisconnectService scope={scope} /> : <Button variant="outline" disabled={checking}
      onClick={() => clearProtocolMismatch(mismatch)}>{translate(locale, "connection.chooseAnother")}</Button>}
    shellProblems={<>{pairingProblem}{shellProblems}</>}
    checking={localMismatch && checking} localError={localMismatch ? local.error : undefined} retry={async () => {
      if (localMismatch) {
        await check(!paired, true);
      } else {
        try {
          await probeDaemonProtocol(mismatch.baseUrl, { connectionGeneration });
          clearProtocolMismatch(mismatch);
        } catch (error) {
          if (!(error instanceof ProtocolMismatch)) throw error;
          return error.daemonVersion;
        }
      }
    }} />;

  if (phase === "checking") {
    return <main className="grid min-h-dvh place-items-center p-4">
      {(daemon.paired ? !checking : compatibility.isError && !compatibility.isFetching)
        ? <div className="flex flex-col items-center gap-3">
          {daemon.paired ? <ProblemDisplay problem={local.error ?? { code: "shell_daemon_unreachable" }}
            actions={{ retry: () => void check(false, true) }} /> :
            <ProblemDisplay problem={problemFromError(compatibility.error)} actions={{ retry: () => void compatibility.refetch() }} />}
          {pairingProblem}
          {shellProblems}
          <DisconnectService scope={scope} />
        </div>
        : <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> {translate(locale, "connection.checking")}</p>}
    </main>;
  }

  if (phase === "pairing") return <AddService local={local} baseUrl={baseUrl} connectionGeneration={connectionGeneration}
    pairingError={pairingError} pairingPending={pairingPending} shellProblems={shellProblems} />;
  if (phase === "workspace") return <AgentWorkspace scope={scope} cacheAvailable={cacheAvailable} local={local} feeds={feeds}
    unconfiguredSettings={settings.data !== undefined && settings.data.active === null ? settings.data : undefined}
    pairingProblem={pairingProblem} shellProblems={shellProblems} />;

  return <ProviderOnboarding phase={phase} scope={scope} local={daemon.paired} settings={settings} disconnect={<DisconnectService scope={scope} />}>
    {pairingProblem}
    {shellProblems}
  </ProviderOnboarding>;
}

function PairingProblem({ problem }: { problem: DisplayProblem }) {
  const [retryProblem, setRetryProblem] = useState<ShellNotice>();
  const [busy, setBusy] = useState(false);
  if (problem.code !== "shell_local_login_autostart_failed") return <ProblemDisplay problem={problem} />;

  async function retry() {
    setBusy(true);
    setRetryProblem(undefined);
    try { await retryDisableLocalLoginStartup(); }
    catch (error) { setRetryProblem(shellNotice(error, { code: "shell_local_login_autostart_failed" })); }
    finally { setBusy(false); }
  }

  return <ProblemDisplay problem={retryProblem ?? problem} actions={{ retry: () => void retry() }} busy={busy} />;
}

function DisconnectService({ scope }: { scope: ConnectionScope }) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ShellNotice>();
  const button = useRef<HTMLButtonElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);

  async function disconnect() {
    setBusy(true);
    setError(undefined);
    try { await disconnectService(scope); }
    catch (cause) {
      setError(shellNotice(cause));
      setBusy(false);
    }
  }

  return <>
    <Button ref={button} variant="outline" onClick={() => { setError(undefined); setOpen(true); }}>{translate(locale, "connection.disconnect")}</Button>
    <AlertDialog open={open} onOpenChange={next => { if (!busy) setOpen(next); }}>
      <AlertDialogContent initialFocus={cancel} finalFocus={button}>
        <AlertDialogHeader>
          <AlertDialogTitle>{translate(locale, "connection.disconnectTitle")}</AlertDialogTitle>
          <AlertDialogDescription>{translate(locale, "connection.disconnectHint")}</AlertDialogDescription>
        </AlertDialogHeader>
        {error && <ProblemDisplay problem={error} />}
        <AlertDialogFooter>
          <Button ref={cancel} variant="outline" disabled={busy} onClick={() => setOpen(false)}>{translate(locale, "conversation.cancel")}</Button>
          <Button variant="destructive" disabled={busy} onClick={() => void disconnect()}>
            {busy && <Spinner data-icon="inline-start" />} {translate(locale, "connection.disconnect")}
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  </>;
}

function AgentWorkspace({ scope, cacheAvailable, local, feeds, unconfiguredSettings, pairingProblem, shellProblems }: {
  scope: ConnectionScope;
  cacheAvailable: boolean;
  local: LocalDaemonController;
  feeds: Map<string, ConversationFeed>;
  unconfiguredSettings: AgentSettings | undefined;
  pairingProblem: ReactNode;
  shellProblems: ReactNode;
}) {
  const { locale } = useDisplayLanguage();
  const queryClient = useQueryClient();
  const { expectedOrigin: baseUrl } = scope;
  const bots = useQuery({
    queryKey: ["agent-bots", baseUrl],
    queryFn: async ({ signal }) => {
      const current = await agentDaemon.bots(signal, scope);
      if (cacheAvailable && !signal.aborted && isCurrentConnection(scope)) {
        void desktopTimelineCache.removeMissingBots(baseUrl, new Set(current.map(({ id }) => id)), () => isCurrentConnection(scope)).catch(error => {
          console.warn("Could not remove cached Conversations for missing Bots.", error);
        });
      }
      return current;
    },
  });
  const selected = useAppUi(state => state.selectedBots[baseUrl]);
  useLayoutEffect(() => restoreSelectedBot(baseUrl), [baseUrl]);
  const [target, setTarget] = useState<{ bot: string; messageId: string }>();
  const [missingBot, setMissingBot] = useState<DisplayProblem>();
  const [syncProblem, setSyncProblem] = useState<DisplayProblem>();
  const settings = useSettingsDialog();
  const settingsButton = useRef<HTMLButtonElement>(null);
  const sidebarButton = useRef<HTMLButtonElement>(null);
  const firstBotButton = useRef<HTMLButtonElement>(null);
  const settingsReturnFocus = () => settingsButton.current?.getClientRects().length ? settingsButton.current : sidebarButton.current;
  const tasksOpen = useAppUi(state => state.tasksOpen);
  const tasksButton = useRef<HTMLButtonElement>(null);
  const refreshTasks = useCallback((botId: string) => {
    void queryClient.invalidateQueries({ queryKey: scheduledTasksKey(baseUrl, botId) });
  }, [baseUrl, queryClient]);
  const action = useAppUi(state => state.botAction);
  const [credentialRequests, setCredentialRequests] = useState<ReadonlyMap<string, CredentialRequest>>(() => new Map());
  const [credentialFailures, setCredentialFailures] = useState<CredentialRecovery[]>([]);
  const credentialFailure = credentialFailures[0];
  const [notificationProblem, setNotificationProblem] = useState<ShellNotice>();
  const bot = bots.data?.find(candidate => candidate.id === selected) ?? bots.data?.[0];
  const botId = bot?.id;
  const feed = bot && conversationFeed(feeds, bot.id);
  const cache = useMemo(() => {
    if (!cacheAvailable || !botId || !feed) return;
    return desktopTimelineCache.forBot({ daemon: baseUrl, bot: botId }, () =>
      isCurrentConnection(scope) && feeds.get(botId) === feed);
  }, [baseUrl, botId, cacheAvailable, feed, feeds, scope]);

  const updateBotProfile = useCallback((profile: AgentBot) => {
    queryClient.setQueryData<AgentBot[]>(["agent-bots", baseUrl], current =>
      current?.map(bot => bot.id === profile.id ? profile : bot));
  }, [baseUrl, queryClient]);

  const showNotification = useEffectEvent((notification: DeviceNotification) => {
    if (!isCurrentConnection(scope)) return;
    const { title, body, target } = composeDeviceNotification(notification, locale);
    void resultOf(commands.showDeviceNotification(scope, title, body, target)).then(
      () => setNotificationProblem(undefined),
      error => setNotificationProblem(shellNotice(error, { code: "shell_notification_failed" })),
    );
  });
  useEffect(() => {
    const controller = new AbortController();
    void syncConversations(
      (signal, receive) => followConversationSync(scope, signal, receive),
      controller.signal,
      {
        notify: notification => showNotification(notification),
        onProblem: setSyncProblem,
        recoveries: {
          loadPending: signal => agentDaemon.pendingCredentialRecoveries(signal, scope),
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
          loadPending: signal => agentDaemon.pendingCredentialRequests(signal, scope),
          receive: request => {
            const pending = receiveCredentialRequest(feeds, request);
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
  }, [baseUrl, feeds, queryClient, scope]);

  const select = useCallback((id: string, messageId?: string) => {
    setMissingBot(undefined);
    setTarget(messageId ? { bot: id, messageId } : undefined);
    selectBot(baseUrl, id);
  }, [baseUrl]);

  const targetReached = useCallback((reached: { messageId: string }) => {
    setTarget(current => current === reached ? undefined : current);
    setCredentialFailures(current => current.filter(entry => `tool-${entry.toolId}` !== reached.messageId));
  }, []);

  const notificationTarget = useNotificationTarget(scope);
  useEffect(() => {
    if (!notificationTarget || !isCurrentConnection(scope) || !consumeNotificationTarget(notificationTarget)) return;
    const { bot, destination, requestId, toolId } = notificationTarget.target;
    if (destination === "scheduled_tasks") {
      select(bot);
      setTasksOpen(true);
      refreshTasks(bot);
    } else {
      select(bot, requestId ? `credential-request-${requestId}` : toolId ? `tool-${toolId}` : undefined);
      setTasksOpen(false);
    }
    void queryClient.invalidateQueries({ queryKey: ["agent-bots", baseUrl] });
  }, [baseUrl, notificationTarget, queryClient, refreshTasks, scope, select]);

  const forget = useCallback((id: string, problem?: DisplayProblem) => {
    setMissingBot(problem);
    feeds.delete(id);
    if (cacheAvailable && isCurrentConnection(scope)) {
      void desktopTimelineCache.remove(baseUrl, id).catch(error => {
        console.warn("Could not remove the Bot's cached Conversation.", error);
      });
    }
    queryClient.setQueryData<AgentBot[]>(["agent-bots", baseUrl], current => current?.filter(bot => bot.id !== id));
    void queryClient.invalidateQueries({ queryKey: ["agent-bots", baseUrl] });
  }, [baseUrl, cacheAvailable, feeds, queryClient, scope]);

  const create = () => { if (!unconfiguredSettings) setBotAction({ kind: "create" }); };

  return <SidebarProvider className="h-dvh overflow-hidden">
    <AgentBotNav bots={bots.data ?? []} selected={bot?.id} select={select} baseUrl={baseUrl}
      credentialRequests={credentialRequests} createDisabled={unconfiguredSettings !== undefined}
      settingsButton={settingsButton} settingsOpen={settings.open} showSettings={() => openSettings("general", settingsReturnFocus)} create={create} />
    <SidebarInset className="min-w-0 overflow-hidden">
      <header className="flex min-h-16 shrink-0 items-center gap-3 border-b px-4 sm:px-6">
        <SidebarTrigger ref={sidebarButton} label={translate(locale, "conversation.nav.toggleSidebar")} />
        {bot ? <>
          <h1 className="min-w-0 flex-1 truncate text-base font-semibold" title={bot.name}>{bot.name}</h1>
          <Button ref={tasksButton} variant="ghost" size="icon" aria-label={translate(locale, "scheduledTasks.title")} title={translate(locale, "scheduledTasks.title")}
            aria-expanded={tasksOpen} aria-controls={tasksOpen ? "scheduled-tasks" : undefined}
            onClick={() => setTasksOpen(!tasksOpen)}><ClockIcon /></Button>
          <DropdownMenu>
            <DropdownMenuTrigger render={<Button variant="ghost" size="icon" aria-label={translate(locale, "conversation.nav.actions")}
              title={translate(locale, "conversation.nav.actions")} />}>
              <EllipsisIcon />
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuGroup>
                <DropdownMenuItem onClick={() => setBotAction({ kind: "edit", bot })}><PencilIcon /> {translate(locale, "conversation.nav.editBot")}</DropdownMenuItem>
              </DropdownMenuGroup>
              <DropdownMenuSeparator />
              <DropdownMenuGroup>
                <DropdownMenuItem variant="destructive" onClick={() => setBotAction({ kind: "delete", bot })}><Trash2Icon /> {translate(locale, "conversation.nav.deleteBot")}</DropdownMenuItem>
              </DropdownMenuGroup>
            </DropdownMenuContent>
          </DropdownMenu>
        </> : <h1 className="text-base font-semibold">{translate(locale, "conversation.nav.title")}</h1>}
      </header>
      {credentialFailure && <Alert className="mx-4 mt-4 w-auto sm:mx-6" role="status">
        <CircleAlertIcon />
        <AlertTitle>{translate(locale, "conversation.activity.credentialRecovery", { bot: credentialFailure.botName })}</AlertTitle>
        <AlertDescription>
          <Button type="button" variant="outline" size="sm" onClick={() => {
            select(credentialFailure.bot, `tool-${credentialFailure.toolId}`);
          }}>{translate(locale, "conversation.activity.view")}</Button>
        </AlertDescription>
      </Alert>}
      {pairingProblem}
      {shellProblems}
      {notificationProblem && <ProblemDisplay problem={notificationProblem} />}
      {missingBot && <ProblemDisplay problem={missingBot} />}
      {syncProblem && <ProblemDisplay problem={syncProblem} />}
      <div className="flex min-h-0 flex-1">
        <div className="min-w-0 flex-1">
        {bot && feed ? <AgentConversationView key={bot.id} bot={bot} baseUrl={baseUrl} scope={scope} feed={feed} cache={cache}
          unconfiguredSettings={unconfiguredSettings} onMissing={forget} onScheduledTasksChanged={refreshTasks}
          onBotChanged={updateBotProfile} target={target?.bot === bot.id ? target : undefined} onTargetReached={targetReached} /> :
          <div className="grid h-full place-items-center overflow-auto p-4">
            {bots.isPending ? <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> {translate(locale, "conversation.nav.loadingBots")}</p>
              : bots.isError ? <ProblemDisplay problem={problemFromError(bots.error)} actions={{ retry: () => void bots.refetch() }} busy={bots.isFetching} />
              : <Empty>
                <EmptyHeader>
                  <EmptyMedia variant="icon"><BotIcon /></EmptyMedia>
                  <EmptyTitle>{translate(locale, "conversation.nav.firstBot")}</EmptyTitle>
                  <EmptyDescription>{translate(locale, unconfiguredSettings ? "providerGuard.createBot" : "conversation.nav.firstBotHint")}</EmptyDescription>
                </EmptyHeader>
                <EmptyContent>{unconfiguredSettings ? <ProviderSetupAction writable={unconfiguredSettings.writable} returnFocus={() => firstBotButton.current} />
                  : <Button ref={firstBotButton} onClick={create}><PlusIcon data-icon="inline-start" /> {translate(locale, "conversation.nav.newBot")}</Button>}
                </EmptyContent>
              </Empty>}
          </div>}
        </div>
        {bot && tasksOpen && <ScheduledTasks key={bot.id} scope={scope} botId={bot.id} close={() => {
          setTasksOpen(false);
          tasksButton.current?.focus();
        }} />}
      </div>
    </SidebarInset>
    <SettingsDialog scope={scope} local={local} settings={settings} returnFocus={settingsReturnFocus} />
    {action && <BotDialog key={action.kind === "create" ? "create" : `${action.kind}:${action.bot.id}`}
      action={action} unconfiguredSettings={unconfiguredSettings} close={() => setBotAction(undefined, action)} reload={() => {
      setBotAction(undefined, action);
      void bots.refetch();
    }} submit={async (name, update) => {
      if (action.kind === "delete") {
        await agentDaemon.remove(action.bot.id, scope);
        if (!isCurrentConnection(scope)) return;
        forget(action.bot.id);
      } else {
        const changed = action.kind === "create" ? await agentDaemon.create(name, scope) : await agentDaemon.updateBot(action.bot.id, update, scope);
        await queryClient.cancelQueries({ queryKey: ["agent-bots", baseUrl] });
        if (!isCurrentConnection(scope)) return;
        queryClient.setQueryData<AgentBot[]>(["agent-bots", baseUrl], current => action.kind === "create"
          ? [...(current ?? []), changed]
          : current?.map(candidate => candidate.id === changed.id ? changed : candidate));
        if (action.kind === "create") select(changed.id);
        void queryClient.invalidateQueries({ queryKey: ["agent-bots", baseUrl] });
      }
      setBotAction(undefined, action);
    }} />}
  </SidebarProvider>;
}

function AgentBotNav({ bots, selected, select, create, createDisabled, settingsButton, settingsOpen, showSettings, baseUrl, credentialRequests }: {
  bots: AgentBot[]; selected: string | undefined; select: (id: string, messageId?: string) => void; create: () => void; createDisabled: boolean;
  credentialRequests: ReadonlyMap<string, CredentialRequest>;
  settingsButton: RefObject<HTMLButtonElement | null>; settingsOpen: boolean; showSettings: () => void; baseUrl: string;
}) {
  const { locale } = useDisplayLanguage();
  const { setOpenMobile } = useSidebar();
  const newBot = translate(locale, "conversation.nav.newBot");
  const title = translate(locale, "conversation.nav.title");
  function navigate(action: () => void) {
    setOpenMobile(false);
    action();
  }
  const host = new URL(baseUrl).host;
  return <Sidebar collapsible="icon" mobileTitle={translate(locale, "conversation.nav.sidebar")}
    mobileDescription={translate(locale, "conversation.nav.sidebarDescription")}>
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
        <SidebarMenuItem><SidebarMenuButton tooltip={newBot} aria-label={newBot}
          onClick={() => navigate(create)} render={<Button variant="outline" className="justify-start" disabled={createDisabled} />}>
          <PlusIcon /><span>{newBot}</span>
        </SidebarMenuButton></SidebarMenuItem>
      </SidebarMenu>
    </SidebarHeader>
    <SidebarContent>
      <SidebarGroup>
        <SidebarGroupLabel>{title}</SidebarGroupLabel>
        <SidebarGroupContent>
          <nav aria-label={title}>
            <SidebarMenu>{bots.map(bot => {
              const request = credentialRequests.get(bot.id);
              const label = request ? translate(locale, "conversation.nav.credentialRequested", { bot: bot.name }) : bot.name;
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

function BotDialog({ action, unconfiguredSettings, close, reload, submit }: {
  action: BotAction;
  unconfiguredSettings: AgentSettings | undefined;
  close: () => void;
  reload: () => void;
  submit: (name: string, update: BotUpdate) => Promise<void>;
}) {
  const { locale } = useDisplayLanguage();
  const [name, setName] = useState(action.kind === "create" ? "" : action.bot.name);
  const originalAllowance = action.kind === "create" ? true : (action.bot.allowAutonomousTaskCreation ?? true);
  const [allowAutonomousTaskCreation, setAllowAutonomousTaskCreation] = useState(originalAllowance);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<DisplayProblem>();
  const cancelRef = useRef<HTMLButtonElement>(null);
  const nameRef = useRef<HTMLInputElement>(null);
  const deleting = action.kind === "delete";
  const providerRequired = action.kind === "create" ? unconfiguredSettings : undefined;
  const nameProblem = problemField(error, "name", "bot-name");

  async function save() {
    if (busy || providerRequired) return;
    const trimmed = name.trim();
    if (!deleting && !trimmed) {
      setError({ code: "bot_name_required", field: "name" });
      return;
    }
    setBusy(true);
    setError(undefined);
    const update: BotUpdate = {};
    if (action.kind === "edit" && trimmed !== action.bot.name) update.name = trimmed;
    if (allowAutonomousTaskCreation !== originalAllowance) update.allowAutonomousTaskCreation = allowAutonomousTaskCreation;
    try { await submit(trimmed, update); }
    catch (cause) {
      setError(problemFromError(cause));
    }
    finally { setBusy(false); }
  }

  const closeOnDismiss = (open: boolean) => { if (!open && !busy) close(); };
  const notice = error && <ProblemDisplay problem={error} actions={{ reload }} />;
  if (deleting) return <AlertDialog open onOpenChange={closeOnDismiss}>
    <AlertDialogContent initialFocus={cancelRef}>
      <AlertDialogHeader>
        <AlertDialogTitle>{translate(locale, "conversation.nav.deletePrompt", { name: action.bot.name })}</AlertDialogTitle>
        <AlertDialogDescription>{translate(locale, "conversation.nav.deleteDescription")}</AlertDialogDescription>
      </AlertDialogHeader>
      {notice}
      <AlertDialogFooter>
        <Button ref={cancelRef} variant="outline" onClick={close} disabled={busy}>{translate(locale, "conversation.cancel")}</Button>
        <Button variant="destructive" disabled={busy} onClick={() => void save()}>
          {busy ? <Spinner data-icon="inline-start" /> : <Trash2Icon data-icon="inline-start" />} {translate(locale, "conversation.nav.deletePermanently")}
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>;

  return <Dialog open onOpenChange={closeOnDismiss}>
    <DialogContent showCloseButton={!busy} closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader>
        <DialogTitle>{translate(locale, action.kind === "create" ? "conversation.nav.newBot" : "conversation.nav.editBot")}</DialogTitle>
        {action.kind === "create" && <DialogDescription>{translate(locale, "conversation.nav.chooseBotName")}</DialogDescription>}
      </DialogHeader>
      <form noValidate className="flex flex-col gap-4" onSubmit={event => { event.preventDefault(); void save(); }}>
        {!nameProblem.error && notice}
        {providerRequired && <ProviderSetupAlert message={translate(locale, "providerGuard.createBot")}
          writable={providerRequired.writable} returnFocus={() => nameRef.current} />}
        <FieldGroup>
          <Field data-disabled={busy} data-invalid={nameProblem.control["aria-invalid"]}>
            <FieldLabel htmlFor="bot-name">{translate(locale, "conversation.nav.botName")}</FieldLabel>
            <Input ref={nameRef} id="bot-name" value={name} onChange={event => {
              setName(event.target.value);
              if (nameProblem.error) setError(undefined);
            }} required disabled={busy} {...nameProblem.control} />
            {nameProblem.error && <ProblemDisplay problem={nameProblem.error} variant="field" id={nameProblem.id} />}
          </Field>
          {action.kind === "edit" && <Field orientation="horizontal" data-disabled={busy}>
            <FieldContent>
              <FieldLabel htmlFor="bot-autonomous-tasks">{translate(locale, "conversation.nav.allowAutonomousTaskCreation")}</FieldLabel>
              <FieldDescription id="bot-autonomous-tasks-description">{translate(locale, "conversation.nav.allowAutonomousTaskCreationHint")}</FieldDescription>
            </FieldContent>
            <Switch id="bot-autonomous-tasks" aria-describedby="bot-autonomous-tasks-description"
              checked={allowAutonomousTaskCreation} onCheckedChange={setAllowAutonomousTaskCreation} disabled={busy}
              nativeButton render={<button type="button" />} />
          </Field>}
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" onClick={close} disabled={busy}>{translate(locale, "conversation.cancel")}</Button>
          <Button type="submit" disabled={busy || Boolean(providerRequired)}>
            {busy && <Spinner data-icon="inline-start" />}{translate(locale, action.kind === "create" ? "conversation.nav.createBot" : "conversation.nav.saveChanges")}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
