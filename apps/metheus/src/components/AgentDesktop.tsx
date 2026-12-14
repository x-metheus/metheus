import type { AvatarFrame } from "@metheus/avatar";
import { useCallback, useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties, type ReactNode, type RefObject } from "react";
import { replaceEqualDeep, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { BotIcon, CircleAlertIcon, EllipsisIcon, MonitorIcon, PencilIcon, PlusIcon, SettingsIcon, Trash2Icon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { Field, FieldContent, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Sidebar, SidebarContent, SidebarFooter, SidebarGroup, SidebarGroupContent, SidebarGroupLabel, SidebarHeader, SidebarInset, SidebarMenu, SidebarMenuButton, SidebarMenuItem, SidebarProvider, SidebarTrigger, useSidebar } from "@/components/ui/sidebar";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { agentDaemon, followConversationSync, subscribeProviderUnconfigured, supportsBotAvatars, type AgentBot, type AgentSettings, type BotUpdate, type DeviceNotification } from "../lib/agentDaemon.ts";
import {
  consumeNotificationTarget, openSettings, restoreSelectedBot, selectBot, setAboutOpen, setBotAction, setTasksOpen, useAppUi, useNotificationTarget,
  useProviderStepSkipped, type BotAction,
} from "../lib/appUiStore.ts";
import { conversationFeed, receiveCredentialRequest, type ConversationFeed } from "../lib/conversationSession.ts";
import { syncConversations } from "../lib/conversationSync.ts";
import type { CredentialRequest } from "../lib/credentialRequests.ts";
import {
  activeProtocolMismatch, clearProtocolMismatch, probeDaemonProtocol, ProtocolMismatch, subscribeDaemonHealthProtocol, subscribeProtocolMismatch,
} from "../lib/daemonProtocol.ts";
import { daemonQueries } from "../lib/daemonQueries.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { refreshDaemonUpdateConnection } from "../lib/daemonUpdates.ts";
import { composeDeviceNotification } from "../lib/deviceNotifications.ts";
import { commands, type ConnectionGeneration, type ConnectionScope, type LocalDaemonInfo } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { removeCardDrafts } from "../lib/botCardDrafts.ts";
import { desktopTimelineCache } from "../lib/indexedTimelineCache.ts";
import { useLocalDaemon, type LocalDaemonController } from "../lib/localDaemon.ts";
import { disconnectService, isCurrentConnection, retryDisableLocalLoginStartup } from "../lib/pairing.ts";
import { problemField, problemFromError, ProblemError, shellNotice, type ShellNotice } from "../lib/problems.ts";
import { useAgentSettings } from "../lib/providerSettings.ts";
import { useMutationGuard } from "../lib/useMutationGuard.ts";
import { AboutLink } from "./About.tsx";
import { AddService } from "./AddService.tsx";
import { AgentConversationView } from "./AgentConversation.tsx";
import { BotAvatar, botAppearance } from "./BotAvatar.tsx";
import { BotAvatarPicker, newAvatarDraft } from "./BotAvatarPicker.tsx";
import { ConfirmDialog } from "./ConfirmDialog.tsx";
import { MetheusLogo } from "./MetheusLogo.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { ProviderOnboarding } from "./ProviderOnboarding.tsx";
import { ProviderSetupAction, ProviderSetupAlert } from "./ProviderSetupAction.tsx";
import { ProtocolUpgrade } from "./ProtocolUpgrade.tsx";
import { ScheduledTasks } from "./ScheduledTasks.tsx";
import { SettingsDialog, useSettingsDialog } from "./settings/Settings.tsx";

function resolveDesktopPhase(paired: boolean, connectionReady: boolean, settings: AgentSettings | undefined,
  settingsFailed: boolean, providerStepSkipped: boolean, enteredWorkspace: boolean) {
  if (!paired) return "pairing";
  if (!connectionReady) return "checking";
  if (enteredWorkspace || providerStepSkipped || settings?.active != null) return "workspace";
  if (settings) return "provider-setup";
  return settingsFailed ? "settings-error" : "settings-loading";
}

export type DaemonReadiness = { scope: ConnectionScope; managed: boolean };

export function AgentDesktop({ daemon, paired, baseUrl, connectionGeneration = "0", cacheAvailable = true,
  pairingError, pairingPending = false, menuProblem, notificationOpenProblem, daemonRecoveryStarts = 0, onDaemonReadiness, onWorkspaceChange }: {
  daemon: LocalDaemonInfo;
  paired: boolean;
  baseUrl: string;
  connectionGeneration?: ConnectionGeneration;
  cacheAvailable?: boolean;
  daemonRecoveryStarts?: number;
  pairingError?: DisplayProblem | undefined;
  pairingPending?: boolean;
  menuProblem?: ShellNotice | undefined;
  notificationOpenProblem?: ShellNotice | undefined;
  onDaemonReadiness?: (readiness: DaemonReadiness | undefined) => void;
  onWorkspaceChange?: (active: boolean) => void;
}) {
  const { locale } = useDisplayLanguage();
  const local = useLocalDaemon(daemon, paired, connectionGeneration, daemonRecoveryStarts);
  const scope = useMemo(() => ({ expectedOrigin: baseUrl, connectionGeneration }), [baseUrl, connectionGeneration]);
  // Keep Conversation drafts across a blocked reconnect to the same daemon.
  const feeds = useMemo(() => new Map<string, ConversationFeed>(), [scope, paired]);
  const getMismatch = () => activeProtocolMismatch(baseUrl, connectionGeneration, paired ? undefined : daemon.baseUrl);
  const mismatch = useSyncExternalStore(subscribeProtocolMismatch, getMismatch, getMismatch);
  const localMismatch = paired ? daemon.paired : mismatch?.baseUrl === daemon.baseUrl;
  const { check, checking } = local;
  const [toolsProblem, setToolsProblem] = useState<ShellNotice>();
  const compatibility = useQuery({
    ...daemonQueries.protocol(scope),
    enabled: paired && !daemon.paired && !mismatch,
  });
  const connectionReady = paired && !mismatch && (daemon.paired ? local.attached : compatibility.data === true);
  useEffect(() => {
    if (!connectionReady || !onDaemonReadiness) return;
    onDaemonReadiness({ scope, managed: daemon.paired && local.managed });
    return () => onDaemonReadiness(undefined);
  }, [connectionReady, daemon.paired, local.managed, onDaemonReadiness, scope]);
  const settings = useAgentSettings(scope, connectionReady);
  const queryClient = useQueryClient();
  useEffect(() => subscribeProviderUnconfigured(origin => {
    if (origin.expectedOrigin === baseUrl && origin.connectionGeneration === connectionGeneration) {
      void queryClient.invalidateQueries({ queryKey: daemonQueries.settings(scope).queryKey });
    }
  }), [baseUrl, connectionGeneration, queryClient, scope]);
  const providerStepSkipped = useProviderStepSkipped(connectionGeneration);
  const [enteredGeneration, setEnteredGeneration] = useState<ConnectionGeneration>();
  const phase = resolveDesktopPhase(paired, connectionReady, settings.data, settings.isError,
    providerStepSkipped, enteredGeneration === connectionGeneration);
  useLayoutEffect(() => {
    if (phase !== "workspace") return;
    setEnteredGeneration(connectionGeneration);
    onWorkspaceChange?.(true);
    return () => onWorkspaceChange?.(false);
  }, [phase, connectionGeneration, onWorkspaceChange]);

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

  const shellProblems = <>
    {menuProblem && <ProblemDisplay problem={menuProblem} />}
    {toolsProblem && <ProblemDisplay problem={toolsProblem} />}
    {notificationOpenProblem && <ProblemDisplay problem={notificationOpenProblem} />}
  </>;
  const pairingProblem = pairingError && <PairingProblem problem={pairingError} />;
  if (mismatch) return <ProtocolUpgrade key={JSON.stringify([mismatch.baseUrl, mismatch.reason])} mismatch={mismatch}
    local={localMismatch} paired={paired}
    actions={paired ? <DisconnectService scope={scope} /> : <Button variant="outline" disabled={checking}
      onClick={() => clearProtocolMismatch(mismatch)}>{translate(locale, "connection.chooseAnother")}</Button>}
    shellProblems={<>{pairingProblem}{shellProblems}</>}
    checking={localMismatch && checking} localError={localMismatch ? local.error : undefined} retry={async signal => {
      if (localMismatch) {
        await check(!paired, true);
        return;
      }
      try {
        if (paired) await refreshDaemonUpdateConnection(scope, signal);
        else {
          await probeDaemonProtocol(mismatch.baseUrl, { connectionGeneration, signal });
          clearProtocolMismatch(mismatch);
        }
      } catch (error) {
        if (!(error instanceof ProtocolMismatch)) throw error;
        return error.daemonVersion;
      }
    }} />;

  if (phase === "checking") {
    return <main className="grid min-h-full place-items-center p-4">
      <div className="flex flex-col items-center gap-3">
        {(daemon.paired ? !checking : compatibility.isError && !compatibility.isFetching)
          ? <>
            {daemon.paired ? <ProblemDisplay problem={local.error ?? { code: "shell_daemon_unreachable" }}
              actions={{ retry: () => void check(false, true) }} /> :
              <ProblemDisplay problem={problemFromError(compatibility.error)} actions={{ retry: () => void compatibility.refetch() }} />}
            {pairingProblem}
            {shellProblems}
            <DisconnectService scope={scope} />
          </>
          : <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> {translate(locale, "connection.checking")}</p>}
        <AboutLink />
      </div>
    </main>;
  }

  if (phase === "pairing") return <AddService local={local} baseUrl={baseUrl === daemon.baseUrl ? "" : baseUrl} connectionGeneration={connectionGeneration}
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
  const retry = useMutation({ networkMode: "always", mutationFn: retryDisableLocalLoginStartup });
  const write = useMutationGuard();
  if (problem.code !== "shell_local_login_autostart_failed") return <ProblemDisplay problem={problem} />;
  const retryProblem = retry.isError ? shellNotice(retry.error, { code: "shell_local_login_autostart_failed" }) : undefined;
  return <ProblemDisplay problem={retryProblem ?? problem} actions={{ retry: () => void write.run(() => retry.mutateAsync()) }} busy={retry.isPending} />;
}

function DisconnectService({ scope }: { scope: ConnectionScope }) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  const disconnect = useMutation({ networkMode: "always", mutationFn: () => disconnectService(scope) });
  const write = useMutationGuard();
  const busy = disconnect.isPending || disconnect.isSuccess;
  const label = translate(locale, "connection.disconnect");
  return <ConfirmDialog open={open} onOpenChange={next => {
    if (write.isRunning()) return;
    if (next) disconnect.reset();
    setOpen(next);
  }} disabled={busy} focusCancel
    trigger={<Button variant="outline">{label}</Button>}
    title={translate(locale, "connection.disconnectTitle")}
    description={translate(locale, "connection.disconnectHint")}
    cancelLabel={translate(locale, "conversation.cancel")}
    confirmLabel={<>{busy && <Spinner data-icon="inline-start" />} {label}</>}
    confirmVariant="destructive" onConfirm={() => void write.run(() => disconnect.mutateAsync())}>
    {disconnect.isError && <ProblemDisplay problem={shellNotice(disconnect.error)} />}
  </ConfirmDialog>;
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
  const bots = useQuery(daemonQueries.bots(scope, current => {
    if (cacheAvailable && isCurrentConnection(scope)) {
      const ids = new Set(current.map(({ id }) => id));
      removeCardDrafts((origin, id) => origin === baseUrl && !ids.has(id));
      void desktopTimelineCache.removeMissingBots(baseUrl, ids, () => isCurrentConnection(scope)).catch(error => {
        console.warn("Could not remove cached Conversations for missing Bots.", error);
      });
    }
  }));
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
    void queryClient.invalidateQueries({ queryKey: daemonQueries.scheduledTasks(scope, botId).queryKey });
  }, [scope, queryClient]);
  const action = useAppUi(state => state.botAction);
  const [credentialRequests, setCredentialRequests] = useState<ReadonlyMap<string, CredentialRequest>>(() => new Map());
  const [notificationProblem, setNotificationProblem] = useState<ShellNotice>();
  // A profile refresh can reorder the list before the user explicitly selects a Bot.
  const [fallback, setFallback] = useState<string>();
  const bot = bots.data?.find(candidate => candidate.id === selected)
    ?? bots.data?.find(candidate => candidate.id === fallback) ?? bots.data?.[0];
  const botId = bot?.id;
  useLayoutEffect(() => setFallback(botId), [botId]);
  const feed = bot && conversationFeed(feeds, bot.id);
  const [presentation, setPresentation] = useState<{ feed: ConversationFeed; frame: AvatarFrame }>();
  const updateAvatar = useCallback((frame: AvatarFrame) => {
    if (feed) setPresentation({ feed, frame });
  }, [feed]);
  const avatarFrame = presentation && presentation.feed === feed ? presentation.frame : undefined;
  const cache = useMemo(() => {
    if (!cacheAvailable || !botId || !feed) return;
    return desktopTimelineCache.forBot({ daemon: baseUrl, bot: botId }, () =>
      isCurrentConnection(scope) && feeds.get(botId) === feed);
  }, [baseUrl, botId, cacheAvailable, feed, feeds, scope]);

  const updateBotProfile = useCallback((profile: AgentBot) => {
    if (!isCurrentConnection(scope)) return;
    const queryKey = daemonQueries.bots(scope).queryKey;
    const listed = queryClient.getQueryData(queryKey)?.find(bot => bot.id === profile.id);
    if (!listed || replaceEqualDeep(listed, profile) === listed) return;
    // Neither a snapshot nor a per-Bot event shares a revision with the workspace list.
    void queryClient.invalidateQueries({ queryKey });
  }, [scope, queryClient]);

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
        refreshBots: () => {
          if (!isCurrentConnection(scope)) return;
          const queryKey = daemonQueries.bots(scope).queryKey;
          // Invalidation alone reuses a pending first load, which may predate caught_up.
          if (!queryClient.getQueryData(queryKey)) void queryClient.cancelQueries({ queryKey });
          void queryClient.invalidateQueries({ queryKey });
        },
        onProblem: setSyncProblem,
        credentials: {
          loadPending: signal => agentDaemon.pendingCredentialRequests(signal, scope),
          receive: request => {
            const pending = receiveCredentialRequest(feeds, request);
            const key = daemonQueries.bots(scope).queryKey;
            if (pending && !queryClient.getQueryData(key)?.some(bot => bot.id === request.bot)) {
              void queryClient.invalidateQueries({ queryKey: key });
            }
            return pending;
          },
          attention: setCredentialRequests,
        },
      },
    );
    return () => controller.abort();
  }, [feeds, queryClient, scope]);

  const select = useCallback((id: string, messageId?: string) => {
    setMissingBot(undefined);
    setTarget(messageId ? { bot: id, messageId } : undefined);
    selectBot(baseUrl, id);
  }, [baseUrl]);

  const targetReached = useCallback((reached: { messageId: string }) => {
    setTarget(current => current === reached ? undefined : current);
  }, []);

  const notificationTarget = useNotificationTarget(scope);
  useEffect(() => {
    if (!notificationTarget || !isCurrentConnection(scope) || !consumeNotificationTarget(notificationTarget)) return;
    const { bot, destination, requestId } = notificationTarget.target;
    if (destination === "scheduled_tasks") {
      select(bot);
      setTasksOpen(true);
      refreshTasks(bot);
    } else {
      select(bot, requestId ? `credential-request-${requestId}` : undefined);
      setTasksOpen(false);
    }
    void queryClient.invalidateQueries({ queryKey: daemonQueries.bots(scope).queryKey });
  }, [notificationTarget, queryClient, refreshTasks, scope, select]);

  const forget = useCallback((id: string, problem?: DisplayProblem) => {
    setMissingBot(problem);
    feeds.delete(id);
    if (cacheAvailable && isCurrentConnection(scope)) {
      removeCardDrafts((origin, botId) => origin === baseUrl && botId === id);
      void desktopTimelineCache.remove(baseUrl, id).catch(error => {
        console.warn("Could not remove the Bot's cached Conversation.", error);
      });
    }
    queryClient.setQueryData(daemonQueries.bots(scope).queryKey, current => current?.filter(bot => bot.id !== id));
    void queryClient.invalidateQueries({ queryKey: daemonQueries.bots(scope).queryKey });
  }, [baseUrl, cacheAvailable, feeds, queryClient, scope]);

  const create = () => { if (!unconfiguredSettings) setBotAction({ kind: "create" }); };

  return <SidebarProvider style={{ "--sidebar-width-icon": collapsedSidebarWidth } as CSSProperties}
    className="conversation-theme relative h-full min-h-0 overflow-hidden bg-background text-foreground">
    <AgentBotNav bots={bots.data ?? []} selected={bot?.id} select={select} avatarFrame={avatarFrame}
      credentialRequests={credentialRequests} createDisabled={unconfiguredSettings !== undefined}
      settingsButton={settingsButton} settingsOpen={settings.open} showSettings={() => openSettings("general", settingsReturnFocus)} create={create} />
    <SidebarInset className="min-w-0 overflow-hidden">
      <header className="flex min-h-16 shrink-0 items-center gap-3 border-b border-sidebar-border px-4 sm:px-6">
        <SidebarTrigger ref={sidebarButton} label={translate(locale, "conversation.nav.toggleSidebar")} />
        {bot ? <>
          <BotAvatar key={bot.id} botId={bot.id} avatar={bot.avatar} size={32} frame={avatarFrame} interactive />
          <h1 className="min-w-0 flex-1 truncate text-base font-semibold" title={bot.name}>{bot.name}</h1>
          <Button ref={tasksButton} variant="ghost" size="icon" aria-label={translate(locale, "botScreen.drawer")} title={translate(locale, "botScreen.drawer")}
            aria-expanded={tasksOpen} aria-controls={tasksOpen ? "scheduled-tasks" : undefined}
            onClick={() => setTasksOpen(!tasksOpen)}><MonitorIcon /></Button>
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
      {pairingProblem}
      {shellProblems}
      {notificationProblem && <ProblemDisplay problem={notificationProblem} />}
      {missingBot && <ProblemDisplay problem={missingBot} />}
      {syncProblem && <ProblemDisplay problem={syncProblem} />}
      <div className="flex min-h-0 flex-1">
        <div className="min-w-0 flex-1">
        {bot && feed ? <AgentConversationView key={bot.id} bot={bot} scope={scope} feed={feed} cache={cache}
          unconfiguredSettings={unconfiguredSettings} onMissing={forget} onScheduledTasksChanged={refreshTasks}
          onBotChanged={updateBotProfile} onAvatar={updateAvatar} target={target?.bot === bot.id ? target : undefined} onTargetReached={targetReached} /> :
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
        {bot && tasksOpen && <ScheduledTasks key={bot.id} scope={scope} botId={bot.id} avatar={bot.avatar} close={() => {
          setTasksOpen(false);
          tasksButton.current?.focus();
        }} />}
      </div>
    </SidebarInset>
    <SettingsDialog scope={scope} local={local} settings={settings} returnFocus={settingsReturnFocus} />
    {action && <BotDialog key={action.kind === "create" ? "create" : `${action.kind}:${action.bot.id}`}
      action={action} scope={scope} unconfiguredSettings={unconfiguredSettings} close={() => setBotAction(undefined, action)} reload={() => {
      setBotAction(undefined, action);
      void bots.refetch();
    }} submit={async (name, update, avatar) => {
      if (action.kind === "delete") {
        await agentDaemon.remove(action.bot.id, scope);
        if (!isCurrentConnection(scope)) return;
        forget(action.bot.id);
      } else {
        const changed = action.kind === "create" ? await agentDaemon.create(name, scope, avatar) : await agentDaemon.updateBot(action.bot.id, update, scope);
        await queryClient.cancelQueries({ queryKey: daemonQueries.bots(scope).queryKey });
        if (!isCurrentConnection(scope)) return;
        queryClient.setQueryData(daemonQueries.bots(scope).queryKey, current => action.kind === "create" && !current?.some(candidate => candidate.id === changed.id)
          ? [...(current ?? []), changed]
          : current?.map(candidate => candidate.id === changed.id ? changed : candidate));
        if (action.kind === "create") select(changed.id);
        void queryClient.invalidateQueries({ queryKey: daemonQueries.bots(scope).queryKey });
      }
      setBotAction(undefined, action);
    }} />}
  </SidebarProvider>;
}

// 88px icon rail with 56px rounded tiles and 48px avatars (full detail above the 24px compact threshold).
const collapsedSidebarWidth = "5.5rem";
const expandedSidebarAvatarSize = 52;
const collapsedSidebarAvatarSize = 48;

function AgentBotNav({ bots, selected, select, avatarFrame, create, createDisabled, settingsButton, settingsOpen, showSettings, credentialRequests }: {
  bots: AgentBot[]; selected: string | undefined; select: (id: string, messageId?: string) => void; create: () => void; createDisabled: boolean;
  avatarFrame: AvatarFrame | undefined;
  credentialRequests: ReadonlyMap<string, CredentialRequest>;
  settingsButton: RefObject<HTMLButtonElement | null>; settingsOpen: boolean; showSettings: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const { isMobile, setOpenMobile, state } = useSidebar();
  const collapsed = !isMobile && state === "collapsed";
  const avatarSize = collapsed ? collapsedSidebarAvatarSize : expandedSidebarAvatarSize;
  const newBot = translate(locale, "conversation.nav.newBot");
  const title = translate(locale, "conversation.nav.title");
  function navigate(action: () => void) {
    setOpenMobile(false);
    action();
  }
  return <Sidebar collapsible="icon" className="absolute h-full border-sidebar-border" mobileTitle={translate(locale, "conversation.nav.sidebar")}
    mobileDescription={translate(locale, "conversation.nav.sidebarDescription")}>
    <SidebarHeader className="group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:px-0 group-data-[collapsible=icon]:pt-4 group-data-[collapsible=icon]:pb-2">
      <div className="flex min-w-0 items-center gap-2 p-2 group-data-[collapsible=icon]:justify-center group-data-[collapsible=icon]:p-0">
        <div className="flex shrink-0 items-center justify-center group-data-[collapsible=icon]:size-14 group-data-[collapsible=icon]:rounded-2xl group-data-[collapsible=icon]:bg-muted">
          <MetheusLogo className="size-8 group-data-[collapsible=icon]:size-9" />
        </div>
        <p className="min-w-0 flex-1 truncate text-sm font-semibold group-data-[collapsible=icon]:hidden">Metheus</p>
        {!collapsed && <Tooltip>
          <TooltipTrigger render={<Button variant="outline" size="icon" aria-label={newBot} disabled={createDisabled}
            onClick={() => navigate(create)} />}>
            <PlusIcon />
          </TooltipTrigger>
          <TooltipContent side="right" hidden={isMobile}>{newBot}</TooltipContent>
        </Tooltip>}
      </div>
    </SidebarHeader>
    <SidebarContent>
      <SidebarGroup className="group-data-[collapsible=icon]:px-0 group-data-[collapsible=icon]:py-1">
        <SidebarGroupLabel>{title}</SidebarGroupLabel>
        <SidebarGroupContent>
          <nav aria-label={title}>
            <SidebarMenu className="group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:gap-1.5">{bots.map(bot => {
              const request = credentialRequests.get(bot.id);
              const label = request ? translate(locale, "conversation.nav.credentialRequested", { bot: bot.name }) : bot.name;
              return <SidebarMenuItem key={bot.id}>
                <SidebarMenuButton
                  className="h-16 gap-3 pl-2.5 text-[15px] data-active:bg-secondary data-active:hover:bg-secondary group-data-[collapsible=icon]:size-14 group-data-[collapsible=icon]:rounded-2xl"
                  render={<button type="button" />} isActive={bot.id === selected} aria-current={bot.id === selected ? "page" : undefined}
                  aria-label={label} title={request ? label : undefined} tooltip={label}
                  onClick={() => navigate(() => select(bot.id, request && `credential-request-${request.id}`))}>
                  {request
                    ? <span className="flex shrink-0 items-center justify-center" style={{ width: avatarSize, height: avatarSize }}><CircleAlertIcon /></span>
                    : <BotAvatar botId={bot.id} avatar={bot.avatar} size={avatarSize} interactive
                      frame={bot.id === selected ? avatarFrame : undefined} />}<span className="group-data-[collapsible=icon]:hidden">{bot.name}</span>
                </SidebarMenuButton>
              </SidebarMenuItem>;
            })}</SidebarMenu>
          </nav>
        </SidebarGroupContent>
      </SidebarGroup>
    </SidebarContent>
    <SidebarFooter className="group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:px-0 group-data-[collapsible=icon]:pt-2 group-data-[collapsible=icon]:pb-3">
      <SidebarMenu className="group-data-[collapsible=icon]:items-center group-data-[collapsible=icon]:gap-1">
        {collapsed && <SidebarMenuItem>
          <SidebarMenuButton type="button" className="group-data-[collapsible=icon]:size-11 group-data-[collapsible=icon]:[&_svg]:size-5"
            aria-label={newBot} tooltip={newBot} disabled={createDisabled} onClick={() => navigate(create)}>
            <PlusIcon />
          </SidebarMenuButton>
        </SidebarMenuItem>}
        <SidebarMenuItem>
          <SidebarMenuButton ref={settingsButton} type="button"
            className="group-data-[collapsible=icon]:size-11 group-data-[collapsible=icon]:[&_svg]:size-5"
            isActive={settingsOpen} aria-haspopup="dialog" aria-expanded={settingsOpen}
            aria-label="Settings" tooltip="Settings" onClick={() => navigate(showSettings)}>
            <SettingsIcon /><span className="group-data-[collapsible=icon]:hidden">Settings</span>
          </SidebarMenuButton>
        </SidebarMenuItem>
      </SidebarMenu>
    </SidebarFooter>
  </Sidebar>;
}

function BotDialog({ action, scope, unconfiguredSettings, close, reload, submit }: {
  action: BotAction;
  scope: ConnectionScope;
  unconfiguredSettings: AgentSettings | undefined;
  close: () => void;
  reload: () => void;
  submit: (name: string, update: BotUpdate, avatar: AgentBot["avatar"]) => Promise<void>;
}) {
  const { locale } = useDisplayLanguage();
  const [name, setName] = useState(action.kind === "create" ? "" : action.bot.name);
  const avatarSupported = useSyncExternalStore(subscribeDaemonHealthProtocol, () => supportsBotAvatars(scope));
  const [initialAvatar] = useState(() => action.kind === "create" ? newAvatarDraft()
    : action.kind === "edit" ? botAppearance(action.bot.id, action.bot.avatar).identity : undefined);
  const [avatar, setAvatar] = useState(initialAvatar);
  const originalAllowance = action.kind === "create" ? true : (action.bot.allowAutonomousTaskCreation ?? true);
  const [allowAutonomousTaskCreation, setAllowAutonomousTaskCreation] = useState(originalAllowance);
  const nameRef = useRef<HTMLInputElement>(null);
  const deleting = action.kind === "delete";
  const providerRequired = action.kind === "create" ? unconfiguredSettings : undefined;
  const write = useMutationGuard();
  const saveMutation = useMutation({
    networkMode: "always",
    mutationFn: ({ name, update }: { name: string; update: BotUpdate }) => {
      if (!deleting && !name) throw new ProblemError({ code: "bot_name_required", field: "name" });
      return submit(name, update, avatarSupported ? avatar : undefined);
    },
  });
  const busy = saveMutation.isPending;
  const error = saveMutation.isError ? problemFromError(saveMutation.error) : undefined;
  const nameProblem = problemField(error, "name", "bot-name");

  function save() {
    if (busy || providerRequired) return;
    const trimmed = name.trim();
    const update: BotUpdate = {};
    if (action.kind === "edit") {
      if (trimmed !== action.bot.name) update.name = trimmed;
      // A rename must preserve even a newer avatar saved elsewhere while this dialog was open.
      if (avatarSupported && avatar && replaceEqualDeep(initialAvatar, avatar) !== initialAvatar) update.avatar = avatar;
    }
    if (allowAutonomousTaskCreation !== originalAllowance) update.allowAutonomousTaskCreation = allowAutonomousTaskCreation;
    void write.run(() => saveMutation.mutateAsync({ name: trimmed, update }));
  }

  const cancel = () => { if (!busy && !write.isRunning()) close(); };
  const closeOnDismiss = (open: boolean) => { if (!open) cancel(); };
  const notice = error && <ProblemDisplay problem={error} actions={{ reload }} />;
  if (deleting) return <ConfirmDialog open onOpenChange={closeOnDismiss} disabled={busy} focusCancel
    title={translate(locale, "conversation.nav.deletePrompt", { name: action.bot.name })}
    description={translate(locale, "conversation.nav.deleteDescription")}
    cancelLabel={translate(locale, "conversation.cancel")}
    confirmLabel={<>{busy ? <Spinner data-icon="inline-start" /> : <Trash2Icon data-icon="inline-start" />} {translate(locale, "conversation.nav.deletePermanently")}</>}
    confirmVariant="destructive" onConfirm={save}>
    {notice}
  </ConfirmDialog>;

  return <Dialog open onOpenChange={closeOnDismiss}>
    <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto" showCloseButton={!busy} closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader>
        <DialogTitle>{translate(locale, action.kind === "create" ? "conversation.nav.newBot" : "conversation.nav.editBot")}</DialogTitle>
        {action.kind === "create" && <DialogDescription>{translate(locale, "conversation.nav.chooseBotName")}</DialogDescription>}
      </DialogHeader>
      <form noValidate className="flex flex-col gap-4" onSubmit={event => { event.preventDefault(); save(); }}>
        {!nameProblem.error && notice}
        {providerRequired && <ProviderSetupAlert message={translate(locale, "providerGuard.createBot")}
          writable={providerRequired.writable} returnFocus={() => nameRef.current} />}
        <FieldGroup>
          <Field data-disabled={busy} data-invalid={nameProblem.control["aria-invalid"]}>
            <FieldLabel htmlFor="bot-name">{translate(locale, "conversation.nav.botName")}</FieldLabel>
            <Input ref={nameRef} id="bot-name" value={name} onChange={event => {
              setName(event.target.value);
              if (nameProblem.error) saveMutation.reset();
            }} required disabled={busy} {...nameProblem.control} />
            {nameProblem.error && <ProblemDisplay problem={nameProblem.error} variant="field" id={nameProblem.id} />}
          </Field>
          {avatarSupported && avatar
            ? <BotAvatarPicker draft={avatar} onChange={setAvatar} disabled={busy} />
            : <Alert>
              <CircleAlertIcon />
              <AlertDescription className="flex flex-col gap-2">
                {translate(locale, "avatar.updateRequired")}
                <Button type="button" size="sm" variant="outline" className="w-fit" aria-haspopup="dialog"
                  onClick={() => setAboutOpen(true)}>{translate(locale, "connection.upgrade.daemonTitle")}</Button>
              </AlertDescription>
            </Alert>}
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
          <Button type="button" variant="outline" onClick={cancel} disabled={busy}>{translate(locale, "conversation.cancel")}</Button>
          <Button type="submit" disabled={busy || Boolean(providerRequired)}>
            {busy && <Spinner data-icon="inline-start" />}{translate(locale, action.kind === "create" ? "conversation.nav.createBot" : "conversation.nav.saveChanges")}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
