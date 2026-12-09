import type { ReactNode } from "react";
import { BotIcon } from "@/components/icons";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { AboutLink } from "./About.tsx";

export function OnboardingShell({ step, title, children }: {
  step: 1 | 2;
  title: string;
  children: ReactNode;
}) {
  const { locale } = useDisplayLanguage();
  return <main className="h-full overflow-y-auto bg-muted/35">
    <div className="mx-auto flex min-h-full max-w-xl flex-col justify-center gap-4 px-4 py-8 sm:px-8">
      <div className="flex items-center gap-2 self-center text-sm font-semibold">
        <div className="grid size-8 place-items-center rounded-lg bg-primary text-primary-foreground">
          <BotIcon className="size-5" aria-hidden="true" />
        </div>
        Metheus
      </div>
      <Card aria-labelledby="onboarding-title">
        <CardHeader>
          <CardDescription>{translate(locale, "onboarding.step", { step: step.toLocaleString(locale) })}</CardDescription>
          <CardTitle className="text-2xl font-semibold tracking-tight"><h1 id="onboarding-title">{title}</h1></CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-4">{children}</CardContent>
      </Card>
      <div className="self-center"><AboutLink /></div>
    </div>
  </main>;
}
