import { createContext, Fragment, useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { A2uiSurface, createComponentImplementation, type ReactA2uiComponentProps } from "@a2ui/react";
import { Catalog, DataContext, getValue, MessageProcessor, isValidUax31Identifier } from "@a2ui/web_core";
import extension from "../../../../crates/daemon-core/src/cards/metheus-v1.json";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { FieldError } from "@/components/ui/field";
import { Textarea } from "@/components/ui/textarea";
import { Separator } from "@/components/ui/separator";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import type definition from "../../../../crates/daemon-core/src/cards/bot-card-v1.json";
import type { BotCardPart, BotCardValue, CardResponse, ReplyCard } from "../lib/agentDaemon.ts";
import { actionMetadata, bindingResolver, initialFieldValue, isFormField, record, resolveA2uiPointer, resolveButton, resolvePointer, validFormComponent, type BotCardButton, type BotCardFieldKind, type ResolveBinding } from "../lib/botCardActions.ts";
import { clearCardDraft, draftKey, onDraftAccepted, useCardDraft, type DraftField } from "../lib/botCardDrafts.ts";
import { validCardContent } from "../lib/botCardContent.ts";
import { localizedFunctions, schema, validCardFunctions } from "../lib/botCardFunctions.ts";
import { buildCardGraph, fieldOwners, instanceKey, readCardSurface, supportsBotCardCatalog } from "../lib/botCardGraph.ts";
import { decisionKey } from "../lib/conversationCards.ts";
import type { CardControls, ConversationCard } from "../lib/conversationSession.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../lib/i18n/locale.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { shellNotice, type ShellNotice } from "../lib/problems.ts";
import { parseHttpsImageUrl } from "../lib/remoteImageUrl.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { commands, type ConnectionScope } from "../lib/generated/bindings.ts";
import { AssistantMarkdown } from "./AssistantMarkdown.tsx";
import {
  BotCardBoundary, CardLayout, CardRevision, Highlight, Reading, UnavailableCard, trackRendererErrors,
  usePreviousReading, useRendererFailed, type CardDiagnostics, type CardValues, type CommittedValues,
} from "./BotCardBoundary.tsx";
import { BotCardChart, validChartPoints } from "./BotCardChart.tsx";
import { BotCardField, BotCardForm, displayFieldValue } from "./BotCardForm.tsx";
import { BotCardIcon } from "./BotCardIcon.tsx";
import { BotCardProgress, validProgress } from "./BotCardProgress.tsx";
import { BotCardTable, validTable, type TableProps, type TableView } from "./BotCardTable.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { RemoteImageElement } from "./RemoteImageElement.tsx";

const extensionSchema = Catalog.fromJson(extension);

function component(name: keyof typeof definition.components | keyof typeof extension.components) {
  const api = schema.components.get(name) ?? extensionSchema.components.get(name);
  if (!api) throw new Error(`Missing Bot Card component schema for ${name}`);
  return api;
}

const justify = {
  start: "justify-start", center: "justify-center", end: "justify-end", stretch: "justify-stretch",
  spaceBetween: "justify-between", spaceAround: "justify-around", spaceEvenly: "justify-evenly",
};
const align = { start: "items-start", center: "items-center", end: "items-end", stretch: "items-stretch" };

function layout(name: "Row" | "Column") {
  return createComponentImplementation(component(name), ({ props, buildChild, context }) => {
    const { children, align: cross, justify: main } = props as {
      children?: string[]; align?: keyof typeof align; justify?: keyof typeof justify;
    };
    return <div className={cn("flex min-w-0 gap-3", name === "Row" ? "flex-row flex-wrap" : "flex-col",
      align[cross ?? "stretch"], justify[main ?? "start"])}>
      {children?.map((id, index) => {
        const childId = context.componentModel.properties.children[index];
        const weight = context.dataContext.surface?.componentsModel.get(childId)?.properties.weight;
        return <div key={index} className="flex min-w-0 max-w-full flex-col" style={{ flexGrow: weight ?? (main === "stretch" ? 1 : undefined) }}>
          {buildChild(id)}
        </div>;
      })}
    </div>;
  });
}

const imageVariants = {
  icon: "[--image-width:--spacing(6)] [--image-height:--spacing(6)]",
  avatar: "[--image-width:--spacing(10)] [--image-height:--spacing(10)] rounded-full",
  smallFeature: "[--image-width:--spacing(36)] [--image-height:--spacing(24)]",
  mediumFeature: "[--image-width:--spacing(56)] [--image-height:--spacing(36)]",
  largeFeature: "[--image-width:--spacing(96)] [--image-height:--spacing(56)]",
  header: "[--image-width:100%] [--image-height:--spacing(48)]",
};
const imageFits = {
  contain: "object-contain", cover: "object-cover", fill: "object-fill", none: "object-none", scaleDown: "object-scale-down",
};

type AccessibilityRef = ReactA2uiComponentProps<unknown>["accessibilityRef"];

function BotCardImage({ src, alt, className, accessibilityRef }: {
  src: string; alt: string; className: string; accessibilityRef: AccessibilityRef;
}) {
  const { locale } = useDisplayLanguage();
  const [failed, setFailed] = useState(false);
  const unavailable = translate(locale, "conversation.contentUnavailable");
  if (failed) return <span role="status" className="text-sm text-muted-foreground">{unavailable}</span>;
  return <RemoteImageElement ref={accessibilityRef} src={src} alt={alt} className={className} loading="lazy"
    onError={() => setFailed(true)}
    fallback={<span className="text-sm text-muted-foreground">{alt || unavailable}</span>} />;
}

type CardTab = { title: unknown; child: string };

function CardTabTitle({ title, index }: { title: unknown; index: number }) {
  const { locale } = useDisplayLanguage();
  return typeof title === "string" || typeof title === "number" ? title : translate(locale, "conversation.card.tab", {
    number: new Intl.NumberFormat(locale).format(index + 1),
  });
}

type BotCardProps = ConversationCard<BotCardPart> & Pick<CardControls, "disabled" | "respond" | "reload"> & CardDiagnostics;
type CardModel = NonNullable<ReturnType<typeof cardSurface>>;
const CardActions = createContext<(BotCardProps & {
  model: CardModel;
  tableViews: Map<string, TableView>;
  selectedTabs: Map<string, string>;
  history: Map<string, CommittedValues>;
  noticeId: string | undefined;
  reportVisibleProblem: (problem: DisplayProblem, visible: boolean) => void;
}) | null>(null);
const ItemKey = createContext<string | undefined>(undefined);
const buttonVariants = { default: "outline", primary: "default", borderless: "link" } as const;
const buttonLayout = "h-auto min-h-7 max-w-full whitespace-normal wrap-anywhere";

// aria-describedby takes precedence over the SDK's aria-description. Include both
// the resolved help text and client-owned notices, dates and errors in that list.
function useCardDescription(props: Record<string, unknown>) {
  const id = useId();
  const help = record(props["@accessibility"])?.description;
  if (typeof help === "string" && help.trim()) return { id, content: <span hidden id={id}>{help}</span> };
}

function CardButton({ id, itemKey, variant, props, accessibilityRef }: {
  id: string; itemKey: string | undefined; variant: keyof typeof buttonVariants;
  props: Record<string, unknown>; accessibilityRef: AccessibilityRef;
}) {
  const help = useCardDescription(props);
  const { locale } = useDisplayLanguage();
  const controls = useContext(CardActions);
  const form = useContext(BotCardForm);
  const [linkError, setLinkError] = useState<ShellNotice>();
  const errorId = useId();
  const labelId = useId();
  const button = controls?.model.buttons.get(instanceKey(id, itemKey));
  if (!controls || !button) return null;
  const override = record(props["@accessibility"])?.label;
  const visibleLabelId = override && override !== button.label ? labelId : undefined;
  if (button.kind === "link") return <>
    <Button ref={accessibilityRef} data-card-focus={instanceKey(id, itemKey)} type="button" size="sm" variant={buttonVariants[variant]} className={buttonLayout}
      aria-describedby={[visibleLabelId, help?.id].filter(Boolean).join(" ") || undefined} onClick={async event => {
        if (!event.isTrusted || navigator.userActivation?.isActive === false) return;
        setLinkError(undefined);
        try {
          await resultOf(commands.openBrowser(button.url));
        } catch (error) {
          setLinkError(shellNotice(error, { code: "shell_browser_open_failed" }));
        }
      }}><span id={labelId}>{button.label}</span></Button>
    {help?.content}
    {linkError && <ProblemDisplay problem={linkError} variant="inline" className="text-sm text-destructive" />}
  </>;

  const { card, messageId, respond } = controls;
  const rule = card.responses?.find(rule => rule.componentId === id);
  const decision = rule && controls.decisions?.get(decisionKey(rule, itemKey));
  const attempt = decision?.attempt;
  const disabled = controls.disabled || decision?.submitting;
  const retry = attempt?.card.cardId === card.id && attempt.card.messageId === messageId
    && attempt.action?.action.sourceComponentId === id
    && actionMetadata(attempt.action.action)?.itemKey === itemKey ? attempt.action : undefined;
  const pending = decision?.available;
  const selection = typeof decision?.outcome === "object" ? decision.outcome.selection : undefined;
  const answered = itemKey && selection && "componentId" in selection
    && selection.componentId === id && selection.itemKey === itemKey;
  const errors = pending && !disabled && !attempt && Array.isArray(props.validationErrors) ? props.validationErrors as string[] : [];
  // The Bot may name the action, but only the client can identify a retry.
  const retrying = retry && !disabled;
  const describedBy = [controls.noticeId, retrying ? undefined : visibleLabelId, help?.id, errors.length ? errorId : undefined]
    .filter(Boolean).join(" ");
  const actionButton = <Button ref={accessibilityRef} data-card-focus={instanceKey(id, itemKey)} type="button" size="sm" variant={buttonVariants[variant]}
    className={buttonLayout} disabled={disabled || !pending || (Boolean(attempt) && !retry)}
    aria-labelledby={retrying ? labelId : undefined} aria-describedby={describedBy || undefined}
    onClick={() => {
      if (retry) return respond({ card: { messageId, cardId: card.id }, action: retry });
      const values = new Map<string, BotCardValue>();
      for (const fieldId of rule?.fieldIds ?? []) {
        const value = form?.value(fieldId, itemKey);
        if (value !== undefined) values.set(fieldId, value);
      }
      return respond({ card: { messageId, cardId: card.id }, action: {
        version: "1.0",
        action: {
          ...button.event, surfaceId: card.id, sourceComponentId: id, timestamp: new Date().toISOString(),
          metadata: { extensions: { metheus: {
            revision: card.revision,
            ...(itemKey === undefined ? {} : { itemKey }),
            ...(values.size ? { values: Object.fromEntries(values) } : {}),
          } } },
        },
      } });
    }}>
    <span id={labelId}>{retrying ? translate(locale, "conversation.retryAction", { label: button.label }) : button.label}</span>
    {decision?.outcome === "skipped" && controls.outcome === "pending" && <Badge variant="secondary">{translate(locale, "conversation.card.skipped")}</Badge>}
  </Button>;
  return <>
    {actionButton}
    {answered && <Badge variant="secondary">{translate(locale, "conversation.card.answered")}</Badge>}
    {help?.content}
    {errors.length > 0 && <FieldError id={errorId} errors={errors.map(message => ({ message }))} />}
  </>;
}

function field(kind: BotCardFieldKind) {
  return createComponentImplementation(component(kind), ({ props, context, accessibilityRef }) =>
    <ValidatedField id={context.componentModel.id} itemKey={useContext(ItemKey)} accessibilityRef={accessibilityRef}
      kind={kind} props={props} properties={context.componentModel.properties} />);
}

function ValidatedField({ id, itemKey, kind, props, properties, accessibilityRef }: Omit<Parameters<typeof BotCardField>[0], "errorId" | "helpId">) {
  const help = useCardDescription(props);
  const form = useContext(BotCardForm);
  const controls = useContext(CardActions);
  const errorId = useId();
  const conflictId = useId();
  const { locale } = useDisplayLanguage();
  const conflict = form?.conflicts.has(instanceKey(id, itemKey));
  const errors = !form?.disabled(id, itemKey) && Array.isArray(props.validationErrors) ? props.validationErrors as string[] : [];
  const owner = controls?.model.owners.get(id);
  const feedback = owner && controls?.decisions?.get(decisionKey(owner, itemKey))?.feedback;
  const problem = feedback && "code" in feedback.problem && feedback.problem.field === `action.values.${id}`
    && actionMetadata(feedback.input.action?.action)?.itemKey === itemKey ? feedback.problem : undefined;
  const reportVisibleProblem = controls?.reportVisibleProblem;
  useLayoutEffect(() => {
    if (!problem || !reportVisibleProblem) return;
    reportVisibleProblem(problem, true);
    return () => reportVisibleProblem(problem, false);
  }, [problem, reportVisibleProblem]);
  const invalid = errors.length > 0 || Boolean(problem);
  return <div className="flex flex-col gap-1" data-card-focus={instanceKey(id, itemKey)}>
    {help?.content}
    <BotCardField id={id} itemKey={itemKey} kind={kind} props={props} properties={properties}
      accessibilityRef={accessibilityRef} helpId={[help?.id, conflict && conflictId].filter(Boolean).join(" ") || undefined} errorId={invalid ? errorId : undefined} />
    {conflict && <CardDescription role="status" id={conflictId}>{translate(locale, "conversation.card.draftConflict")}</CardDescription>}
    {invalid && <div id={errorId}>
      {errors.length > 0 && <FieldError errors={errors.map(message => ({ message }))} />}
      {problem && <ProblemDisplay problem={problem} variant="field" />}
    </div>}
  </div>;
}

function Revision({ id, children }: { id: string; children: React.ReactNode }) {
  const { model, history, card } = useContext(CardActions)!;
  const key = instanceKey(id, useContext(ItemKey));
  return <CardRevision key={card.revision} id={key} revision={card.revision} values={model.values.get(key)} history={history}>
    {children}
  </CardRevision>;
}

function Metric({ label, value }: { label: unknown; value: unknown }) {
  const previous = usePreviousReading("Metric", value);
  const display = (v: unknown) => typeof v === "number" || typeof v === "string" ? String(v) : "";
  const changed = Boolean(previous && display(previous.value) !== display(value));
  const from = previous?.value;
  return <dl className="flex min-w-0 flex-col gap-1">
    <dt className="text-xs text-muted-foreground">{typeof label === "string" ? label : ""}</dt>
    <dd className="text-lg font-semibold tabular-nums"><Highlight changed={changed}>
      {changed && typeof from === "number" && Number.isFinite(from) && typeof value === "number" && Number.isFinite(value)
        ? <Reading previous={from} value={value} format={String} /> : display(value)}
    </Highlight></dd>
  </dl>;
}

const implementations = [
  createComponentImplementation(component("Text"), ({ props }) => <div className={
    props.variant === "caption" ? "text-xs text-muted-foreground" : undefined
  }><AssistantMarkdown text={typeof props.text === "string" ? props.text : ""} /></div>),
  layout("Row"),
  layout("Column"),
  createComponentImplementation(component("List"), ({ props, buildChild, context, accessibilityRef }) => {
    const model = useContext(CardActions)?.model;
    const rowKey = model?.graph.templates.get(context.componentModel.id)?.rowKey;
    const { children, direction, align: cross } = props as {
      children: (string | { id: string; basePath: string })[];
      direction?: "vertical" | "horizontal"; align?: keyof typeof align;
    };
    return <ul ref={accessibilityRef} role="list" className={cn("flex min-w-0 gap-3", direction === "horizontal" ? "flex-row flex-wrap" : "flex-col",
      align[cross ?? "stretch"])}>
      {children.map((child, index) => {
        // The SDK supplies a data path for each instance, independent of display order.
        const key = rowKey && typeof child !== "string" ? record(resolveA2uiPointer(child.basePath, model?.data))?.[rowKey] : undefined;
        const itemKey = typeof key === "string" ? key : undefined;
        return <li key={itemKey ?? index} className="min-w-0 max-w-full">
          {typeof child === "string" ? buildChild(child) : <ItemKey.Provider value={itemKey}>
            {buildChild(child.id, child.basePath)}
          </ItemKey.Provider>}
        </li>;
      })}
    </ul>;
  }),
  createComponentImplementation(component("Card"), ({ props, buildChild }) =>
    <Card size="sm"><CardContent>{buildChild(props.child)}</CardContent></Card>),
  createComponentImplementation(component("Button"), ({ props, context, accessibilityRef }) =>
    <CardButton id={context.componentModel.id} itemKey={useContext(ItemKey)} props={props} accessibilityRef={accessibilityRef}
      variant={props.variant ?? "default"} />),
  field("TextField"),
  field("CheckBox"),
  field("ChoicePicker"),
  field("Slider"),
  field("DateTimeInput"),
  createComponentImplementation(component("Divider"), ({ props }) => {
    const vertical = props.axis === "vertical";
    return <Separator className={vertical ? "min-h-5" : undefined} orientation={vertical ? "vertical" : "horizontal"} />;
  }),
  createComponentImplementation(component("Badge"), ({ props }) =>
    <Badge variant={props.variant} className="h-auto max-w-full whitespace-normal wrap-anywhere">{typeof props.label === "string" ? props.label : ""}</Badge>),
  createComponentImplementation(component("Progress"), ({ props, context }) =>
    <Revision id={context.componentModel.id}><BotCardProgress {...props} /></Revision>),
  createComponentImplementation(component("Chart"), ({ props, context }) =>
    <Revision id={context.componentModel.id}>
      <div className="contents" data-card-focus={instanceKey(context.componentModel.id, useContext(ItemKey))}><BotCardChart {...props} /></div>
    </Revision>),
  createComponentImplementation(component("Metric"), ({ props, context }) =>
    <Revision id={context.componentModel.id}><Metric label={props.label} value={props.value} /></Revision>),
  createComponentImplementation(component("Table"), ({ props, context, buildChild }) => {
    const id = instanceKey(context.componentModel.id, useContext(ItemKey));
    const controls = useContext(CardActions)!;
    return <Revision id={context.componentModel.id}><BotCardTable {...props as TableProps} id={id} views={controls.tableViews} renderAction={(id, key) =>
      <ItemKey.Provider key={id} value={key}>{buildChild(id)}</ItemKey.Provider>} /></Revision>;
  }),
  createComponentImplementation(component("Tabs"), ({ props, context, buildChild, accessibilityRef }) => {
    const tabs = props.tabs as CardTab[];
    const id = instanceKey(context.componentModel.id, useContext(ItemKey));
    const { selectedTabs } = useContext(CardActions)!;
    const definitions = context.componentModel.properties.tabs as CardTab[];
    const initial = Math.max(0, definitions.findIndex(tab => tab.child === selectedTabs.get(id)));
    return <Tabs defaultValue={initial} onValueChange={value => {
      const selected = definitions[Number(value)];
      if (selected) selectedTabs.set(id, selected.child);
    }} className="min-w-0">
      <TabsList ref={accessibilityRef} className="max-w-full flex-wrap justify-start group-data-horizontal/tabs:h-auto">
        {tabs.map(({ title }, index) => <TabsTrigger key={index} value={index} data-card-focus={JSON.stringify([id, "tab", definitions[index]!.child])}
          className="h-auto min-h-7 max-w-full flex-auto whitespace-normal wrap-anywhere">
          <CardTabTitle title={title} index={index} />
        </TabsTrigger>)}
      </TabsList>
      {tabs.map(({ child }, index) => <TabsContent key={index} value={index} data-card-focus={JSON.stringify([id, "panel", definitions[index]!.child])}
        className="min-w-0 rounded-lg focus-visible:ring-3 focus-visible:ring-ring/50">
        {buildChild(child)}
      </TabsContent>)}
    </Tabs>;
  }),
  createComponentImplementation(component("Icon"), ({ props }) => <BotCardIcon name={props.name} />),
  createComponentImplementation(component("Image"), ({ props, context, accessibilityRef }) => {
    const { url, fit } = context.componentModel.properties as { url: unknown; fit?: keyof typeof imageFits };
    if (typeof url !== "string") return null;
    const { description, variant = "mediumFeature" } = props as {
      description?: unknown;
      variant?: keyof typeof imageVariants;
    };
    // For the A2UI default fill, cap both intrinsic dimensions to preserve the image ratio.
    const size = fit === undefined
      ? "h-auto w-auto max-h-(--image-height) max-w-[min(100%,var(--image-width))]"
      : "h-(--image-height) w-(--image-width) max-w-full";
    return <BotCardImage key={url} src={url} accessibilityRef={accessibilityRef} alt={typeof description === "string" ? description : ""}
      className={cn("rounded-lg", imageVariants[variant], size, imageFits[fit ?? "fill"])} />;
  }),
];
function localizedCatalog(locale: Locale) {
  const { functions, setLocale } = localizedFunctions(locale);
  const catalog = schema.withEntries(implementations.filter(entry => schema.components.has(entry.name)), functions);
  return { catalog, setLocale };
}
const metheusCatalog = extensionSchema.withEntries(implementations.filter(entry => extensionSchema.components.has(entry.name)), []);

function withinDataDepth(value: unknown, remaining: number): boolean {
  if (!value || typeof value !== "object") return true;
  return remaining > 0 && Object.values(value).every(child => withinDataDepth(child, remaining - 1));
}

function cardSurface(card: BotCardPart, catalog: ReturnType<typeof localizedCatalog>["catalog"]) {
  const state = readCardSurface(card);
  if (!state || !withinDataDepth(state.dataModel, 8)) return;
  const { surfaceId, components, dataModel, batches } = state;
  // The message schema owns the envelope. Catalog schemas only see component properties.
  for (const { id, component, "@catalogId": explicit, "@accessibility": accessibility, ...props } of batches.flat()) {
    const source = explicit === extension.catalogId ? extensionSchema : schema;
    if (!isValidUax31Identifier(id) || !source.components.get(component)?.schema.safeParse(props).success) return;
    if (!validCardFunctions(component, { ...props, "@accessibility": accessibility }, true)) return;
    if ((component === "Row" || component === "Column") && !Array.isArray(props.children)) return;
    if (component === "Image" && (typeof props.url !== "string" || !parseHttpsImageUrl(props.url))) return;
  }
  const graph = buildCardGraph(components, dataModel);
  if (!graph) return;
  const byId = new Map(components.map(entry => [entry.id, entry]));
  const buttons = new Map<string, BotCardButton>();
  const formPaths = new Set<string>();
  const draftFields = new Map<string, DraftField>();
  const owners = fieldOwners(card.responses, byId, graph.placements);
  if (!owners) return;
  const fields = new Map<string, { path: string | undefined; kind: BotCardFieldKind; fallback: BotCardValue | undefined }>();
  for (const { id, component, ...props } of components) {
    const placement = graph.placements.get(id)!;
    const template = placement.template;
    const instances: { key?: string | undefined; resolve: ResolveBinding }[] = (template?.items ?? [])
      .map((item, index) => ({ key: template?.keys[index], resolve: bindingResolver(dataModel, item) }));
    if (placement.outside) instances.push({ resolve: bindingResolver(dataModel) });
    const relative = !placement.outside;
    for (const resolve of instances.length ? instances.map(instance => instance.resolve) : [undefined]) {
      if (!validCardContent(component, props, resolve) || !validCardFunctions(component, props, relative, resolve)) return;
      if (component === "Progress") {
        const path = record(props.value)?.["@path"];
        const value = typeof path === "string" ? resolve?.(path) : props.value;
        if (!validProgress(props.min, props.max, value)) return;
      }
      if (component === "Chart" && resolve) {
        const path = record(props.points)?.["@path"];
        if (typeof path !== "string" || !validChartPoints(resolve(path))) return;
      }
      if (component === "Table" && !validTable(props, resolve)) return;
    }
    if (component === "Button") {
      if (typeof props.child !== "string") return;
      if (template && (placement.outside || !template.rowKey)) return;
      for (const { key, resolve } of instances) {
        // A nested event binding must not circumvent sendDataModel: false.
        const button = resolveButton({ component, action: props.action }, byId.get(props.child), path => {
          const value = resolve(path);
          return value === dataModel ? undefined : value;
        });
        if (!button) return;
        buttons.set(instanceKey(id, key), button);
      }
    }
    const path = record(props.value)?.["@path"];
    if (isFormField(component) && typeof path === "string" && graph.frozenBinding(path, placement)) return;
    if (!validFormComponent(component, props, dataModel, formPaths, instances.map(instance => instance.resolve))) return;
    if (isFormField(component) && instances.length) {
      if (!graph.interactive) return;
      const fallback = typeof path !== "string" || initialFieldValue(props, dataModel) !== undefined ? undefined
        : component === "CheckBox" ? false
        : component === "Slider" ? (props.min as number | undefined) ?? 0 : undefined;
      fields.set(id, { kind: component, path: typeof path === "string" ? path : undefined, fallback });
    }
  }
  // This catalog checks v1.0 directives explicitly. The processor's legacy path scan
  // also treats ordinary fields named path as bindings, including inside literal arguments.
  const processor = new MessageProcessor([catalog, metheusCatalog]);
  if (processor.processMessagesWithErrors(card.messages).length) return;
  const surface = processor.model.surfacesMap.get(surfaceId);
  if (!surface || surface.componentsModel.validateReferences({ maxDepth: 49 }).length) return;

  // Resolve revision values and field baselines before applying any local edits.
  // Repeated components follow the record key, independent of display order.
  const context = new DataContext(surface, "");
  const values = new Map<string, CardValues>();
  const tabChildren = new Map<string, string[]>();
  for (const { id, component, ...props } of components) {
    const field = fields.get(id);
    const placement = graph.placements.get(id)!;
    const template = placement.template;
    if (component === "Tabs") {
      const children = (props.tabs as CardTab[]).map(tab => tab.child);
      if (placement.outside) tabChildren.set(id, children);
      template?.keys.forEach(key => tabChildren.set(instanceKey(id, key), children));
    }
    if (["Metric", "Progress", "Chart", "Table"].includes(component)) {
      const capture = (row: DataContext, key?: string) => {
        const property = component === "Chart" ? "points" : component === "Table" ? "rows" : "value";
        const resolved = getValue(row.resolveSignal(props[property]));
        values.set(instanceKey(id, key), { [component]: { ...props, [property]: resolved } });
      };
      if (placement.outside) capture(context);
      if (template?.rowKey) template.keys.forEach((key, index) => capture(context.nested(`${template.path}/${index}`, index), key));
    }
    if (!field) continue;
    const owner = owners.get(id)!;
    for (const [index, key] of (template?.keys ?? [undefined]).entries()) {
      const row = template ? context.nested(`${template.path}/${index}`, index) : context;
      const text = (value: unknown) => {
        if (value === undefined) return;
        const resolved = getValue(row.resolveSignal(value));
        return typeof resolved === "string" ? resolved : undefined;
      };
      const label = text(props.label);
      const choices = Array.isArray(props.options) ? props.options.map(option => text(record(option)?.label)) : undefined;
      draftFields.set(instanceKey(id, key), {
        decision: decisionKey(owner, key),
        identity: JSON.stringify([owner.groupId, key, id, component, field.path]),
        baseline: JSON.stringify([props, initialFieldValue(props, dataModel), label, choices]),
        label: [label ?? id, key].filter(Boolean).join(" · "),
      });
    }
  }
  return { processor, surface, buttons, values, tabChildren, data: dataModel, fields, draftFields, graph, owners, errors: trackRendererErrors(surface) };
}

type ActionResponse = CardResponse & { botAuthored: Extract<CardResponse["botAuthored"], { actionName: string }> };

function isActionResponse(outcome: BotCardProps["outcome"]): outcome is ActionResponse {
  return typeof outcome === "object" && "actionName" in outcome.botAuthored;
}

function storedFieldValue(
  locale: Locale,
  value: unknown,
  prefilled: unknown,
  labels?: Record<string, string>,
): string {
  const names = (options: readonly unknown[]) => options.filter(option => typeof option === "string")
    .map(option => labels && Object.hasOwn(labels, option) ? labels[option] : option).join(", ");
  const entered = record(value);
  if (typeof entered?.text === "string") return entered.text;
  if (entered && "value" in entered) return Array.isArray(entered.value) ? names(entered.value) : displayFieldValue(locale, entered.value);
  const parts = [];
  if (Array.isArray(prefilled)) {
    const removed = new Set(Array.isArray(entered?.removed) ? entered.removed : []);
    const kept = prefilled.filter(value => !removed.has(value));
    if (kept.length) parts.push(translate(locale, "conversation.card.kept", { values: names(kept) }));
  } else if (prefilled !== undefined) {
    parts.push(translate(locale, "conversation.card.kept", { values: displayFieldValue(locale, prefilled) }));
  }
  if (Array.isArray(entered?.added) && entered.added.length) {
    parts.push(translate(locale, "conversation.card.added", { values: names(entered.added) }));
  }
  if (Array.isArray(entered?.removed) && entered.removed.length) {
    parts.push(translate(locale, "conversation.card.removed", { values: names(entered.removed) }));
  }
  return parts.join(", ");
}

function DegradedBotCard({ card, outcome }: ConversationCard<BotCardPart>) {
  const { locale } = useDisplayLanguage();
  const answer = isActionResponse(outcome) ? outcome : undefined;
  const skipped = outcome === "skipped";
  const state = skipped ? "conversation.card.skipped" : outcome === "pending" ? "conversation.card.pending"
    : answer ? "conversation.card.answered" : undefined;
  return <Card size="sm" role="group" aria-label={card.summary} data-skipped={skipped ? "" : undefined}
    className="w-full min-w-0 data-[skipped]:opacity-60">
    <CardHeader>
      <CardTitle className="wrap-anywhere">{card.summary}</CardTitle>
      {state && <CardAction><Badge variant="secondary">{translate(locale, state)}</Badge></CardAction>}
    </CardHeader>
    {answer && <ActionDetails answer={answer} />}
  </Card>;
}

export function ActionAnswer({ answer, summary }: { answer: CardResponse; summary?: string }) {
  const { locale } = useDisplayLanguage();
  if (!isActionResponse(answer)) return null;
  return <Card size="sm" role="group" aria-label={translate(locale, "conversation.card.answeredCard")} className="w-fit max-w-full">
    {summary && <CardHeader><CardTitle className="wrap-anywhere">{summary}</CardTitle></CardHeader>}
    <ActionDetails answer={answer} />
  </Card>;
}

function ActionDetails({ answer }: { answer: ActionResponse }) {
  const { locale } = useDisplayLanguage();
  const entered = answer.enteredValues;
  const prefilled = answer.botAuthored.prefilledValues ?? {};
  const fieldIds = new Set([...Object.keys(entered), ...Object.keys(prefilled)]);
  return <CardContent className="flex min-w-0 flex-col items-start gap-2">
    <Badge className="h-auto max-w-full whitespace-normal wrap-anywhere">{answer.botAuthored.label}</Badge>
    {"itemKey" in answer.selection && answer.selection.itemKey && <span className="wrap-anywhere">{answer.selection.itemKey}</span>}
    {fieldIds.size > 0 && <dl className="flex min-w-0 flex-col gap-1 wrap-anywhere">
      {[...fieldIds].map(id => {
        const fields = answer.botAuthored.fields;
        const field = fields && Object.hasOwn(fields, id) ? fields[id] : undefined;
        const value = Object.hasOwn(entered, id) ? entered[id] : undefined;
        const defaultValue = Object.hasOwn(prefilled, id) ? prefilled[id] : undefined;
        return <div key={id}>
          <dt className="text-muted-foreground">{field?.label ?? id}</dt>
          <dd className="whitespace-pre-wrap">{storedFieldValue(locale, value, defaultValue, field?.optionLabels) || translate(locale, "conversation.card.empty")}</dd>
        </div>;
      })}
    </dl>}
  </CardContent>;
}

type SurfaceCard = Extract<ReplyCard, { kind: "bot_card" | "withdrawn" }>;

export function BotCard({ card, scope, botId, ...props }: Omit<BotCardProps, "card"> & {
  card: SurfaceCard; scope: ConnectionScope; botId: string;
}) {
  const storageKey = draftKey(scope, botId, props.messageId, card.id);
  const { locale } = useDisplayLanguage();
  // Keep the processor across the transition, while unmounting all draft and control state.
  const processor = useRef<MessageProcessor | undefined>(undefined);
  useLayoutEffect(() => {
    if (card.kind !== "withdrawn") return;
    clearCardDraft(storageKey);
    if (card.messages[0]?.deleteSurface?.surfaceId === card.id) processor.current?.processMessagesWithErrors(card.messages);
    processor.current = undefined;
  }, [card, storageKey]);
  const fallback = <UnavailableCard key={card.revision} surfaceId={card.id} reportError={props.reportError} />;
  return <CardLayout key={storageKey}>
    {card.kind === "withdrawn" ? <Card role="status" size="sm">
      <CardHeader>
        <CardTitle>{translate(locale, "conversation.card.withdrawn")}</CardTitle>
        <CardDescription className="whitespace-pre-wrap wrap-anywhere">{card.reason}</CardDescription>
      </CardHeader>
    </Card> : !supportsBotCardCatalog(card) ? <DegradedBotCard {...props} card={card} />
      : <BotCardBoundary revision={card.revision} fallback={fallback}>
        <CurrentBotCard storageKey={storageKey} {...props} card={card} processor={processor} fallback={fallback} />
      </BotCardBoundary>}
  </CardLayout>;
}

function CurrentBotCard(props: BotCardProps & { storageKey: string; fallback: React.ReactNode; processor: React.RefObject<MessageProcessor | undefined> }) {
  const { locale } = useDisplayLanguage();
  const { card, outcome, processor } = props;
  const [{ catalog, setLocale }] = useState(() => localizedCatalog(locale));
  useLayoutEffect(() => setLocale(locale), [locale, setLocale]);
  const model = useMemo(() => cardSurface(card, catalog), [card, catalog]);
  useLayoutEffect(() => { processor.current = model?.processor; }, [processor, model]);
  const failed = useRendererFailed(model?.errors);
  const [tableViews] = useState(() => new Map<string, TableView>());
  const [history] = useState(() => new Map<string, CommittedValues>());
  const [selectedTabs] = useState(() => new Map<string, string>());
  useLayoutEffect(() => {
    for (const id of tableViews.keys()) if (!model?.values.get(id)?.Table) tableViews.delete(id);
    for (const id of history.keys()) if (!model?.values.has(id)) history.delete(id);
    for (const [id, child] of selectedTabs) if (!model?.tabChildren.get(id)?.includes(child)) selectedTabs.delete(id);
  }, [model, tableViews, history, selectedTabs]);
  const descriptionId = useId();
  const { active, removed, conflicts, change, discard } = useCardDraft(props.storageKey, model?.draftFields, props.decisions);
  const [visibleProblems, setVisibleProblems] = useState(() => new Set<DisplayProblem>());
  const reportVisibleProblem = useCallback((problem: DisplayProblem, visible: boolean) => {
    setVisibleProblems(previous => {
      const next = new Set(previous);
      if (visible) next.add(problem);
      else next.delete(problem);
      return next;
    });
  }, []);
  useEffect(() => {
    if (!model || failed || model.fields.size === 0) return;
    const filled = structuredClone(model.data);
    for (const [id, { path, kind, fallback }] of model.fields) {
      if (path === undefined) continue;
      const edit = outcome === "pending" ? active.get(id)?.value : undefined;
      const value = kind === "TextField" && typeof edit === "string" ? edit.trim() : edit ?? fallback;
      if (value === undefined) continue;
      const split = path.lastIndexOf("/");
      const parent = resolvePointer(path.slice(0, split), filled) as object;
      const key = path.slice(split + 1).replaceAll("~1", "/").replaceAll("~0", "~");
      Reflect.set(parent, key, value);
    }
    model.surface.dataModel.set("", filled);
  }, [model, failed, outcome, active]);
  const groups = [...(props.decisions ?? [])];
  const hasLocalLinks = model && [...model.buttons.values()].some(button => button.kind === "link");
  if (isActionResponse(outcome) && groups.length === 1 && !hasLocalLinks && !removed.length) {
    return <ActionAnswer answer={outcome} summary={card.summary} />;
  }
  if (!model || failed) return props.fallback;
  const skipped = outcome === "skipped" && groups.every(([, group]) => group.outcome === "skipped");
  const noticeId = outcome === "pending" && model.graph.interactive ? descriptionId : undefined;
  const respond: CardControls["respond"] = input => {
    const metadata = actionMetadata(input.action?.action);
    const submitted = Object.keys(metadata?.values ?? {}).flatMap(id => {
      const edit = active.get(instanceKey(id, metadata?.itemKey));
      return edit ? [edit.id] : [];
    });
    return props.respond(input, submitted.length ? onDraftAccepted(props.storageKey, submitted) : undefined);
  };
  return <section aria-label={card.summary} data-skipped={skipped ? "" : undefined}
    className="flex w-full max-w-full min-w-0 flex-col gap-2 wrap-anywhere data-[skipped]:opacity-60">
    {skipped && <Badge variant="secondary">{translate(locale, "conversation.card.skipped")}</Badge>}
    <CardActions.Provider value={{ ...props, respond, model, tableViews, selectedTabs, history, noticeId, reportVisibleProblem }}>
      <BotCardForm.Provider value={{ data: model.data,
        value: (id, key) => skipped ? undefined : active.get(instanceKey(id, key))?.value,
        disabled: (id, itemKey) => {
          const owner = model.owners.get(id);
          const group = owner ? props.decisions?.get(decisionKey(owner, itemKey)) : undefined;
          return props.disabled || !group?.available || Boolean(group.attempt);
        },
        setValue: change, conflicts,
      }}>
        <A2uiSurface surface={model.surface} />
      </BotCardForm.Provider>
    </CardActions.Provider>
    {[...active.values(), ...removed].map(edit => <div key={edit.id} className="flex flex-wrap items-center gap-2">
      {edit.removed && <>
        <CardDescription role="status">{translate(locale, "conversation.card.removedField")}</CardDescription>
        <Textarea readOnly aria-label={edit.label} value={Array.isArray(edit.value) ? edit.value.join(", ") : displayFieldValue(locale, edit.value)} />
      </>}
      <CardDescription>{edit.label}</CardDescription>
      <Button type="button" size="sm" variant="outline" disabled={Boolean(props.decisions?.get(edit.decision)?.attempt)}
        aria-label={translate(locale, "conversation.card.discardField", { field: edit.label })}
        onClick={() => discard([edit.id])}>{translate(locale, "conversation.card.discardDraft")}</Button>
    </div>)}
    {groups.map(([id, { feedback, outcome, submitting, available }]) => {
      const event = feedback?.input.action?.action;
      const itemKey = actionMetadata(event)?.itemKey;
      const actionLabel = event && model.buttons.get(instanceKey(event.sourceComponentId, itemKey))?.label;
      const label = actionLabel && itemKey ? `${actionLabel} · ${itemKey}` : actionLabel ?? itemKey;
      return <Fragment key={id}>
        {isActionResponse(outcome) && <ActionAnswer answer={outcome} />}
        {feedback && !visibleProblems.has(feedback.problem) && <div role="group" aria-label={label}>
          {groups.length > 1 && <CardDescription>{label}</CardDescription>}
          <ProblemDisplay problem={feedback.problem} busy={props.disabled || submitting}
            actions={{ ...(props.reload && { reload: props.reload }), ...(available && { retry: () => void respond(feedback.input) }) }} />
        </div>}
      </Fragment>;
    })}
    {noticeId && <CardDescription id={noticeId}>{translate(locale, "conversation.card.answerNotice")}</CardDescription>}
  </section>;
}
