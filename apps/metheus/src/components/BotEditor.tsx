import { createStore, useSelector } from "@tanstack/react-store";
import { useCallback } from "react";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import type { AgentBot, BotUpdate } from "../lib/agentDaemon.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemField, problemFromError } from "../lib/problems.ts";
import type { NameDraft } from "./NameDialog.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

type Submission = { patch: BotUpdate; error?: DisplayProblem; onSaved?: () => void };

// The workspace owns submitted edits. Unsaved drafts still belong to the visible editor.
export function createBotEdits() {
  const submissions = createStore(new Map<string, Submission>());
  function put(id: string, submission?: Submission) {
    submissions.setState(current => {
      if (!submission && !current.has(id)) return current;
      const next = new Map(current);
      if (submission) next.set(id, submission);
      else next.delete(id);
      return next;
    });
  }
  function pending(id: string) {
    const current = submissions.get().get(id);
    return current?.error ? undefined : current;
  }

  async function submit(id: string, patch: BotUpdate, save: (patch: BotUpdate) => Promise<void>, close: () => void) {
    if (pending(id)) return;
    const request: Submission = { patch };
    put(id, request);
    try {
      await save(patch);
    } catch (failure) {
      if (pending(id) === request) put(id, { patch, error: problemFromError(failure) });
      return;
    }
    if (pending(id) !== request) return;
    put(id);
    close();
    request.onSaved?.();
  }

  function dismiss(id: string, action: () => void) {
    // Clicking Close can start a blur save before the click reaches the button.
    const current = pending(id);
    if (current) current.onSaved = action;
    else {
      put(id);
      action();
    }
  }

  function retain(bots: AgentBot[]) {
    for (const id of submissions.get().keys()) {
      if (!bots.some(bot => bot.id === id)) put(id);
    }
  }

  function discard(id: string) {
    if (!pending(id)) put(id);
  }

  return { submissions, submit, dismiss, retain, discard, busy: (id: string) => !!pending(id) };
}

export type BotEdits = ReturnType<typeof createBotEdits>;

export function useBotSubmission(edits: BotEdits, id: string | undefined) {
  return useSelector(edits.submissions, state => id ? state.get(id) : undefined);
}

export function BotEditFailures({ edits, bots, details, rename }: {
  edits: BotEdits; bots: AgentBot[] | undefined; details: string | undefined; rename: string | undefined;
}) {
  const submissions = useSelector(edits.submissions, state => state);
  if (!submissions.size) return null;
  return <>{bots?.map(bot => {
    const error = submissions.get(bot.id)?.error;
    if (!error || bot.id === details || bot.id === rename) return null;
    return <div key={bot.id} className="flex items-center gap-2 px-4 py-2">
      <span className="truncate font-medium">{bot.name}</span>
      <ProblemDisplay variant="inline" problem={error} />
    </div>;
  })}</>;
}

export function useBotUpdate(edits: BotEdits, id: string | undefined, save: (patch: BotUpdate) => Promise<void>,
  reload: () => void, close: () => void) {
  const submission = useBotSubmission(edits, id);
  const error = submission?.error;
  const busy = !id || (!!submission && !error);
  const reset = useCallback(() => { if (id) edits.discard(id); }, [edits, id]);

  const closeEditor = useCallback(() => {
    if (id && edits.busy(id)) return;
    reset();
    close();
  }, [edits, id, reset, close]);

  function dismiss(action: () => void) {
    if (id) edits.dismiss(id, action);
    else action();
  }

  function commit(patch: BotUpdate) {
    if (id) void edits.submit(id, patch, save, close);
  }

  function saveName(draft: NameDraft) {
    if (draft.unchanged) closeEditor();
    else commit({ name: draft.value });
  }

  const notice = error && <ProblemDisplay problem={error} actions={{
    retry: () => commit(submission.patch),
    reload: () => { closeEditor(); reload(); },
  }} />;
  return { busy, error, notice, submitted: submission?.patch, commit, saveName, closeEditor, dismiss, reset };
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
          event.stopPropagation();
          closeEditor();
        } else if (event.key === "Enter") {
          event.preventDefault();
          saveName(draft);
        }
      }} />
    {problem.error ? <ProblemDisplay problem={problem.error} variant="field" id={problem.id} /> : notice}
  </Field>;
}
