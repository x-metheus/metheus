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

export function NameDialog({ title, label, submitLabel, initialName, save, close, returnFocus }: {
  title: string;
  label: string;
  submitLabel: string;
  initialName: string;
  save: (name: string) => Promise<void>;
  close: () => void;
  returnFocus: ReturnFocus;
}) {
  const { locale } = useDisplayLanguage();
  const id = useId();
  const input = useRef<HTMLInputElement>(null);
  const [originalName] = useState(initialName);
  const [name, setName] = useState(originalName);
  const write = useMutationGuard();
  const update = useMutation({ networkMode: "always", mutationFn: save });
  const busy = update.isPending;
  const error = update.isError ? problemFromError(update.error) : undefined;
  const field = problemField(error, "name", id);
  const cancel = () => { if (!write.isRunning()) close(); };

  return <Dialog open onOpenChange={open => { if (!open) cancel(); }}>
    <DialogContent className="sm:max-w-sm" initialFocus={input} finalFocus={returnFocus}
      showCloseButton={!busy} closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader><DialogTitle>{title}</DialogTitle></DialogHeader>
      <form noValidate className="flex flex-col gap-4" onSubmit={event => {
        event.preventDefault();
        const trimmed = name.trim();
        // An untouched name must not undo a rename received while the dialog was open.
        if (trimmed && trimmed === originalName) return cancel();
        void write.run(() => update.mutateAsync(trimmed, { onSuccess: close }));
      }}>
        {error && !field.error && <ProblemDisplay problem={error} />}
        <FieldGroup>
          <Field data-invalid={field.control["aria-invalid"]}>
            <FieldLabel htmlFor={id}>{label}</FieldLabel>
            <Input ref={input} id={id} required readOnly={busy} value={name} {...field.control}
              onFocus={event => event.currentTarget.select()}
              onChange={event => { update.reset(); setName(event.target.value); }} />
            {field.error && <ProblemDisplay problem={field.error} variant="field" id={field.id} />}
          </Field>
        </FieldGroup>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={busy} onClick={cancel}>{translate(locale, "conversation.cancel")}</Button>
          <Button type="submit" disabled={busy}>
            {busy && <Spinner data-icon="inline-start" />}{submitLabel}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
