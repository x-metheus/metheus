import { useMutation } from "@tanstack/react-query";
import { useRef, useState } from "react";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import type { AgentBot, BotUpdate } from "../lib/agentDaemon.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemField, problemFromError } from "../lib/problems.ts";
import { useMutationGuard } from "../lib/useMutationGuard.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function useBotUpdate(save: (patch: BotUpdate) => Promise<void>, reload: () => void, close: () => void) {
  const write = useMutationGuard();
  const dismissAfterSave = useRef<() => void>(undefined);
  const update = useMutation({ networkMode: "always", mutationFn: save });
  const busy = update.isPending;
  const error = update.isError ? problemFromError(update.error) : undefined;

  function closeEditor() {
    update.reset();
    close();
  }

  function commit(patch: BotUpdate) {
    if (busy || write.isRunning()) return;
    void write.run(() => update.mutateAsync(patch, {
      onSuccess: () => (dismissAfterSave.current ?? closeEditor)(),
      onError: () => { dismissAfterSave.current = undefined; },
    }));
  }

  function dismiss(action: () => void) {
    // An outside click blurs the input before the click reaches the drawer.
    // Keep the editor available for a retry if that write fails.
    if (write.isRunning()) dismissAfterSave.current = action;
    else action();
  }

  const notice = error && <ProblemDisplay problem={error} actions={{
    retry: () => { if (update.variables) commit(update.variables); },
    reload: () => { closeEditor(); reload(); },
  }} />;
  return { busy, error, failedName: error && update.variables?.name, notice, commit, dismiss, closeEditor, reset: update.reset };
}

export function InlineBotName({ bot, editor, id, className }: {
  bot: AgentBot;
  editor: ReturnType<typeof useBotUpdate>;
  id: string;
  className?: string;
}) {
  const { locale } = useDisplayLanguage();
  const [originalName] = useState(bot.name);
  const [name, setName] = useState(originalName);
  const { busy, closeEditor, commit, reset } = editor;
  // A blur can precede the mutation reset notification. Only suppress a retry
  // when the input still contains the name that failed.
  const failed = editor.failedName === name.trim();
  const nameProblem = problemField(failed ? editor.error : undefined, "name", id);
  function save() {
    const trimmed = name.trim();
    // An untouched input must not undo a rename received while it was open.
    if (trimmed === originalName || trimmed === bot.name) return closeEditor();
    commit({ name: trimmed });
  }

  return <Field className="items-center" data-invalid={nameProblem.control["aria-invalid"]}>
    <Input id={id} aria-label={translate(locale, "conversation.nav.botName")} autoFocus required
      className={className} value={name} readOnly={busy} {...nameProblem.control} onFocus={event => event.currentTarget.select()}
      onChange={event => { reset(); setName(event.target.value); }}
      onBlur={() => { if (!failed && !busy) save(); }}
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
}
