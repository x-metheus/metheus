import { useMutation } from "@tanstack/react-query";
import { useRef } from "react";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import type { AgentBot, BotUpdate } from "../lib/agentDaemon.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemField, problemFromError } from "../lib/problems.ts";
import { useNameDraft } from "./NameDialog.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function useBotUpdate(save: (patch: BotUpdate) => Promise<void>, reload: () => void, close: () => void) {
  const pending = useRef<Promise<boolean>>(undefined);
  const update = useMutation({ networkMode: "always", mutationFn: save });
  const busy = update.isPending;
  const error = update.isError ? problemFromError(update.error) : undefined;

  function closeEditor() {
    update.reset();
    close();
  }

  function commit(patch: BotUpdate) {
    if (pending.current) return;
    pending.current = update.mutateAsync(patch, { onSuccess: closeEditor })
      .then(() => true, () => false).finally(() => { pending.current = undefined; });
  }

  function dismiss(action: () => void) {
    // An outside click can start a blur save before it reaches the drawer.
    if (pending.current) void pending.current.then(saved => { if (saved) action(); });
    else action();
  }

  const notice = error && <ProblemDisplay problem={error} actions={{
    retry: () => { if (update.variables) commit(update.variables); },
    reload: () => { closeEditor(); reload(); },
  }} />;
  return { busy, error, failedName: error && update.variables?.name, notice, commit, dismiss, closeEditor, reset: update.reset };
}

export function useBotName(draft: ReturnType<typeof useNameDraft> | undefined, editor: ReturnType<typeof useBotUpdate>, id: string, className?: string) {
  const { locale } = useDisplayLanguage();
  if (!draft) return;
  const { busy, closeEditor, commit } = editor;
  const failed = editor.failedName === draft.value;
  const nameProblem = problemField(failed ? editor.error : undefined, "name", id);
  const save = () => draft.unchanged ? closeEditor() : commit({ name: draft.value });
  const leave = () => { if (!failed && !busy) save(); };
  const field = <Field className="items-center" data-invalid={nameProblem.control["aria-invalid"]}>
    <Input id={id} aria-label={translate(locale, "conversation.nav.botName")} autoFocus required
      className={className} value={draft.name} readOnly={busy} {...nameProblem.control} onFocus={event => event.currentTarget.select()}
      onChange={event => draft.change(event.target.value)} onBlur={leave}
      onKeyDown={event => {
        if (event.nativeEvent.isComposing || event.keyCode === 229) return;
        if (event.key === "Escape") {
          event.preventDefault();
          if (!busy) closeEditor();
        } else if (event.key === "Enter") {
          event.preventDefault();
          save();
        }
      }} />
    {nameProblem.error ? <ProblemDisplay problem={nameProblem.error} variant="field" id={nameProblem.id} /> : failed && editor.notice}
  </Field>;
  return { field, draft, save, leave };
}

export function InlineBotName({ bot, editor, id, className }: {
  bot: AgentBot; editor: ReturnType<typeof useBotUpdate>; id: string; className?: string;
}) {
  const draft = useNameDraft(bot.name, editor.reset);
  return useBotName(draft, editor, id, className)?.field;
}
