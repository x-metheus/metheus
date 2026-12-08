import { useState } from "react";
import { cn } from "cn";
import { CircleAlertIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { FieldError } from "@/components/ui/field";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemControls, renderProblem, type NextAction } from "../lib/problems.ts";

type Props = {
  problem: DisplayProblem | string;
  actions?: Partial<Record<NextAction, () => void>>;
  retry?: () => void;
  variant?: "banner" | "field" | "inline";
  id?: string;
  busy?: boolean;
  className?: string;
};

const settingsLinks = { openProviders: "#/settings/providers", openCredentialVault: "#/settings/credential-vault" };

export function ProblemDisplay({ problem, ...props }: Props) {
  if (typeof problem === "string") {
    return <Alert variant="destructive" className={props.className}><CircleAlertIcon /><AlertDescription>{problem}</AlertDescription></Alert>;
  }
  return <LocalizedProblemDisplay {...props} problem={problem} />;
}

function LocalizedProblemDisplay({ problem, actions, retry, variant = "banner", id, busy, className }: Omit<Props, "problem"> & { problem: DisplayProblem }) {
  const { locale } = useDisplayLanguage();
  const [detailsOpen, setDetailsOpen] = useState(false);
  const { text, action, output } = renderProblem(locale, problem);
  const labels = problemControls[locale];
  const run = action && (actions?.[action] ?? (action === "retry" ? retry : undefined));
  const href = action === "openProviders" || action === "openCredentialVault" ? settingsLinks[action] : undefined;
  const actionButton = action && (run ? <Button type="button" variant="outline" size="sm" onClick={run} disabled={busy}>{labels[action]}</Button>
    : href && <Button nativeButton={false} render={<a href={href} />} variant="outline" size="sm">{labels[action]}</Button>);
  const retryButton = action !== "retry" && retry && <Button type="button" variant="outline" size="sm" onClick={retry} disabled={busy}>{labels.retry}</Button>;
  if (variant === "inline") return <span role="alert" className={cn("inline-flex min-w-0 flex-wrap items-center gap-2", className)}>
    <span id={id}>{text}</span>
    {output && <Button type="button" variant="link" size="sm" aria-expanded={detailsOpen}
      onClick={() => setDetailsOpen(open => !open)}>{labels.details}</Button>}
    {output && detailsOpen && <q className="whitespace-pre-wrap wrap-anywhere">{output}</q>}
    {actionButton}
    {retryButton}
  </span>;
  const content = <div className="flex min-w-0 flex-col items-start gap-2">
    <span id={id}>{text}</span>
    {output && <details className="min-w-0 max-w-full">
      <summary className="cursor-pointer">{labels.details}</summary>
      <blockquote className="border-s ps-3 whitespace-pre-wrap wrap-anywhere">{output}</blockquote>
    </details>}
    {(actionButton || retryButton) && <div className="flex flex-wrap gap-2">{actionButton}{retryButton}</div>}
  </div>;
  if (variant === "field") return <FieldError>{content}</FieldError>;
  return <Alert variant="destructive" className={className}><CircleAlertIcon /><AlertDescription>{content}</AlertDescription></Alert>;
}
