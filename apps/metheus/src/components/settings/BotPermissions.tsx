import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Spinner } from "@/components/ui/spinner";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { agentDaemon, DaemonError, type BotPermissionSettings } from "../../lib/agentDaemon.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../../lib/i18n/problems/types.ts";
import { problemField } from "../../lib/problems.ts";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

type Draft = {
  mode: BotPermissionSettings["mode"];
  alwaysAsk: string;
  allowWithoutAsking: string;
};

export function BotPermissions({ baseUrl }: { baseUrl: string }) {
  const { locale } = useDisplayLanguage();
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
  const problem: DisplayProblem | undefined = error ? (error instanceof DaemonError && error.problem
    || { code: save.error ? "permission_save_failed" : "permission_load_failed" }) : undefined;
  const modeProblem = problemField(problem, "mode", "bot-approval-mode");
  const askProblem = problemField(problem, "alwaysAsk", "rules-always-ask", "rules-always-ask-help");
  const allowProblem = problemField(problem, "allowWithoutAsking", "rules-allow", "rules-allow-help");

  function change(value: Draft) {
    save.reset();
    setDraft(value);
  }

  return <div className="flex flex-col gap-4">
    {permissions.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
      <Spinner /> {translate(locale, "settings.bot.loading")}
    </p>}
    {problem && (!current || (!modeProblem.error && !askProblem.error && !allowProblem.error)) && <ProblemDisplay problem={problem}
      actions={{ retry: () => {
        if (save.error && save.variables) save.mutate(save.variables);
        else void permissions.refetch();
      } }} busy={save.isPending || permissions.isFetching} />}
    {current && <form aria-label={translate(locale, "settings.bot.title")} className="flex flex-col items-start gap-4" onSubmit={event => {
      event.preventDefault();
      if (!draft || save.isPending) return;
      save.mutate({
        mode: draft.mode,
        alwaysAsk: draft.alwaysAsk.split("\n").map(rule => rule.trim()).filter(Boolean),
        allowWithoutAsking: draft.allowWithoutAsking.split("\n").map(rule => rule.trim()).filter(Boolean),
      });
    }}>
      <FieldGroup>
        <Field data-disabled={save.isPending} data-invalid={modeProblem.control["aria-invalid"]}>
          <FieldLabel id="bot-approval-mode" tabIndex={-1}>{translate(locale, "settings.bot.hostTools")}</FieldLabel>
          <ToggleGroup aria-labelledby="bot-approval-mode" {...modeProblem.control} size="sm" variant="outline" spacing={0}
            value={[current.mode]} disabled={save.isPending} onValueChange={([mode]) => {
              if (mode === "automatic_review" || mode === "run_all") change({ ...current, mode });
            }}>
            <ToggleGroupItem value="automatic_review">{translate(locale, "settings.bot.automaticReview")}</ToggleGroupItem>
            <ToggleGroupItem value="run_all">{translate(locale, "settings.bot.runAll")}</ToggleGroupItem>
          </ToggleGroup>
          <FieldDescription>{translate(locale, current.mode === "automatic_review"
            ? "settings.bot.automaticReviewHelp" : "settings.bot.runAllHelp")}</FieldDescription>
          {modeProblem.error && <ProblemDisplay problem={modeProblem.error} id={modeProblem.id} variant="field" />}
        </Field>
        <Field data-disabled={save.isPending} data-invalid={askProblem.control["aria-invalid"]}>
          <FieldLabel htmlFor="rules-always-ask">{translate(locale, "settings.bot.alwaysAsk")}</FieldLabel>
          <Textarea id="rules-always-ask" {...askProblem.control} value={current.alwaysAsk}
            onChange={event => change({ ...current, alwaysAsk: event.target.value })} disabled={save.isPending} rows={3} />
          <FieldDescription id="rules-always-ask-help">{translate(locale, "settings.bot.ruleHelp")}</FieldDescription>
          {askProblem.error && <ProblemDisplay problem={askProblem.error} id={askProblem.id} variant="field" />}
        </Field>
        <Field data-disabled={save.isPending} data-invalid={allowProblem.control["aria-invalid"]}>
          <FieldLabel htmlFor="rules-allow">{translate(locale, "settings.bot.allowWithoutAsking")}</FieldLabel>
          <Textarea id="rules-allow" {...allowProblem.control} value={current.allowWithoutAsking}
            onChange={event => change({ ...current, allowWithoutAsking: event.target.value })} disabled={save.isPending} rows={3} />
          <FieldDescription id="rules-allow-help">{translate(locale, "settings.bot.ruleHelp")}</FieldDescription>
          {allowProblem.error && <ProblemDisplay problem={allowProblem.error} id={allowProblem.id} variant="field" />}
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
