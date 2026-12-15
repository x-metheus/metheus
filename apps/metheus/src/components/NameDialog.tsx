import { useMutation } from "@tanstack/react-query";
import { useId, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import type { ReturnFocus } from "../lib/appUiStore.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemField, problemFromError } from "../lib/problems.ts";
import { useMutationGuard } from "../lib/useMutationGuard.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

type DialogProps = { title: string; label: string; submitLabel: string; close: () => void; returnFocus: ReturnFocus };

export function useNameDraft(initialName: string, reset: () => void) {
  const [original] = useState(initialName);
  const [name, setName] = useState(original);
  return nameDraft(original, name, next => { reset(); setName(next); }, initialName);
}

export function nameDraft(original: string, name: string, change: (next: string) => void, latest?: string) {
  const value = name.trim();
  // An untouched draft must not undo another desktop's rename.
  return { name, value, change, unchanged: !!value && (value === original || value === latest) };
}

export function NameDialog({ initialName, save, close, ...props }: DialogProps & {
  initialName: string;
  save: (name: string) => Promise<void>;
}) {
  const write = useMutationGuard();
  const update = useMutation({ networkMode: "always", mutationFn: save });
  const draft = useNameDraft(initialName, update.reset);
  const cancel = () => { if (!write.isRunning()) close(); };
  return <NameDialogForm {...props} draft={draft} close={cancel} busy={update.isPending}
    error={update.isError ? problemFromError(update.error) : undefined}
    submit={() => draft.unchanged ? cancel() : void write.run(() => update.mutateAsync(draft.value, { onSuccess: close }))} />;
}

export function NameDialogForm({ title, label, submitLabel, draft, submit, busy, error, close, returnFocus }: DialogProps & {
  draft: ReturnType<typeof useNameDraft>; submit: () => void; busy: boolean; error: ReturnType<typeof problemFromError> | undefined;
}) {
  const { locale } = useDisplayLanguage();
  const id = useId();
  const input = useRef<HTMLInputElement>(null);
  const field = problemField(error, "name", id);
  return <Dialog open onOpenChange={open => { if (!open) close(); }}>
    <DialogContent className="sm:max-w-sm" initialFocus={input} finalFocus={returnFocus}
      showCloseButton={!busy} closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader><DialogTitle>{title}</DialogTitle></DialogHeader>
      <form noValidate className="flex flex-col gap-4" onSubmit={event => { event.preventDefault(); submit(); }}>
        {error && !field.error && <ProblemDisplay problem={error} />}
        <FieldGroup>
          <Field data-invalid={field.control["aria-invalid"]}>
            <FieldLabel htmlFor={id}>{label}</FieldLabel>
            <Input ref={input} id={id} required readOnly={busy} value={draft.name} {...field.control}
              onFocus={event => event.currentTarget.select()} onChange={event => draft.change(event.target.value)} />
            {field.error && <ProblemDisplay problem={field.error} variant="field" id={field.id} />}
          </Field>
        </FieldGroup>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={busy} onClick={close}>{translate(locale, "conversation.cancel")}</Button>
          <Button type="submit" disabled={busy}>
            {busy && <Spinner data-icon="inline-start" />}{submitLabel}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
