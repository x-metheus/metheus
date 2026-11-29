import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleAlertIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Spinner } from "@/components/ui/spinner";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { agentDaemon, type BotPermissionSettings } from "../../lib/agentDaemon.ts";

type Draft = {
  mode: BotPermissionSettings["mode"];
  alwaysAsk: string;
  allowWithoutAsking: string;
};

export function BotPermissions({ baseUrl }: { baseUrl: string }) {
  const client = useQueryClient();
  const key = ["bot-permissions", baseUrl];
  const permissions = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => agentDaemon.botPermissions(signal),
  });
  const [draft, setDraft] = useState<Draft>();
  const save = useMutation({
    mutationFn: agentDaemon.saveBotPermissions,
    onSuccess: saved => {
      client.setQueryData(key, saved);
      setDraft(undefined);
    },
  });
  const current = draft ?? (permissions.data && {
    mode: permissions.data.mode,
    alwaysAsk: permissions.data.alwaysAsk.join("\n"),
    allowWithoutAsking: permissions.data.allowWithoutAsking.join("\n"),
  });
  const error = save.error ?? permissions.error;

  function change(value: Draft) {
    save.reset();
    setDraft(value);
  }

  return <section aria-labelledby="settings-bot" className="flex flex-col gap-4">
    <h2 id="settings-bot" className="text-lg font-semibold tracking-tight">Bot</h2>
    <h3 id="bot-permissions" className="font-medium">Permissions</h3>
    {permissions.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
      <Spinner /> Loading Bot permissions…
    </p>}
    {error && <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>{error.message}</AlertDescription></Alert>}
    {current && <form aria-labelledby="bot-permissions" className="flex flex-col items-start gap-4" onSubmit={event => {
      event.preventDefault();
      if (!draft || save.isPending) return;
      save.mutate({
        mode: draft.mode,
        alwaysAsk: draft.alwaysAsk.split("\n").map(rule => rule.trim()).filter(Boolean),
        allowWithoutAsking: draft.allowWithoutAsking.split("\n").map(rule => rule.trim()).filter(Boolean),
      });
    }}>
      <FieldGroup>
        <Field data-disabled={save.isPending}>
          <FieldLabel id="bot-approval-mode">Daemon-host tools</FieldLabel>
          <ToggleGroup aria-labelledby="bot-approval-mode" size="sm" variant="outline" spacing={0}
            value={[current.mode]} disabled={save.isPending} onValueChange={([mode]) => {
              if (mode === "automatic_review" || mode === "run_all") change({ ...current, mode });
            }}>
            <ToggleGroupItem value="automatic_review">Automatic review</ToggleGroupItem>
            <ToggleGroupItem value="run_all">Run all</ToggleGroupItem>
          </ToggleGroup>
          <FieldDescription>{current.mode === "automatic_review"
            ? "Review the rules before running a tool. Ask in Chat when a decision is needed."
            : "Run authenticated Daemon-host calls without asking. Shell commands use the Daemon account’s OS permissions."}</FieldDescription>
        </Field>
        <Field data-disabled={save.isPending}>
          <FieldLabel htmlFor="rules-always-ask">Always ask</FieldLabel>
          <Textarea id="rules-always-ask" aria-describedby="rules-always-ask-help" value={current.alwaysAsk}
            onChange={event => change({ ...current, alwaysAsk: event.target.value })} disabled={save.isPending} rows={3} />
          <FieldDescription id="rules-always-ask-help">Enter one natural-language rule per line.</FieldDescription>
        </Field>
        <Field data-disabled={save.isPending}>
          <FieldLabel htmlFor="rules-allow">Allow without asking</FieldLabel>
          <Textarea id="rules-allow" aria-describedby="rules-allow-help" value={current.allowWithoutAsking}
            onChange={event => change({ ...current, allowWithoutAsking: event.target.value })} disabled={save.isPending} rows={3} />
          <FieldDescription id="rules-allow-help">Enter one natural-language rule per line.</FieldDescription>
        </Field>
      </FieldGroup>
      <div className="flex items-center gap-3">
        <Button type="submit" size="sm" disabled={!draft || save.isPending}>
          {save.isPending && <Spinner data-icon="inline-start" />} Save permissions
        </Button>
        {save.isSuccess && <span role="status" className="text-sm text-muted-foreground">Permissions saved.</span>}
      </div>
    </form>}
  </section>;
}
