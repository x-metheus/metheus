import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { setAboutOpen, useAppUi } from "../lib/appUiStore.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function AboutLink() {
  const { locale } = useDisplayLanguage();
  return <Button type="button" variant="link" size="sm" aria-haspopup="dialog" onClick={() => setAboutOpen(true)}>
    {translate(locale, "about.title")}
  </Button>;
}

export function AboutDialog({ appVersion }: { appVersion: string }) {
  const { locale } = useDisplayLanguage();
  const open = useAppUi(state => state.aboutOpen);
  return <Dialog open={open} onOpenChange={setAboutOpen}>
    <DialogContent closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader className="pr-8">
        <DialogTitle>{translate(locale, "native.menu.about")}</DialogTitle>
        <DialogDescription>{translate(locale, "about.appVersion", { version: appVersion })}</DialogDescription>
      </DialogHeader>
    </DialogContent>
  </Dialog>;
}
