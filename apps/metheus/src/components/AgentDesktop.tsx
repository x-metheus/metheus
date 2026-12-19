import type { AvatarFrame } from "@metheus/avatar";
import { useCallback, useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { replaceEqualDeep, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { BotIcon, PlusIcon, Trash2Icon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon, DaemonError, followConversationSync, subscribeProviderUnconfigured, type AgentBot, type AgentSettings, type DeviceNotification } from "../lib/agentDaemon.ts";
import {
  closeBotDetails, consumeNotificationTarget, openBotDetails, openSettings, restoreSelectedBot, selectBot, setBotAction, switchSpace, useAppUi, useNotificationTarget,
  useProviderStepSkipped, type BotAction,
} from "../lib/appUiStore.ts";
import { conversationFeed, receiveCredentialRequest, type ConversationFeed } from "../lib/conversationSession.ts";
import { useConversationPreviews } from "../lib/conversationPreviews.ts";
import { syncConversations } from "../lib/conversationSync.ts";
import type { CredentialRequest } from "../lib/credentialRequests.ts";
import {
  activeProtocolMismatch, clearProtocolMismatch, probeDaemonProtocol, ProtocolMismatch, subscribeProtocolMismatch,
} from "../lib/daemonProtocol.ts";
import { daemonQueries, refreshBotLibraries } from "../lib/daemonQueries.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { refreshDaemonUpdateConnection } from "../lib/daemonUpdates.ts";
import { composeDeviceNotification } from "../lib/deviceNotifications.ts";
import type { LibraryCitation } from "../lib/generated/daemonApi.ts";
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
import type { NavigationResult } from "./CollaborationCard.tsx";
import { AboutLink } from "./About.tsx";
import { AddService } from "./AddService.tsx";
import { AgentConversationView } from "./AgentConversation.tsx";
import { AgentBotNav } from "./AgentBotNav.tsx";
import { SidebarRenameStatus, useSidebarRename } from "./BotNavItem.tsx";
import { useBotLists } from "./useBotLists.ts";
import { AvatarUpdateRequired, BotAvatarPicker, newAvatarDraft, useBotAvatarSupport } from "./BotAvatarPicker.tsx";
import { BotDetails } from "./BotDetails.tsx";
import { BotDeletionStatus, refreshDeletions } from "./BotDeletionStatus.tsx";
import { BotEditFailures } from "./BotEditor.tsx";
import { ConfirmDialog } from "./ConfirmDialog.tsx";
import { BotShortcuts } from "./BotShortcuts.tsx";
import { ConversationLayout } from "./ConversationLayout.tsx";
import { TranscriptionApprovalProvider } from "./TranscriptionDialog.tsx";
import { ConversationTopChrome } from "./ConversationTopChrome.tsx";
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
    <BotDeletionStatus scope={scope} />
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
  const lists = useBotLists(scope, current => {
    if (!isCurrentConnection(scope)) return;
    const ids = new Set(current.map(({ id }) => id));
    for (const id of feeds.keys()) if (!ids.has(id)) feeds.delete(id);
    if (cacheAvailable) {
      removeCardDrafts((origin, id) => origin === baseUrl && !ids.has(id));
      void desktopTimelineCache.removeMissingBots(baseUrl, ids, () => isCurrentConnection(scope)).catch(error => {
        console.warn("Could not remove cached Conversations for missing Bots.", error);
      });
    }
  });
  const { bots, edits, spaceQuery: spaces, supported: placementSupported, refresh, visible, forgetBot } = lists;
  const selected = useAppUi(state => state.selectedBots[baseUrl]);
  useLayoutEffect(() => restoreSelectedBot(baseUrl), [baseUrl]);
  const [target, setTarget] = useState<{ scope: ConnectionScope; bot: string; messageId: string; citation?: LibraryCitation }>();
  const [missingBot, setMissingBot] = useState<DisplayProblem>();
  const [syncProblem, setSyncProblem] = useState<DisplayProblem>();
  const settings = useSettingsDialog();
  const settingsButton = useRef<HTMLButtonElement>(null);
  const [hints, showHints] = useState(false);
  const sidebarButton = useRef<HTMLButtonElement>(null);
  const detailsButton = useRef<HTMLButtonElement>(null);
  const firstBotButton = useRef<HTMLButtonElement>(null);
  const settingsReturnFocus = () => settingsButton.current?.getClientRects().length ? settingsButton.current : sidebarButton.current;
  const details = useAppUi(state => state.botDetails);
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
  const activeWorkspace = useRef<{ scope: ConnectionScope; botId: string | undefined } | null>(null);
  useLayoutEffect(() => {
    activeWorkspace.current = { scope, botId };
    setFallback(botId);
    return () => { activeWorkspace.current = null; };
  }, [scope, botId]);
  useLayoutEffect(() => {
    if (details.botId && bots.data && !bots.data.some(item => item.id === details.botId)) closeBotDetails(details);
  }, [details, bots.data]);
  const feed = bot && conversationFeed(feeds, bot.id);
  const botDialog = action?.kind === "rename" ? undefined : action;
  useEffect(() => {
    // A paired desktop or a list event can confirm removal before DELETE returns.
    if (botDialog?.kind === "delete" && bots.data && isCurrentConnection(scope) && !bots.data.some(item => item.id === botDialog.bot.id)) {
      setBotAction(undefined, botDialog);
    }
  }, [botDialog, bots.data, scope]);
  const { rows: previews, receive: receivePreviews, setUnread } = useConversationPreviews(scope, botId, cacheAvailable, settings.open || !!botDialog);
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
        previews: receivePreviews,
        refreshLibraries: change => refreshBotLibraries(queryClient, scope, change),
        refreshBots: event => {
          if (isCurrentConnection(scope)) void refresh(event);
          if (event !== "bot_profile_changed") void refreshDeletions(queryClient, scope);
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
  }, [feeds, queryClient, receivePreviews, refresh, scope]);

  const pendingNavigation = useRef<AbortController | null>(null);
  const cancelNavigation = useCallback(() => {
    pendingNavigation.current?.abort();
    pendingNavigation.current = null;
    // Paging to an already selected Bot is also part of the navigation intent.
    setTarget(undefined);
  }, []);
  const select = useCallback((id: string, messageId?: string, destination?: "overview" | "conversation", citation?: LibraryCitation) => {
    cancelNavigation();
    setMissingBot(undefined);
    if (messageId) setTarget({ scope, bot: id, messageId, ...(citation && { citation }) });
    selectBot(baseUrl, id, destination ?? (id === activeWorkspace.current?.botId ? "preserve" : "conversation"));
  }, [baseUrl, cancelNavigation, scope]);

  const selectAcrossSpaces = useCallback((bot: AgentBot, messageId?: string, destination?: "overview" | "conversation", citation?: LibraryCitation) => {
    const spaces = queryClient.getQueryData(daemonQueries.spaces(scope).queryKey);
    // useBotLists validates the selected Space when the first list arrives.
    if (placementSupported && !bot.pinned && (!bot.space || !spaces || spaces.some(space => space.id === bot.space))) switchSpace(baseUrl, bot.space);
    select(bot.id, messageId, destination, citation);
  }, [baseUrl, placementSupported, queryClient, scope, select]);

  const targetReached = useCallback((reached: { messageId: string }) => {
    setTarget(current => current === reached ? undefined : current);
  }, []);

  // Claim the selection before resolving it, even when the new target turns out to be missing.
  const navigate = useCallback(async (controller: AbortController, resolve: () => Promise<{
    bot: string; messageId: string | undefined; tasks?: boolean; citation?: LibraryCitation;
  } | undefined>): Promise<NavigationResult> => {
    cancelNavigation();
    pendingNavigation.current = controller;
    const target = await resolve().catch((error: unknown) => {
      if (error instanceof DaemonError && (error.code === "shell_daemon_unreachable" ||
        error.status === 408 || error.status === 429 || (error.status !== undefined && error.status >= 500))) {
        return { retryable: error.problem };
      }
    });
    if (pendingNavigation.current !== controller) return "unavailable";
    pendingNavigation.current = null;
    if (!target || controller.signal.aborted || activeWorkspace.current?.scope !== scope || !isCurrentConnection(scope)) return "unavailable";
    if ("retryable" in target) return target;
    const owner = queryClient.getQueryData(daemonQueries.bots(scope).queryKey)?.find(entry => entry.id === target.bot);
    if (!owner) return "unavailable";
    selectAcrossSpaces(owner, target.messageId, target.tasks ? "overview" : "conversation", target.citation);
    if (target.tasks) refreshTasks(target.bot);
    return "opened";
  }, [cancelNavigation, queryClient, scope, selectAcrossSpaces, refreshTasks]);

  const notificationTarget = useNotificationTarget(scope);
  useEffect(() => {
    if (!notificationTarget || !isCurrentConnection(scope) || !consumeNotificationTarget(notificationTarget)) return;
    void navigate(new AbortController(), async () => {
      const { bot, destination, requestId } = notificationTarget.target;
      // A queued activation can arrive on mount. Let Strict Mode reconnect the list observers first.
      await Promise.resolve().then(() => refresh());
      const tasks = destination === "scheduled_tasks";
      return { bot, tasks, messageId: !tasks && requestId ? `credential-request-${requestId}` : undefined };
    });
  }, [notificationTarget, scope, navigate, refresh]);

  const forget = useCallback((id: string, problem?: DisplayProblem) => {
    setMissingBot(problem);
    feeds.delete(id);
    if (cacheAvailable && isCurrentConnection(scope)) {
      removeCardDrafts((origin, botId) => origin === baseUrl && botId === id);
      void desktopTimelineCache.remove(baseUrl, id).catch(error => {
        console.warn("Could not remove the Bot's cached Conversation.", error);
      });
    }
    forgetBot(id);
  }, [baseUrl, cacheAvailable, feeds, forgetBot, scope]);

  const create = () => { if (!unconfiguredSettings) setBotAction({ kind: "create" }); };

  const rename = useSidebarRename(action?.kind === "rename" ? action : undefined, lists);
  function openDetails(tab?: typeof details.tab) {
    if (!bot) return;
    cancelNavigation();
    openBotDetails(bot.id, tab);
  }
  const navigation = {
    lists, select, credentialRequests, rename,
    switchSpace: (id: string | undefined) => {
      cancelNavigation();
      switchSpace(baseUrl, id);
    },
  };
  return <TranscriptionApprovalProvider><ConversationLayout sidebar={<AgentBotNav {...navigation} scope={scope} selectAcrossSpaces={selectAcrossSpaces} hints={hints} selected={botId} avatarFrame={avatarFrame}
      previews={previews} setUnread={setUnread} feeds={feeds} createDisabled={unconfiguredSettings !== undefined}
      settingsButton={settingsButton} settingsOpen={settings.open} showSettings={() => openSettings("general", settingsReturnFocus)} create={create} />}
    details={bot && <BotDetails key={bot.id} edits={edits} renamingInSidebar={rename?.bot.id === bot.id} details={details} openDetails={openDetails} trigger={detailsButton} scope={scope} bot={bot} avatarFrame={avatarFrame} reload={lists.reload}
      save={patch => lists.saveBot(bot.id, patch)} />}
    content={<div className="flex min-w-0 flex-1 flex-col">
        <div className="flex flex-col empty:hidden max-md:titlebar-overlay:pt-12">
          {pairingProblem}
          {shellProblems}
          {notificationProblem && <ProblemDisplay problem={notificationProblem} />}
          {rename && <SidebarRenameStatus rename={rename} />}
          <BotEditFailures edits={edits} bots={bots.data} details={details.botId} rename={rename?.bot.id} />
          {missingBot && <ProblemDisplay problem={missingBot} />}
          <BotDeletionStatus scope={scope} />
          {placementSupported && spaces.isError && <ProblemDisplay problem={problemFromError(spaces.error)} actions={{ retry: () => void spaces.refetch() }} />}
          {syncProblem && <ProblemDisplay problem={syncProblem} />}
        </div>
        <div className="relative min-h-0 flex-1">
          <ConversationTopChrome bot={bot} avatarFrame={avatarFrame} sidebarButton={sidebarButton} detailsButton={detailsButton} openDetails={openDetails} />
          {bot && feed ? <AgentConversationView key={bot.id} bot={bot} bots={bots.data} scope={scope} feed={feed} cache={cache}
            onCollaboration={(controller, card, citation) => navigate(controller, async () => {
              const origin = activeWorkspace.current;
              const peer = card.direction === "outgoing" ? card.recipient : card.sender;
              const current = () => !controller.signal.aborted && isCurrentConnection(scope) && origin === activeWorkspace.current &&
                origin?.botId === bot.id && !card.referencesUnavailable && feed.collaborations.get(card.id)?.collaboration === card;
              if (!current() || card.deadline === null || peer === bot.id || (citation && citation.botId !== peer)) return;
              const link = await agentDaemon.collaborationDestination(bot.id, card.id, controller.signal, scope);
              if (!current() || link.id !== card.id || link.botId !== peer || link.messageId !== null) return;
              return { bot: peer, messageId: `collaboration-${card.id}`, ...(citation && { citation }) };
            })}
            onSource={(controller, message, link) => navigate(controller, async () => {
              const origin = activeWorkspace.current;
              const matches = (source: typeof link) => source.id === link.id && source.botId === link.botId && source.messageId === link.messageId;
              const linked = () => !controller.signal.aborted && isCurrentConnection(scope) && origin === activeWorkspace.current &&
                origin?.botId === bot.id && feed.messages.get(message)?.sourceLinks?.some(matches);
              if (!linked() || link.botId === bot.id) return;
              const current = await agentDaemon.sourceLink(bot.id, message, link.id, controller.signal, scope);
              if (!linked() || !matches(current)) return;
              return { bot: current.botId, messageId: current.messageId?.toString() };
            }).then(result => result === "opened")}
            unconfiguredSettings={unconfiguredSettings} onMissing={forget} onScheduledTasksChanged={refreshTasks}
            onBotChanged={updateBotProfile} onAvatar={updateAvatar} target={target?.scope === scope && target.bot === bot.id ? target : undefined} onTargetReached={targetReached} /> :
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
      </div>}>
    {/* The mobile sheet unmounts its contents between visits. */}
    <BotShortcuts macos={macos} showHints={showHints} {...navigation} />
    <SettingsDialog scope={scope} local={local} settings={settings} returnFocus={settingsReturnFocus} />
    {botDialog && <BotDialog key={botDialog.kind === "create" ? "create" : `${botDialog.kind}:${botDialog.bot.id}`}
      action={botDialog} scope={scope} unconfiguredSettings={unconfiguredSettings} close={() => setBotAction(undefined, botDialog)} reload={() => {
      setBotAction(undefined, botDialog);
      void bots.refetch();
    }} submit={async (name, avatar) => {
      if (botDialog.kind === "delete") {
        const id = botDialog.bot.id;
        try {
          await agentDaemon.remove(id, scope);
        } catch (error) {
          if (!isCurrentConnection(scope)) return;
          // A dropped response (or a repeated DELETE returning 404) says
          // nothing about the commit. Reconcile without resubmitting it.
          const current = await agentDaemon.bots(undefined, scope);
          if (!Array.isArray(current) || current.some(item => !item?.id)) throw error;
          if (current.some(item => item.id === id)) throw new DeletionFailed();
        }
        if (!isCurrentConnection(scope)) return;
        void refreshDeletions(queryClient, scope, id);
        forget(id);
      } else {
        const created = await lists.createBot(name, avatar);
        if (created) select(created.id);
      }
      setBotAction(undefined, botDialog);
    }} />}
  </ConversationLayout></TranscriptionApprovalProvider>;
}

class DeletionFailed extends Error {}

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
    {error && <Alert variant="destructive"><AlertDescription>
      {translate(locale, saveMutation.error instanceof DeletionFailed ? "conversation.nav.deleteFailed" : "conversation.nav.cleanupUnknown")}
    </AlertDescription></Alert>}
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
