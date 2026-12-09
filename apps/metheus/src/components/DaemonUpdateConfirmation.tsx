import { useState, type ReactElement } from "react";
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function DaemonUpdateConfirmation({ trigger, version, label, onConfirm }: {
  trigger: ReactElement;
  version: string;
  label: string;
  onConfirm: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  return <AlertDialog open={open} onOpenChange={setOpen}>
    <AlertDialogTrigger render={trigger} />
    <AlertDialogContent>
      <AlertDialogHeader>
        <AlertDialogTitle>{label}</AlertDialogTitle>
        <AlertDialogDescription>{translate(locale, "daemonUpdate.confirmation", { version })}</AlertDialogDescription>
      </AlertDialogHeader>
      <AlertDialogFooter>
        <AlertDialogCancel>{translate(locale, "conversation.cancel")}</AlertDialogCancel>
        <AlertDialogAction type="button" onClick={() => { setOpen(false); onConfirm(); }}>{label}</AlertDialogAction>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>;
}
