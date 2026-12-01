import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { CircleAlertIcon, XIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { agentDaemon, DaemonError, type ScheduledTask, type ScheduleRecurrence, type WebhookSetup } from "../lib/agentDaemon.ts";

export const scheduledTasksKey = (baseUrl: string, botId: string) => ["scheduled-tasks", baseUrl, botId];

export function ScheduledTasks({ baseUrl, botId, close }: {
  baseUrl: string;
  botId: string;
  close: () => void;
}) {
  const queryClient = useQueryClient();
  const queryKey = scheduledTasksKey(baseUrl, botId);
  const plans = useQuery({ queryKey, queryFn: ({ signal }) => agentDaemon.scheduledTasks(botId, signal) });
  const update = useMutation({
    mutationFn: async ({ id, enabled }: { id: string; enabled?: boolean }) => {
      if (enabled !== undefined) {
        await agentDaemon.toggleScheduledTask(botId, id, enabled);
        return;
      }
      try {
        await agentDaemon.deleteScheduledTask(botId, id);
      } catch (cause) {
        // The task can disappear after the drawer renders its controls.
        if (!(cause instanceof DaemonError && cause.status === 404)) throw cause;
      }
    },
    onSettled: () => queryClient.invalidateQueries({ queryKey }),
  });

  return <aside id="scheduled-tasks" aria-labelledby="scheduled-tasks-title"
    className="flex w-72 max-w-[52%] shrink-0 flex-col border-l bg-background">
    <div className="flex items-center justify-between gap-2 border-b px-3 py-2 sm:px-4">
      <h2 id="scheduled-tasks-title" className="text-sm font-semibold">Scheduled Tasks</h2>
      <Button variant="ghost" size="icon-sm" aria-label="Close Scheduled Tasks" onClick={close}><XIcon /></Button>
    </div>
    <div className="min-h-0 flex-1 overflow-auto p-3 sm:p-4">
      {plans.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> Loading tasks…</p>}
      {(plans.isError || update.isError) && <Alert variant="destructive" className="mb-3">
        <CircleAlertIcon />
        <AlertDescription>{plans.isError ? "Could not load Scheduled Tasks." : "Could not update the Scheduled Task."}</AlertDescription>
      </Alert>}
      {plans.isError && <Button size="sm" variant="outline" onClick={() => void plans.refetch()}>Try again</Button>}
      {plans.data?.length === 0 && <p className="text-sm text-muted-foreground">No scheduled tasks. Ask this Bot in chat to schedule work.</p>}
      {!!plans.data?.length && <ul className="flex flex-col gap-3">
        {plans.data.map(plan => {
          const ongoing = Boolean(plan.recurrence || plan.trigger);
          const removeLabel = ongoing ? "Delete" : "Cancel";
          return <li key={plan.id} className="flex flex-col items-start gap-1 rounded-md border p-3">
            <h3 className="w-full wrap-break-word text-sm font-medium">{plan.name}</h3>
            <TriggerDetails plan={plan} />
            {plan.trigger?.kind === "webhook" && <WebhookDetails baseUrl={baseUrl} botId={botId} taskId={plan.id} />}
            {plan.running && <p className="text-xs text-muted-foreground">Running</p>}
            {ongoing && <div className="mt-2 flex w-full items-center justify-between gap-2">
              <label className="text-xs" htmlFor={`schedule-${plan.id}`}>{plan.enabled ? "Enabled" : "Disabled"}</label>
              <Switch size="sm" id={`schedule-${plan.id}`} aria-label={`Enable ${plan.name}`}
                checked={plan.enabled === true} disabled={update.isPending}
                onCheckedChange={enabled => update.mutate({ id: plan.id, enabled })} />
            </div>}
            <Button size="sm" variant="outline" className="mt-2" aria-label={`${removeLabel} ${plan.name}`}
              disabled={update.isPending} onClick={() => update.mutate({ id: plan.id })}>
              {update.isPending && update.variables.id === plan.id && update.variables.enabled === undefined &&
                <Spinner data-icon="inline-start" />}
              {removeLabel}
            </Button>
          </li>;
        })}
      </ul>}
    </div>
  </aside>;
}

function TriggerDetails({ plan }: { plan: ScheduledTask }) {
  if (plan.trigger?.kind === "file_change") {
    return <p className="w-full wrap-break-word text-xs text-muted-foreground">
      When a workspace file changes<br /><span className="font-mono">{plan.trigger.path}</span>
    </p>;
  }
  if (plan.trigger?.kind === "webhook") {
    return <p className="text-xs text-muted-foreground">When a webhook arrives</p>;
  }
  if (plan.trigger?.kind === "mcp_resource") {
    return <p className="w-full wrap-break-word text-xs text-muted-foreground">
      When an MCP resource updates<br /><span className="font-mono">{plan.trigger.uri}</span>
    </p>;
  }
  return <>
    {plan.recurrence && <p className="text-xs text-muted-foreground">{formatRecurrence(plan.recurrence)}</p>}
    {plan.timeZone && (plan.nextOccurrence === null ? <p className="text-xs text-muted-foreground">{plan.timeZone}</p> : <>
      {(!plan.running || plan.recurrence) && <p className="text-xs text-muted-foreground">Next occurrence</p>}
      <TaskTime occurrence={plan.nextOccurrence} zone={plan.timeZone} />
    </>)}
  </>;
}

function WebhookDetails({ baseUrl, botId, taskId }: { baseUrl: string; botId: string; taskId: string }) {
  const [setup, setSetup] = useState<WebhookSetup | "loading" | "error" | null>(null);
  const visible = setup !== null && typeof setup === "object";
  const detailsId = `webhook-${taskId}`;
  async function toggleSetup() {
    if (visible) {
      setSetup(null);
      return;
    }
    setSetup("loading");
    try {
      setSetup(await agentDaemon.webhookSetup(baseUrl, botId, taskId));
    } catch {
      setSetup("error");
    }
  }
  return <div className="flex w-full flex-col items-start gap-2">
    <Button size="xs" variant="outline" onClick={() => void toggleSetup()}
      disabled={setup === "loading"} aria-expanded={visible} aria-controls={detailsId}>
      {setup === "loading" && <Spinner data-icon="inline-start" />}
      {visible ? "Hide webhook setup" : "Webhook setup"}
    </Button>
    {setup === "error" && <Alert variant="destructive">
      <AlertDescription>Could not load webhook setup.</AlertDescription>
    </Alert>}
    <div id={detailsId} className="w-full" hidden={!visible}>
      {visible && <dl className="flex flex-col gap-2 text-xs">
        <div>
          <dt className="text-muted-foreground">POST URL</dt>
          <dd><code className="select-all wrap-anywhere">{baseUrl}{setup.path}</code></dd>
        </div>
        <div>
          <dt className="text-muted-foreground">Authorization header</dt>
          <dd><code className="select-all wrap-anywhere">Bearer {setup.token}</code></dd>
        </div>
        <div>
          <dt className="text-muted-foreground">Content-Type header</dt>
          <dd><code className="select-all wrap-anywhere">application/json</code></dd>
        </div>
      </dl>}
    </div>
  </div>;
}

const weekdays = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

function formatRecurrence(rule: ScheduleRecurrence) {
  switch (rule.kind) {
    case "daily": return `Daily at ${rule.time}`;
    case "weekdays": return `${weekdays.filter((_, index) => rule.days.includes(index + 1)).join(", ")} at ${rule.time}`;
    case "monthly": return `Day ${rule.day} of the month at ${rule.time}`;
    case "interval": {
      const [value, unit] = rule.seconds % 3600 === 0 ? [rule.seconds / 3600, "hour"]
        : rule.seconds % 60 === 0 ? [rule.seconds / 60, "minute"] : [rule.seconds, "second"];
      return `Every ${new Intl.NumberFormat(undefined, { style: "unit", unit, unitDisplay: "long" }).format(value)}`;
    }
  }
}

function TaskTime({ occurrence, zone }: { occurrence: number; zone: string }) {
  const date = new Date(occurrence * 1000);
  let local: string;
  try {
    local = new Intl.DateTimeFormat(undefined, {
      dateStyle: "medium", timeStyle: "long", timeZone: zone,
    }).format(date);
  } catch {
    // Older desktop WebViews can have an older IANA database than the daemon.
    local = date.toUTCString();
  }
  return <time dateTime={date.toISOString()} className="wrap-break-word text-xs">
    {local}<br /><span className="text-muted-foreground">{zone}</span>
  </time>;
}
