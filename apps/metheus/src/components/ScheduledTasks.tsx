import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { XIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { agentDaemon, DaemonError, type ScheduledTask, type ScheduleRecurrence, type WebhookSetup } from "../lib/agentDaemon.ts";
import type { ConnectionGeneration, ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../lib/i18n/locale.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError } from "../lib/problems.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export const scheduledTasksKey = (baseUrl: string, botId: string) => ["scheduled-tasks", baseUrl, botId];

export function ScheduledTasks({ baseUrl, connectionGeneration = "0", botId, close }: {
  baseUrl: string;
  connectionGeneration?: ConnectionGeneration;
  botId: string;
  close: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const queryClient = useQueryClient();
  const scope: ConnectionScope = { expectedOrigin: baseUrl, connectionGeneration };
  const queryKey = scheduledTasksKey(baseUrl, botId);
  const plans = useQuery({ queryKey, queryFn: ({ signal }) => agentDaemon.scheduledTasks(botId, signal, scope) });
  const update = useMutation({
    mutationFn: async ({ id, enabled }: { id: string; enabled?: boolean }) => {
      if (enabled !== undefined) {
        await agentDaemon.toggleScheduledTask(botId, id, enabled, scope);
        return;
      }
      try {
        await agentDaemon.deleteScheduledTask(botId, id, scope);
      } catch (cause) {
        // The task can disappear after the drawer renders its controls.
        if (!(cause instanceof DaemonError && cause.code === "scheduled_task_not_found")) throw cause;
      }
    },
    onSettled: () => queryClient.invalidateQueries({ queryKey }),
  });

  const error = plans.error ?? update.error;

  return <aside id="scheduled-tasks" aria-labelledby="scheduled-tasks-title"
    className="flex w-72 max-w-[52%] shrink-0 flex-col border-l bg-background">
    <div className="flex items-center justify-between gap-2 border-b px-3 py-2 sm:px-4">
      <h2 id="scheduled-tasks-title" className="text-sm font-semibold">{translate(locale, "scheduledTasks.title")}</h2>
      <Button variant="ghost" size="icon-sm" aria-label={translate(locale, "scheduledTasks.close")} onClick={close}><XIcon /></Button>
    </div>
    <div className="min-h-0 flex-1 overflow-auto p-3 sm:p-4">
      {plans.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
        <Spinner aria-hidden /> {translate(locale, "scheduledTasks.loading")}
      </p>}
      {error && <ProblemDisplay className="mb-3" problem={problemFromError(error)}
        actions={{
          ...(plans.isError ? { retry: () => void plans.refetch() } : {}),
          reload: () => { update.reset(); void plans.refetch(); },
        }} busy={plans.isFetching} />}
      {plans.data?.length === 0 && <p className="text-sm text-muted-foreground">{translate(locale, "scheduledTasks.empty")}</p>}
      {!!plans.data?.length && <ul className="flex flex-col gap-3">
        {plans.data.map(plan => {
          const ongoing = Boolean(plan.recurrence || plan.trigger);
          const removeAction = ongoing ? "delete" : "cancel";
          return <li key={plan.id} className="flex flex-col items-start gap-1 rounded-md border p-3">
            <h3 className="w-full wrap-break-word text-sm font-medium">{plan.name}</h3>
            <TriggerDetails plan={plan} locale={locale} />
            {plan.trigger?.kind === "webhook" && <WebhookDetails scope={scope} botId={botId} taskId={plan.id} locale={locale}
              reload={() => void plans.refetch()} />}
            {plan.running && <p className="text-xs text-muted-foreground">{translate(locale, "scheduledTasks.running")}</p>}
            {ongoing && <div className="mt-2 flex w-full items-center justify-between gap-2">
              <label className="text-xs" htmlFor={`schedule-${plan.id}`}>
                {translate(locale, plan.enabled ? "scheduledTasks.enabled" : "scheduledTasks.disabled")}
              </label>
              <Switch size="sm" id={`schedule-${plan.id}`} aria-label={translate(locale, "scheduledTasks.enableTask", { name: plan.name })}
                checked={plan.enabled === true} disabled={update.isPending}
                onCheckedChange={enabled => update.mutate({ id: plan.id, enabled })} />
            </div>}
            <Button size="sm" variant="outline" className="mt-2"
              aria-label={translate(locale, `scheduledTasks.${removeAction}Task`, { name: plan.name })}
              disabled={update.isPending} onClick={() => update.mutate({ id: plan.id })}>
              {update.isPending && update.variables.id === plan.id && update.variables.enabled === undefined &&
                <Spinner data-icon="inline-start" aria-label={translate(locale, "scheduledTasks.updating")} />}
              {translate(locale, `scheduledTasks.${removeAction}`)}
            </Button>
          </li>;
        })}
      </ul>}
    </div>
  </aside>;
}

function TriggerDetails({ plan, locale }: { plan: ScheduledTask; locale: Locale }) {
  if (plan.trigger?.kind === "file_change") {
    return <p className="w-full wrap-break-word text-xs text-muted-foreground">
      {translate(locale, "scheduledTasks.fileChange")}<br /><span className="font-mono">{plan.trigger.path}</span>
    </p>;
  }
  if (plan.trigger?.kind === "webhook") {
    return <p className="text-xs text-muted-foreground">{translate(locale, "scheduledTasks.webhook")}</p>;
  }
  if (plan.trigger?.kind === "mcp_resource") {
    return <p className="w-full wrap-break-word text-xs text-muted-foreground">
      {translate(locale, "scheduledTasks.mcpResource")}<br /><span className="font-mono">{plan.trigger.uri}</span>
    </p>;
  }
  return <>
    {plan.recurrence && <p className="text-xs text-muted-foreground">{formatRecurrence(plan.recurrence, locale)}</p>}
    {plan.timeZone && (plan.nextOccurrence === null ? <p className="text-xs text-muted-foreground">{plan.timeZone}</p> : <>
      {(!plan.running || plan.recurrence) && <p className="text-xs text-muted-foreground">
        {translate(locale, "scheduledTasks.nextOccurrence")}
      </p>}
      <TaskTime occurrence={plan.nextOccurrence} zone={plan.timeZone} locale={locale} />
    </>)}
  </>;
}

function WebhookDetails({ scope, botId, taskId, locale, reload }: {
  scope: ConnectionScope; botId: string; taskId: string; locale: Locale; reload: () => void;
}) {
  const [setup, setSetup] = useState<WebhookSetup | "loading" | null>(null);
  const [problem, setProblem] = useState<DisplayProblem>();
  const visible = setup !== null && typeof setup === "object";
  const detailsId = `webhook-${taskId}`;
  async function toggleSetup() {
    if (visible) {
      setSetup(null);
      return;
    }
    setProblem(undefined);
    setSetup("loading");
    try {
      setSetup(await agentDaemon.webhookSetup(scope, botId, taskId));
    } catch (error) {
      setSetup(null);
      setProblem(problemFromError(error));
    }
  }
  return <div className="flex w-full flex-col items-start gap-2">
    <Button size="xs" variant="outline" onClick={() => void toggleSetup()}
      disabled={setup === "loading"} aria-expanded={visible} aria-controls={detailsId}>
      {setup === "loading" && <Spinner data-icon="inline-start" aria-label={translate(locale, "scheduledTasks.loadingWebhookSetup")} />}
      {translate(locale, visible ? "scheduledTasks.hideWebhookSetup" : "scheduledTasks.showWebhookSetup")}
    </Button>
    {problem && <ProblemDisplay problem={problem} actions={{
      retry: () => void toggleSetup(),
      reload: () => { setProblem(undefined); reload(); },
    }} />}
    <div id={detailsId} className="w-full" hidden={!visible}>
      {visible && <dl className="flex flex-col gap-2 text-xs">
        <div>
          <dt className="text-muted-foreground">{translate(locale, "scheduledTasks.webhookPostUrl")}</dt>
          <dd><code className="select-all wrap-anywhere">{scope.expectedOrigin}{setup.path}</code></dd>
        </div>
        <div>
          <dt className="text-muted-foreground">{translate(locale, "scheduledTasks.webhookAuthorizationHeader")}</dt>
          <dd><code className="select-all wrap-anywhere">Bearer {setup.token}</code></dd>
        </div>
        <div>
          <dt className="text-muted-foreground">{translate(locale, "scheduledTasks.webhookContentTypeHeader")}</dt>
          <dd><code className="select-all wrap-anywhere">application/json</code></dd>
        </div>
      </dl>}
    </div>
  </div>;
}

function formatWallTime(time: string, locale: Locale) {
  // Use a UTC anchor to format the clock time without shifting it to another time zone.
  const date = new Date(`2000-01-01T${time}Z`);
  if (!Number.isFinite(date.getTime())) return time;
  return new Intl.DateTimeFormat(locale, {
    hour: "numeric", minute: "numeric", second: time.length > 5 ? "numeric" : undefined, timeZone: "UTC",
  }).format(date);
}

function formatRecurrence(rule: ScheduleRecurrence, locale: Locale) {
  switch (rule.kind) {
    case "daily":
      return translate(locale, "scheduledTasks.daily", { time: formatWallTime(rule.time, locale) });
    case "weekdays": {
      const weekday = new Intl.DateTimeFormat(locale, { weekday: "short", timeZone: "UTC" });
      // January 1, 2024 was a Monday, matching the schedule's ISO weekday numbers.
      const names = [1, 2, 3, 4, 5, 6, 7].filter(day => rule.days.includes(day))
        .map(day => weekday.format(Date.UTC(2024, 0, day)));
      return translate(locale, "scheduledTasks.weekdays", {
        days: new Intl.ListFormat(locale).format(names), time: formatWallTime(rule.time, locale),
      });
    }
    case "monthly":
      return translate(locale, "scheduledTasks.monthly", {
        day: new Intl.NumberFormat(locale).format(rule.day), time: formatWallTime(rule.time, locale),
      });
    case "interval": {
      const [value, unit] = rule.seconds % 3600 === 0 ? [rule.seconds / 3600, "hour"] as const
        : rule.seconds % 60 === 0 ? [rule.seconds / 60, "minute"] as const : [rule.seconds, "second"] as const;
      const plural = new Intl.PluralRules(locale).select(value) === "one" ? "one" : "other";
      return translate(locale, `scheduledTasks.interval.${unit}.${plural}`, { count: new Intl.NumberFormat(locale).format(value) });
    }
  }
}

function TaskTime({ occurrence, zone, locale }: { occurrence: number; zone: string; locale: Locale }) {
  const date = new Date(occurrence * 1000);
  const format = (timeZone: string) => new Intl.DateTimeFormat(locale, {
    dateStyle: "medium", timeStyle: "long", timeZone,
  }).format(date);
  let formatted: string;
  try {
    formatted = format(zone);
  } catch {
    // Older desktop WebViews can have an older IANA database than the daemon.
    formatted = format("UTC");
  }
  return <time dateTime={date.toISOString()} className="wrap-break-word text-xs">
    {formatted}<br /><span className="text-muted-foreground">{zone}</span>
  </time>;
}
