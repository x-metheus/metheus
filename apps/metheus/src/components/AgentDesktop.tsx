import type { AvatarFrame } from "@metheus/avatar";
import { useCallback, useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { replaceEqualDeep, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { BotIcon, PlusIcon, Trash2Icon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon, followConversationSync, subscribeProviderUnconfigured, type AgentBot, type AgentSettings, type BotUpdate, type DeviceNotification } from "../lib/agentDaemon.ts";
import {
  consumeNotificationTarget, openSettings, restoreCurrentSpace, restoreSelectedBot, selectBot, setBotAction, setBotDrawerTab, switchSpace, useAppUi, useNotificationTarget,
  useProviderStepSkipped, type BotAction,
} from "../lib/appUiStore.ts";
import { conversationFeed, receiveCredentialRequest, type ConversationFeed } from "../lib/conversationSession.ts";
import { useConversationPreviews } from "../lib/conversationPreviews.ts";
import { syncConversations } from "../lib/conversationSync.ts";
import type { CredentialRequest } from "../lib/credentialRequests.ts";
import {
  activeProtocolMismatch, clearProtocolMismatch, probeDaemonProtocol, ProtocolMismatch, subscribeProtocolMismatch,
} from "../lib/daemonProtocol.ts";
import { daemonQueries } from "../lib/daemonQueries.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { refreshDaemonUpdateConnection } from "../lib/daemonUpdates.ts";
import { composeDeviceNotification } from "../lib/deviceNotifications.ts";
import { commands, type ConnectionGeneration, type ConnectionScope, type LocalDaemonInfo, type NotificationTarget } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { placeBot } from "../lib/botDrop.ts";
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
import { AgentBotNav, useBotPlacement, useBotPlacementSupport, visibleBots } from "./AgentBotNav.tsx";
import { AvatarUpdateRequired, BotAvatarPicker, newAvatarDraft, useBotAvatarSupport } from "./BotAvatarPicker.tsx";
import { BotDrawer } from "./BotDrawer.tsx";
import { ConfirmDialog } from "./ConfirmDialog.tsx";
import { BotShortcuts } from "./BotShortcuts.tsx";
import { ConversationLayout } from "./ConversationLayout.tsx";
import { ConversationTopChrome } from "./ConversationTopChrome.tsx";
import { NameDialog } from "./NameDialog.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { ProviderOnboarding } from "./ProviderOnboarding.tsx";
import { ProviderSetupAction, ProviderSetupAlert } from "./ProviderSetupAction.tsx";
import { ProtocolUpgrade } from "./ProtocolUpgrade.tsx";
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

export function AgentDesktop({ daemon, macos = false, paired, baseUrl, connectionGeneration = "0", cacheAvailable = true,
  pairingError, pairingPending = false, menuProblem, notificationOpenProblem, daemonRecoveryStarts = 0, onDaemonReadiness, onWorkspaceChange }: {
  daemon: LocalDaemonInfo;
  macos?: boolean;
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
  if (phase === "workspace") return <AgentWorkspace macos={macos} scope={scope} cacheAvailable={cacheAvailable} local={local} feeds={feeds}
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

function AgentWorkspace({ macos, scope, cacheAvailable, local, feeds, unconfiguredSettings, pairingProblem, shellProblems }: {
  macos: boolean;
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
  const placementSupported = useBotPlacementSupport(scope);
  const spaces = useQuery({ ...daemonQueries.spaces(scope), enabled: placementSupported });
  const selected = useAppUi(state => state.selectedBots[baseUrl]);
  const savedSpace = useAppUi(state => state.currentSpaces[baseUrl]);
  useLayoutEffect(() => {
    restoreSelectedBot(baseUrl);
    restoreCurrentSpace(baseUrl);
  }, [baseUrl]);
  const currentSpace = placementSupported && (!spaces.data || spaces.data.some(space => space.id === savedSpace))
    ? savedSpace : undefined;
  useEffect(() => {
    if (placementSupported && savedSpace && !currentSpace && isCurrentConnection(scope)) switchSpace(baseUrl, undefined);
  }, [baseUrl, scope, placementSupported, savedSpace, currentSpace]);
  const reloadBots = () => void bots.refetch();
  const placement = useBotPlacement(saveBot, reloadBots);
  const pending = placement.isPending && placement.variables;
  const latest = bots.data ?? [];
  const placed = pending ? placeBot(latest, pending.bot.id, pending.patch) : latest;
  const visible = visibleBots(placed, currentSpace, placementSupported);
  const [target, setTarget] = useState<{ bot: string; messageId: string }>();
  const [missingBot, setMissingBot] = useState<DisplayProblem>();
  const [syncProblem, setSyncProblem] = useState<DisplayProblem>();
  const settings = useSettingsDialog();
  const settingsButton = useRef<HTMLButtonElement>(null);
  const [hints, showHints] = useState(false);
  const sidebarButton = useRef<HTMLButtonElement>(null);
  const firstBotButton = useRef<HTMLButtonElement>(null);
  const settingsReturnFocus = () => settingsButton.current?.getClientRects().length ? settingsButton.current : sidebarButton.current;
  const drawerOpen = useAppUi(state => state.botDrawerTab !== undefined);
  const refreshTasks = useCallback((botId: string) => {
    void queryClient.invalidateQueries({ queryKey: daemonQueries.scheduledTasks(scope, botId).queryKey });
  }, [scope, queryClient]);
  const action = useAppUi(state => state.botAction);
  const [credentialRequests, setCredentialRequests] = useState<ReadonlyMap<string, CredentialRequest>>(() => new Map());
  const [notificationProblem, setNotificationProblem] = useState<ShellNotice>();
  // A profile refresh can reorder the list before the user explicitly selects a Bot.
  const [fallback, setFallback] = useState<string>();
  const bot = bots.data?.find(candidate => candidate.id === selected)
    ?? bots.data?.find(candidate => candidate.id === fallback) ?? visible[0] ?? bots.data?.[0];
  const botId = bot?.id;
  const activeBotId = useRef(botId);
  useLayoutEffect(() => {
    activeBotId.current = botId;
    setFallback(botId);
  }, [botId]);
  const feed = bot && conversationFeed(feeds, bot.id);
  const { rows: previews, receive: receivePreviews, setUnread } = useConversationPreviews(scope, botId, cacheAvailable, settings.open || !!action);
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

  const refreshList = useCallback((queryKey: readonly string[]) => {
    // Invalidation alone reuses a pending first load, which may predate the event.
    if (!queryClient.getQueryData(queryKey)) void queryClient.cancelQueries({ queryKey });
    return queryClient.invalidateQueries({ queryKey });
  }, [queryClient]);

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
        previews: receivePreviews,
        refreshBots: event => {
          if (!isCurrentConnection(scope)) return;
          void refreshList(daemonQueries.bots(scope).queryKey);
          if (event !== "bot_profile_changed") void refreshList(daemonQueries.spaces(scope).queryKey);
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
  }, [feeds, queryClient, receivePreviews, refreshList, scope]);

  const [pendingNotification, setPendingNotification] = useState<NotificationTarget>();
  const select = useCallback((id: string, messageId?: string) => {
    setPendingNotification(undefined);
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
    const { target } = notificationTarget;
    const listed = bots.data?.find(item => item.id === target.bot);
    if (placementSupported && (!listed || (listed.space && !listed.pinned && !spaces.data?.some(item => item.id === listed.space)))) {
      void refreshList(daemonQueries.spaces(scope).queryKey);
    }
    void refreshList(daemonQueries.bots(scope).queryKey);
    setPendingNotification(target);
  }, [notificationTarget, bots.data, spaces.data, placementSupported, refreshList, scope]);

  useEffect(() => {
    if (!pendingNotification || notificationTarget || !isCurrentConnection(scope)) return;
    const { bot, destination, requestId } = pendingNotification;
    const listed = bots.data?.find(item => item.id === bot);
    if (!listed && placementSupported) {
      if (!bots.isFetching) setPendingNotification(undefined);
      return;
    }
    if (placementSupported && listed && !listed.pinned) {
      if (!listed.space || spaces.data?.some(item => item.id === listed.space)) switchSpace(baseUrl, listed.space);
      else if (spaces.isFetching) return;
    }
    if (destination === "scheduled_tasks") {
      select(bot);
      setBotDrawerTab("overview");
      refreshTasks(bot);
    } else {
      select(bot, requestId ? `credential-request-${requestId}` : undefined);
      setBotDrawerTab(undefined);
    }
  }, [pendingNotification, notificationTarget, scope, bots.data, bots.isFetching, placementSupported, spaces.data, spaces.isFetching, baseUrl, refreshTasks, select]);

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

  async function cacheSavedBot(changed: AgentBot, created = false, patch?: BotUpdate) {
    const queryKey = daemonQueries.bots(scope).queryKey;
    await queryClient.cancelQueries({ queryKey });
    if (!isCurrentConnection(scope)) return;
    queryClient.setQueryData(queryKey, current => {
      if (current && (patch?.pin || patch?.space)) return placeBot(current, changed.id, patch);
      if (created && !current?.some(candidate => candidate.id === changed.id)) return [...(current ?? []), changed];
      return current?.map(candidate => candidate.id === changed.id ? changed : candidate);
    });
    if (created) select(changed.id);
    void queryClient.invalidateQueries({ queryKey });
  }

  async function createSpace(name: string) {
    const space = await agentDaemon.createSpace(name, scope);
    const queryKey = daemonQueries.spaces(scope).queryKey;
    await queryClient.cancelQueries({ queryKey });
    if (!isCurrentConnection(scope)) return;
    queryClient.setQueryData(queryKey, current => current?.some(item => item.id === space.id) ? current : [...(current ?? []), space]);
    void queryClient.invalidateQueries({ queryKey });
    return space;
  }

  async function renameSpace(id: string, name: string) {
    await agentDaemon.renameSpace(id, name, scope);
    if (isCurrentConnection(scope)) await refreshList(daemonQueries.spaces(scope).queryKey);
  }

  async function deleteSpace(id: string) {
    await agentDaemon.deleteSpace(id, scope);
    if (!isCurrentConnection(scope)) return;
    await Promise.all([refreshList(daemonQueries.spaces(scope).queryKey), refreshList(daemonQueries.bots(scope).queryKey)]);
  }

  async function saveBot(id: string, patch: BotUpdate) {
    if (patch.name === "") throw new ProblemError({ code: "bot_name_required", field: "name" });
    await cacheSavedBot(await agentDaemon.updateBot(id, patch, scope), false, patch);
  }
  const create = () => { if (!unconfiguredSettings) setBotAction({ kind: "create" }); };

  const navigation = {
    bots: visible, select, credentialRequests, currentSpace,
    spaces: placementSupported ? spaces.data ?? [] : [],
    switchSpace: (id: string | undefined) => {
      setPendingNotification(undefined);
      switchSpace(baseUrl, id);
    },
  };
  return <ConversationLayout sidebar={<AgentBotNav {...navigation} hints={hints} placementSupported={placementSupported} placement={placement} allBots={bots.data && placed}
      createSpace={createSpace} renameSpace={renameSpace} deleteSpace={deleteSpace}
      saveBot={saveBot} reload={reloadBots} selected={bot?.id} avatarFrame={avatarFrame}
      previews={previews} setUnread={setUnread} feeds={feeds} createDisabled={unconfiguredSettings !== undefined}
      settingsButton={settingsButton} settingsOpen={settings.open} showSettings={() => openSettings("general", settingsReturnFocus)} create={create} />}
    content={<>
      <div className="flex min-w-0 flex-1 flex-col">
        {pairingProblem}
        {shellProblems}
        {notificationProblem && <ProblemDisplay problem={notificationProblem} />}
        {missingBot && <ProblemDisplay problem={missingBot} />}
        {placementSupported && spaces.isError && <ProblemDisplay problem={problemFromError(spaces.error)} actions={{ retry: () => void spaces.refetch() }} />}
        {syncProblem && <ProblemDisplay problem={syncProblem} />}
        <div className="relative min-h-0 flex-1">
          <ConversationTopChrome bot={bot} avatarFrame={avatarFrame} sidebarButton={sidebarButton} />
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
      </div>
      {bot && drawerOpen && <BotDrawer key={bot.id} scope={scope} bot={bot} avatarFrame={avatarFrame} reload={() => void bots.refetch()}
        save={patch => saveBot(bot.id, patch)} />}
    </>}>
    {/* The mobile sheet unmounts its contents between visits. */}
    <BotShortcuts macos={macos} showHints={showHints} {...navigation} />
    <SettingsDialog scope={scope} local={local} settings={settings} returnFocus={settingsReturnFocus} />
    {action?.kind === "rename" ? <NameDialog key={action.bot.id} initialName={action.bot.name}
      title={translate(locale, "conversation.nav.rename")} label={translate(locale, "conversation.nav.botName")} submitLabel={translate(locale, "conversation.nav.saveChanges")}
      returnFocus={action.returnFocus} close={() => setBotAction(undefined, action)} save={async name => {
        if (name !== action.bot.name && name !== bots.data?.find(bot => bot.id === action.bot.id)?.name) {
          await saveBot(action.bot.id, { name });
        }
      }} /> : action && <BotDialog key={action.kind === "create" ? "create" : `${action.kind}:${action.bot.id}`}
      action={action} scope={scope} unconfiguredSettings={unconfiguredSettings} close={() => setBotAction(undefined, action)} reload={() => {
      setBotAction(undefined, action);
      void bots.refetch();
    }} submit={async (name, avatar) => {
      if (action.kind === "delete") {
        await agentDaemon.remove(action.bot.id, scope);
        if (!isCurrentConnection(scope)) return;
        if (activeBotId.current === action.bot.id) setBotDrawerTab(undefined);
        forget(action.bot.id);
      } else {
        await cacheSavedBot(await agentDaemon.create(name, scope, avatar, currentSpace), true);
      }
      setBotAction(undefined, action);
    }} />}
  </ConversationLayout>;
}

function BotDialog({ action, scope, unconfiguredSettings, close, reload, submit }: {
  action: Exclude<BotAction, { kind: "rename" }>;
  scope: ConnectionScope;
  unconfiguredSettings: AgentSettings | undefined;
  close: () => void;
  reload: () => void;
  submit: (name: string, avatar: AgentBot["avatar"]) => Promise<void>;
}) {
  const { locale } = useDisplayLanguage();
  const [name, setName] = useState("");
  const avatarSupported = useBotAvatarSupport(scope);
  const [avatar, setAvatar] = useState(() => action.kind === "create" ? newAvatarDraft() : undefined);
  const nameRef = useRef<HTMLInputElement>(null);
  const deleting = action.kind === "delete";
  const providerRequired = action.kind === "create" ? unconfiguredSettings : undefined;
  const write = useMutationGuard();
  const saveMutation = useMutation({
    networkMode: "always",
    mutationFn: () => {
      const trimmed = name.trim();
      if (!deleting && !trimmed) throw new ProblemError({ code: "bot_name_required", field: "name" });
      return submit(trimmed, avatarSupported ? avatar : undefined);
    },
  });
  const busy = saveMutation.isPending;
  const error = saveMutation.isError ? problemFromError(saveMutation.error) : undefined;
  const nameProblem = problemField(error, "name", "bot-name");

  function save() {
    if (busy || providerRequired) return;
    void write.run(() => saveMutation.mutateAsync());
  }

  const cancel = () => { if (!busy && !write.isRunning()) close(); };
  const closeOnDismiss = (open: boolean) => { if (!open) cancel(); };
  const notice = error && <ProblemDisplay problem={error} actions={{ reload }} />;
  if (deleting) return <ConfirmDialog open finalFocus={action.returnFocus} onOpenChange={closeOnDismiss} disabled={busy} focusCancel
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
        <DialogTitle>{translate(locale, "conversation.nav.newBot")}</DialogTitle>
        <DialogDescription>{translate(locale, "conversation.nav.chooseBotName")}</DialogDescription>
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
            : <AvatarUpdateRequired />}
        </FieldGroup>
        <DialogFooter>
          <Button type="button" variant="outline" onClick={cancel} disabled={busy}>{translate(locale, "conversation.cancel")}</Button>
          <Button type="submit" disabled={busy || Boolean(providerRequired)}>
            {busy && <Spinner data-icon="inline-start" />}{translate(locale, "conversation.nav.createBot")}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
