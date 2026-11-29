import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleAlertIcon, XIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon, DaemonError, type ScheduledTask } from "../lib/agentDaemon.ts";

export const scheduledTasksKey = (baseUrl: string, botId: string) => ["scheduled-tasks", baseUrl, botId];

export function ScheduledTasks({ baseUrl, botId, close }: {
  baseUrl: string;
  botId: string;
  close: () => void;
}) {
  const queryClient = useQueryClient();
  const queryKey = scheduledTasksKey(baseUrl, botId);
  const plans = useQuery({ queryKey, queryFn: ({ signal }) => agentDaemon.scheduledTasks(botId, signal) });
  const cancellation = useMutation({
    mutationFn: async (id: string) => {
      try {
        await agentDaemon.cancelScheduledTask(botId, id);
      } catch (cause) {
        // A Run can settle after the drawer renders its cancel button.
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
      {(plans.isError || cancellation.isError) && <Alert variant="destructive" className="mb-3">
        <CircleAlertIcon />
        <AlertDescription>{plans.isError ? "Could not load Scheduled Tasks." : "Could not cancel the Scheduled Task."}</AlertDescription>
      </Alert>}
      {plans.isError && <Button size="sm" variant="outline" onClick={() => void plans.refetch()}>Try again</Button>}
      {plans.data?.length === 0 && <p className="text-sm text-muted-foreground">No scheduled tasks. Ask this Bot in chat to run a task later.</p>}
      {!!plans.data?.length && <ul className="flex flex-col gap-3">
        {plans.data.map(plan => <li key={plan.id} className="flex flex-col items-start gap-1 rounded-md border p-3">
          <h3 className="w-full wrap-break-word text-sm font-medium">{plan.name}</h3>
          <p className="text-xs text-muted-foreground">{plan.running ? "Running" : "Next occurrence"}</p>
          <TaskTime plan={plan} />
          <Button size="sm" variant="outline" className="mt-2" aria-label={`Cancel ${plan.name}`}
            disabled={cancellation.isPending} onClick={() => cancellation.mutate(plan.id)}>
            {cancellation.isPending && cancellation.variables === plan.id && <Spinner data-icon="inline-start" />}
            Cancel
          </Button>
        </li>)}
      </ul>}
    </div>
  </aside>;
}

function TaskTime({ plan }: { plan: ScheduledTask }) {
  const date = new Date(plan.nextOccurrence * 1000);
  let local: string;
  try {
    local = new Intl.DateTimeFormat(undefined, {
      dateStyle: "medium", timeStyle: "long", timeZone: plan.timeZone,
    }).format(date);
  } catch {
    // Older desktop WebViews can have an older IANA database than the daemon.
    local = date.toUTCString();
  }
  return <time dateTime={date.toISOString()} className="wrap-break-word text-xs">
    {local}<br /><span className="text-muted-foreground">{plan.timeZone}</span>
  </time>;
}
