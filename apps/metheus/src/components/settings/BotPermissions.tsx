import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Spinner } from "@/components/ui/spinner";
import { Textarea } from "@/components/ui/textarea";
import { agentDaemon, type BotPermissionSettings } from "../../lib/agentDaemon.ts";
import { daemonQueries } from "../../lib/daemonQueries.ts";
import type { ConnectionScope } from "../../lib/generated/bindings.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import { problemField, problemFromError } from "../../lib/problems.ts";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

type Draft = { rules: string };

export function BotPermissions({ scope }: { scope: ConnectionScope }) {
  const { locale } = useDisplayLanguage();
  const client = useQueryClient();
  const options = daemonQueries.botPermissions(scope);
  const permissions = useQuery(options);
  const [draft, setDraft] = useState<Draft>();
  const save = useMutation({
    mutationFn: (update: BotPermissionSettings) => agentDaemon.saveBotPermissions(update, scope),
    onSuccess: saved => {
      client.setQueryData(options.queryKey, saved);
      setDraft(undefined);
    },
  });
  const current = draft ?? (permissions.data && { rules: permissions.data.rules.join("\n") });
  const error = save.error ?? permissions.error;
  const problem = error ? problemFromError(error) : undefined;
  const rulesProblem = problemField(problem, "rules", "bot-approval-rules", "bot-approval-rules-help");

  function change(value: Draft) {
    save.reset();
    setDraft(value);
  }

  return <div className="flex flex-col gap-4">
    {permissions.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
      <Spinner /> {translate(locale, "settings.bot.loading")}
    </p>}
    {problem && (!current || !rulesProblem.error) && <ProblemDisplay problem={problem}
      actions={{ retry: () => {
        if (save.error && save.variables) save.mutate(save.variables);
        else void permissions.refetch();
      } }} busy={save.isPending || permissions.isFetching} />}
    {current && <form aria-label={translate(locale, "settings.bot.title")} className="flex flex-col items-start gap-4" onSubmit={event => {
      event.preventDefault();
      if (!draft || save.isPending || !permissions.data) return;
      save.mutate({ version: permissions.data.version, rules: draft.rules.split("\n").map(rule => rule.trim()).filter(Boolean) });
    }}>
      <FieldGroup>
        <Field data-disabled={save.isPending} data-invalid={rulesProblem.control["aria-invalid"]}>
          <FieldLabel htmlFor="bot-approval-rules">{translate(locale, "settings.bot.hostTools")}</FieldLabel>
          <Textarea id="bot-approval-rules" {...rulesProblem.control} value={current.rules}
            onChange={event => change({ rules: event.target.value })} disabled={save.isPending} rows={5} />
          <FieldDescription id="bot-approval-rules-help">{translate(locale, "settings.bot.ruleHelp")}</FieldDescription>
          {rulesProblem.error && <ProblemDisplay problem={rulesProblem.error} id={rulesProblem.id} variant="field" />}
        </Field>
      </FieldGroup>
      <div className="flex items-center gap-3">
        <Button type="submit" size="sm" disabled={!draft || save.isPending}>
          {save.isPending && <Spinner data-icon="inline-start" />} {translate(locale, "settings.bot.save")}
        </Button>
        {save.isSuccess && <span role="status" className="text-sm text-muted-foreground">{translate(locale, "settings.bot.saved")}</span>}
      </div>
    </form>}
  </div>;
}
