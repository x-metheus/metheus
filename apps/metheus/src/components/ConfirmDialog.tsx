import { useRef, useState, type ComponentProps, type ReactElement, type ReactNode } from "react";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription,
  AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger,
} from "@/components/ui/alert-dialog";

export function ConfirmDialog({
  trigger, open, onOpenChange, title, description, descriptionProps, titleClassName, cancelLabel, confirmLabel,
  confirmVariant, onConfirm, disabled = false, focusCancel = false, finalFocus, children,
}: {
  trigger?: ReactElement;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  title: ReactNode;
  description: ReactNode;
  descriptionProps?: Pick<ComponentProps<typeof AlertDialogDescription>, "className" | "render">;
  titleClassName?: string;
  cancelLabel: string;
  confirmLabel: ReactNode;
  confirmVariant?: ComponentProps<typeof AlertDialogAction>["variant"];
  onConfirm: () => void;
  disabled?: boolean;
  focusCancel?: boolean;
  finalFocus?: ComponentProps<typeof AlertDialogContent>["finalFocus"];
  children?: ReactNode;
}) {
  const [internalOpen, setInternalOpen] = useState(trigger === undefined);
  const cancel = useRef<HTMLButtonElement>(null);
  return <AlertDialog open={open ?? internalOpen} onOpenChange={next => {
    if (disabled) return;
    setInternalOpen(next);
    onOpenChange?.(next);
  }}>
    {trigger && <AlertDialogTrigger render={trigger} />}
    <AlertDialogContent finalFocus={finalFocus} initialFocus={focusCancel ? cancel : undefined}>
      <AlertDialogHeader>
        <AlertDialogTitle className={titleClassName}>{title}</AlertDialogTitle>
        <AlertDialogDescription {...descriptionProps}>{description}</AlertDialogDescription>
      </AlertDialogHeader>
      {children}
      <AlertDialogFooter>
        <AlertDialogCancel ref={cancel} disabled={disabled}>{cancelLabel}</AlertDialogCancel>
        <AlertDialogAction type="button" variant={confirmVariant} disabled={disabled} onClick={() => {
          if (open === undefined) setInternalOpen(false);
          onConfirm();
        }}>{confirmLabel}</AlertDialogAction>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>;
}
