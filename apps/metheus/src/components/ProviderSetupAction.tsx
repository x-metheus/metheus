import { CircleAlertIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { openSettings } from "../lib/appUiStore.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

type ProviderSetupActionProps = { writable: boolean; returnFocus: () => HTMLElement | null };

export function ProviderSetupAlert({ message, className, ...action }: ProviderSetupActionProps & { message: string; className?: string }) {
  return <Alert className={className}>
    <CircleAlertIcon />
    <AlertDescription className="flex flex-col gap-2">
      <div>{message}</div>
      <ProviderSetupAction {...action} />
    </AlertDescription>
  </Alert>;
}

export function ProviderSetupAction({ writable, returnFocus }: ProviderSetupActionProps) {
  const { locale } = useDisplayLanguage();
  if (!writable) return <p className="text-sm text-muted-foreground">{translate(locale, "providerGuard.readOnly")}</p>;

  return <Button type="button" size="sm" variant="outline" className="w-fit" onClick={event => {
    const trigger = event.currentTarget;
    openSettings("providers", () => trigger.isConnected ? trigger : returnFocus());
  }}>{translate(locale, "providerGuard.openProviders")}</Button>;
}
