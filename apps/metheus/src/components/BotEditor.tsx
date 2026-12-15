import { useMutation } from "@tanstack/react-query";
import { useCallback, useRef } from "react";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import type { BotUpdate } from "../lib/agentDaemon.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemField, problemFromError } from "../lib/problems.ts";
import type { NameDraft } from "./NameDialog.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function useBotUpdate(save: (patch: BotUpdate) => Promise<void>, reload: () => void, close: () => void) {
  const pending = useRef<{ dismissDrawer?: () => void; retryInDialog?: () => void }>(undefined);
  const update = useMutation({ networkMode: "always", mutationFn: save });
  const busy = update.isPending;
  const error = update.isError ? problemFromError(update.error) : undefined;

  const reset = useCallback(() => {
    pending.current = undefined;
    update.reset();
  }, [update.reset]);

  const closeEditor = useCallback((retryInDialog?: () => void) => {
    if (pending.current) {
      if (retryInDialog) pending.current.retryInDialog = retryInDialog;
      return;
    }
    reset();
    close();
  }, [reset, close]);

  function commit(patch: BotUpdate) {
    if (pending.current) return;
    pending.current = {};
    update.mutate(patch, {
      onSettled: (_, error) => {
        const request = pending.current;
        pending.current = undefined;
        if (error) return request?.retryInDialog?.();
        closeEditor();
        request?.dismissDrawer?.();
      },
    });
  }

  function saveName(draft: NameDraft) {
    if (draft.unchanged) closeEditor();
    else commit({ name: draft.value });
  }

  function dismiss(action: () => void) {
    // An outside click can start a blur save before it reaches the drawer.
    if (pending.current) pending.current.dismissDrawer = action;
    else action();
  }

  const notice = error && <ProblemDisplay problem={error} actions={{
    retry: () => { if (update.variables) commit(update.variables); },
    reload: () => { closeEditor(); reload(); },
  }} />;
  return { busy, error, notice, submittedName: update.variables?.name, commit, saveName, dismiss, closeEditor, reset };
}

export function BotNameField({ draft, editor, id, className, blur }: {
  draft: NameDraft; editor: ReturnType<typeof useBotUpdate>; id: string; className?: string; blur: "cancel" | "save";
}) {
  const { locale } = useDisplayLanguage();
  const { busy, error, notice, closeEditor, saveName } = editor;
  const problem = problemField(error, "name", id);
  return <Field className="items-center" data-invalid={problem.control["aria-invalid"]} onBlur={event => {
    if (busy || event.currentTarget.contains(event.relatedTarget)) return;
    if (blur === "cancel") closeEditor();
    else if (!error) saveName(draft);
  }}>
    <Input id={id} aria-label={translate(locale, "conversation.nav.botName")} autoFocus required
      className={className} value={draft.name} readOnly={busy} {...problem.control} onFocus={event => event.currentTarget.select()}
      onChange={event => draft.change(event.target.value)}
      onKeyDown={event => {
        if (event.nativeEvent.isComposing || event.keyCode === 229) return;
        if (event.key === "Escape") {
          event.preventDefault();
          closeEditor();
        } else if (event.key === "Enter") {
          event.preventDefault();
          saveName(draft);
        }
      }} />
    {problem.error ? <ProblemDisplay problem={problem.error} variant="field" id={problem.id} /> : notice}
  </Field>;
}
