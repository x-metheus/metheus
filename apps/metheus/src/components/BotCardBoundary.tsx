import type { SurfaceModel } from "@a2ui/web_core";
import { Component, createContext, createRef, useContext, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ComponentProps, type ReactNode } from "react";
import { animate } from "motion/react";
import { useMotionLevel } from "../lib/MotionProvider.tsx";
import { motionTokens } from "../lib/motionTokens.ts";
import type { BotCardChart } from "./BotCardChart.tsx";
import type { BotCardProgress } from "./BotCardProgress.tsx";
import type { TableProps } from "./BotCardTable.tsx";
import { Card, CardDescription, CardHeader } from "@/components/ui/card";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

// Values are resolved on the unedited surface. Each entry is for one component
// instance (including the List record key), scoped to the mounted card.
export type CardValues = {
  Metric?: { value: unknown };
  Progress?: ComponentProps<typeof BotCardProgress>;
  Chart?: ComponentProps<typeof BotCardChart>;
  Table?: TableProps;
};
export type CommittedValues = { revision: number; values: CardValues };
const RevisionContext = createContext<{
  revision: number; current: CardValues | undefined; previous: CardValues | undefined;
} | null>(null);

// A2UI mounts a new subtree for each surface. Publish only after commit, and
// never replay a revision when the same surface is mounted again (e.g. Tabs).
export function CardRevision({ id, revision, values, history, children }: {
  id: string; revision: number; values: CardValues | undefined;
  history: Map<string, CommittedValues>; children: ReactNode;
}) {
  const [previous] = useState(() => {
    const last = history.get(id);
    return last?.revision === revision ? undefined : last?.values;
  });
  useLayoutEffect(() => {
    if (values) history.set(id, { revision, values });
  }, [history, id, revision, values]);
  return <RevisionContext value={{ revision, current: values, previous }}>{children}</RevisionContext>;
}

export function useCardRevision<K extends keyof CardValues>(kind: K) {
  const context = useContext(RevisionContext);
  return { revision: context?.revision, current: context?.current?.[kind], previous: context?.previous?.[kind] };
}

// Once a draft changes the displayed value, returning it to the committed
// value is still an edit and must not restart this revision's tween.
export function usePreviousReading<K extends "Metric" | "Progress">(kind: K, displayed: unknown) {
  const { current, previous } = useCardRevision(kind);
  const [edited, setEdited] = useState(false);
  const matches = current && current.value === displayed;
  useLayoutEffect(() => {
    if (!matches) setEdited(true);
  }, [matches]);
  return matches && !edited ? previous : undefined;
}

export function Highlight({ changed, children }: { changed: boolean; children: ReactNode }) {
  const level = useMotionLevel();
  const marker = useRef<HTMLSpanElement>(null);
  const [finished, setFinished] = useState(!changed || level === "off");
  const visible = changed && !finished && level !== "off";
  useLayoutEffect(() => {
    if (!visible) {
      setFinished(true);
      return;
    }
    const node = marker.current!;
    const fade = animate(1, 0, {
      duration: motionTokens.duration.slow, ease: motionTokens.ease.exit,
      onUpdate: opacity => { node.style.opacity = String(opacity); },
      onComplete: () => setFinished(true),
    });
    return () => fade.stop();
  }, [visible]);
  // Keep the reading mounted when the overlay finishes or motion is disabled.
  if (!changed) return children;
  return <span className={visible ? "relative isolate" : undefined}>
    {children}
    {visible && <span aria-hidden="true" ref={marker} data-card-highlight="" className="pointer-events-none absolute -inset-0.5 -z-10 rounded-sm bg-primary/20" />}
  </span>;
}

export function Reading({ value, previous, format, range }: {
  value: number; previous: number; format: (value: number) => string;
  range?: { min: number; max: number };
}) {
  const level = useMotionLevel();
  const visual = useRef<HTMLSpanElement>(null);
  const [finished, setFinished] = useState(level !== "full");
  useLayoutEffect(() => {
    const node = visual.current;
    if (!node) {
      setFinished(true);
      return;
    }
    const indicator = range && node.parentElement?.closest("[data-card-progress]")?.querySelector<HTMLElement>('[data-slot="progress-indicator"]');
    const integral = Number.isInteger(previous) && Number.isInteger(value);
    const update = (t: number) => {
      // Subtracting two finite endpoints of opposite signs can overflow.
      const next = previous * (1 - t) + value * t;
      const reading = integral ? Math.round(next) : Number(next.toPrecision(6));
      node.textContent = format(t === 0 ? previous : t === 1 ? value : reading);
      if (indicator && range) indicator.style.width = `${(next - range.min) / (range.max - range.min) * 100}%`;
    };
    if (indicator) indicator.style.transition = "none";
    update(0);
    const tween = animate(0, 1, {
      duration: motionTokens.duration.slow, ease: motionTokens.ease.enter,
      onUpdate: update, onComplete: () => setFinished(true),
    });
    return () => {
      tween.stop();
      update(1);
      if (indicator) indicator.style.removeProperty("transition");
    };
  }, [level, finished, previous, value]);
  if (level !== "full" || finished) return format(value);
  return <><span aria-hidden="true" ref={visual} /><span className="sr-only">{format(value)}</span></>;
}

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

// Observe the natural height, independently of the animated shell. The SDK's
// empty subscription render and the replacement surface settle before layout.
export function CardLayout({ children }: { children: ReactNode }) {
  const level = useMotionLevel();
  const content = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (level !== "full" || typeof ResizeObserver === "undefined") return;
    const node = content.current!;
    const shell = node.parentElement!;
    let height: number | undefined;
    let animation: ReturnType<typeof animate> | undefined;
    const clear = () => { shell.style.height = ""; shell.style.overflow = ""; };
    const observer = new ResizeObserver(entries => {
      const next = entries[0]?.contentRect.height;
      if (next === undefined || height === next) return;
      const from = animation ? shell.getBoundingClientRect().height : height;
      height = next;
      animation?.stop();
      if (from === undefined || from === 0) return clear();
      shell.style.overflow = "clip";
      shell.style.height = `${from}px`;
      animation = animate(from, next, {
        duration: motionTokens.duration.normal, ease: motionTokens.ease.enter,
        onUpdate: value => { shell.style.height = `${value}px`; },
        onComplete: () => { clear(); animation = undefined; },
      });
    });
    observer.observe(node);
    return () => { observer.disconnect(); animation?.stop(); clear(); };
  }, [level]);
  return <div className="min-w-0"><div ref={content} className="min-w-0">{children}</div></div>;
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

  private readonly root = createRef<HTMLDivElement>();

  override getSnapshotBeforeUpdate() {
    const root = this.root.current;
    const active = root?.ownerDocument.activeElement as HTMLInputElement | null;
    if (!root || !active || !root.contains(active)) return null;
    const owner = active.closest<HTMLElement>("[data-card-focus]");
    const key = owner?.dataset.cardFocus;
    if (!owner || !key) return null;
    const { selectionStart, selectionEnd } = active;
    const controls = (node: HTMLElement) => [...node.querySelectorAll<HTMLInputElement>("input, textarea, button, [tabindex]")];
    const index = active === owner ? -1 : controls(owner).indexOf(active);
    return () => {
      if (active.isConnected || root.ownerDocument.activeElement !== root.ownerDocument.body) return;
      const next = [...root.querySelectorAll<HTMLInputElement>("[data-card-focus]")].find(node => node.dataset.cardFocus === key);
      if (!next) return;
      const target = index === -1 ? next : controls(next)[index];
      if (!target || target.tagName !== active.tagName || target.closest("[inert], [disabled]")) return;
      target.focus({ preventScroll: true });
      if (selectionStart != null && selectionEnd != null && target.selectionStart != null) {
        target.setSelectionRange(selectionStart, selectionEnd);
      }
    };
  }

  override componentDidUpdate(_props: BoundaryProps, _state: unknown, restore: (() => void) | null) {
    // A2UI subscribes to its new resolver after first rendering an empty surface.
    if (restore) queueMicrotask(restore);
  }

  override render() {
    return this.state.failed ? this.props.fallback : <div className="contents" ref={this.root}>{this.props.children}</div>;
  }
}
