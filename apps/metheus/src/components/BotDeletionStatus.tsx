import { useSyncExternalStore } from "react";
import { useMutation, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { agentDaemon } from "../lib/agentDaemon.ts";
import { daemonSupportsProtocol, subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import type { PendingDeletion } from "../lib/generated/daemonApi.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { isCurrentConnection } from "../lib/pairing.ts";

// The QueryClient belongs to one connection. Keep this outside the selected
// Conversation so a second desktop or an empty workspace can finish cleanup.
const queryKey = ["bot-deletions"] as const;
type Status = { pending: PendingDeletion[]; complete: boolean };

export function refreshDeletions(client: QueryClient, scope: ConnectionScope, committed?: string) {
  if (!isCurrentConnection(scope) || !daemonSupportsProtocol(scope, 20)) return;
  // A request started before the commit could still report an empty list.
  void client.cancelQueries({ queryKey }, { silent: true });
  if (committed) client.setQueryData<Status>(queryKey, previous => ({
    pending: previous?.pending.some(row => row.bot === committed) ? previous.pending
      : [...previous?.pending ?? [], { bot: committed, state: "cleaning" }],
    complete: false,
  }));
  return client.invalidateQueries({ queryKey });
}

export function BotDeletionStatus({ scope }: { scope: ConnectionScope }) {
  const { locale } = useDisplayLanguage();
  const client = useQueryClient();
  const supported = useSyncExternalStore(subscribeDaemonHealthProtocol, () => daemonSupportsProtocol(scope, 20));
  const status = useQuery({
    queryKey, enabled: supported, retry: false,
    queryFn: async ({ signal }): Promise<Status> => {
      const pending = await agentDaemon.pendingDeletions(signal, scope);
      const previous = client.getQueryData<Status>(queryKey);
      return { pending, complete: !pending.length && Boolean(previous?.pending.length || previous?.complete) };
    },
    refetchInterval: query => query.state.data?.pending.some(row => row.state === "cleaning") ? 1000
      : query.state.error || query.state.data?.pending.length ? 5000 : false,
  });
  const failed = status.data?.pending.filter(row => row.state === "failed") ?? [];
  const retry = useMutation({
    networkMode: "always",
    mutationFn: () => Promise.all(failed.map(row => agentDaemon.retryDeletion(row.bot, scope))),
    // A lost response does not mean the daemon rejected the request.
    onSettled: () => refreshDeletions(client, scope),
  });
  if (!supported || !status.isError && !status.data?.pending.length && !status.data?.complete) return null;
  const error = status.isError || failed.length > 0;
  const message = status.isError ? "conversation.nav.cleanupUnknown" : failed.length ? "conversation.nav.cleanupFailed"
    : status.data?.complete ? "conversation.nav.cleanupComplete" : "conversation.nav.cleaning";
  const label = translate(locale, status.isError ? "conversation.nav.checkCleanup" : "conversation.nav.retryCleanup");
  return <Alert role={error ? "alert" : "status"} variant={error ? "destructive" : "default"}>
    <AlertDescription className="flex flex-wrap items-center justify-between gap-2">
      {translate(locale, message)}
      {error ? <Button variant="outline" size="sm" disabled={retry.isPending || status.isFetching} aria-label={label}
        onClick={() => status.isError ? void status.refetch() : retry.mutate()}>{label}</Button>
        : status.data?.complete && <Button variant="ghost" size="sm" aria-label={translate(locale, "conversation.close")}
          onClick={() => client.setQueryData<Status>(queryKey, { pending: [], complete: false })}>{translate(locale, "conversation.close")}</Button>}
    </AlertDescription>
  </Alert>;
}
