import type { SurfaceModel } from "@a2ui/web_core";
import { Component, useEffect, useRef, useSyncExternalStore, type ReactNode } from "react";
import { Card, CardDescription, CardHeader } from "@/components/ui/card";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

// The SDK may emit during the first render, before React subscribes. Retain
// only a failure bit. SDK errors can include resolved draft expressions.
export function trackRendererErrors(surface: SurfaceModel) {
  let failed = false;
  surface.onError.subscribe(() => { failed = true; });
  return {
    snapshot: () => failed,
    subscribe(notify: () => void) {
      const subscription = surface.onError.subscribe(() => queueMicrotask(notify));
      return () => subscription.unsubscribe();
    },
  };
}

const unavailable = { snapshot: () => true, subscribe: () => () => {} };

export function useRendererFailed(errors: ReturnType<typeof trackRendererErrors> = unavailable) {
  return useSyncExternalStore(errors.subscribe, errors.snapshot, errors.snapshot);
}

export interface CardDiagnostics {
  reportError?: ((surfaceId: string) => Promise<void>) | undefined;
}

export function UnavailableCard({ surfaceId, reportError }: CardDiagnostics & { surfaceId: string }) {
  const { locale } = useDisplayLanguage();
  const reported = useRef(false);
  useEffect(() => {
    if (!reportError || reported.current) return;
    reported.current = true;
    // Best effort only. A failed diagnostic must never retry an action or
    // feed an exception (which can contain user input) into the Conversation.
    void reportError(surfaceId).catch(() => {});
  }, [reportError, surfaceId]);
  return <Card size="sm" role="status">
    <CardHeader><CardDescription>{translate(locale, "conversation.contentUnavailable")}</CardDescription></CardHeader>
  </Card>;
}

interface BoundaryProps {
  revision: number;
  fallback: ReactNode;
  children: ReactNode;
}

// Only reset a failed renderer on a new revision. Healthy updates keep the
// mounted form and its local drafts.
export class BotCardBoundary extends Component<BoundaryProps> {
  override state = { revision: this.props.revision, failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  static getDerivedStateFromProps({ revision }: BoundaryProps, state: { revision: number }) {
    return revision === state.revision ? null : { revision, failed: false };
  }

  override render() {
    return this.state.failed ? this.props.fallback : this.props.children;
  }
}
