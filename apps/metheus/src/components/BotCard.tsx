import { createContext, useContext, useEffect, useId, useLayoutEffect, useMemo, useState } from "react";
import { A2uiSurface, createComponentImplementation, type ReactA2uiComponentProps } from "@a2ui/react";
import { Catalog, ExpressionParser, MessageProcessor, isValidUax31Identifier } from "@a2ui/web_core";
import { BASIC_FUNCTIONS } from "@a2ui/web_core/catalogs/basic/v1";
import extension from "../../../../crates/daemon-core/src/cards/metheus-v1.json";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { FieldError } from "@/components/ui/field";
import { Separator } from "@/components/ui/separator";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import definition from "../../../../crates/daemon-core/src/cards/bot-card-v1.json";
import type { BotCardPart, BotCardValue, CardResponse } from "../lib/agentDaemon.ts";
import { bindingResolver, initialFieldValue, isFormField, record, resolveButton, resolvePointer, validFormComponent, type BotCardButton, type BotCardFieldKind, type ResolveBinding } from "../lib/botCardActions.ts";
import { buildCardGraph, forbiddenSegment, instanceKey, readCardSurface, supportsBotCardCatalog, validPointer } from "../lib/botCardGraph.ts";
import type { CardControls, ConversationCard } from "../lib/conversationSession.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../lib/i18n/locale.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { shellNotice, type ShellNotice } from "../lib/problems.ts";
import { parseHttpsImageUrl } from "../lib/remoteImageUrl.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { commands } from "../lib/generated/bindings.ts";
import { AssistantMarkdown } from "./AssistantMarkdown.tsx";
import { BotCardChart, validChartPoints } from "./BotCardChart.tsx";
import { BotCardField, BotCardForm } from "./BotCardForm.tsx";
import { BotCardIcon } from "./BotCardIcon.tsx";
import { BotCardProgress, validProgress } from "./BotCardProgress.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { RemoteImageElement } from "./RemoteImageElement.tsx";

const schema = Catalog.fromJson(definition);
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

type ComparisonTable = { headers: string[]; rows: (string | number)[][] };
type CardTab = { title: unknown; child: string };

function CardTabTitle({ title, index }: { title: unknown; index: number }) {
  const { locale } = useDisplayLanguage();
  return typeof title === "string" || typeof title === "number" ? title : translate(locale, "conversation.card.tab", {
    number: new Intl.NumberFormat(locale).format(index + 1),
  });
}

type BotCardProps = ConversationCard<BotCardPart> & CardControls;
type CardModel = NonNullable<ReturnType<typeof cardSurface>>;
const CardActions = createContext<(BotCardProps & {
  model: CardModel;
  noticeId: string | undefined;
  invalidField: { id: string; itemIndex: number | undefined } | undefined;
  reportVisibleProblem: (problem: DisplayProblem | undefined) => void;
}) | null>(null);
const buttonVariants = { default: "outline", primary: "default", borderless: "link" } as const;
const buttonLayout = "h-auto min-h-7 max-w-full whitespace-normal wrap-anywhere";

// aria-describedby takes precedence over the SDK's aria-description. Include both
// the resolved help text and client-owned notices, dates and errors in that list.
function useCardDescription(props: Record<string, unknown>) {
  const id = useId();
  const help = record(props["@accessibility"])?.description;
  if (typeof help === "string" && help.trim()) return { id, content: <span hidden id={id}>{help}</span> };
}

function CardButton({ id, itemIndex, variant, props, accessibilityRef }: {
  id: string; itemIndex: number | undefined; variant: keyof typeof buttonVariants;
  props: Record<string, unknown>; accessibilityRef: AccessibilityRef;
}) {
  const help = useCardDescription(props);
  const { locale } = useDisplayLanguage();
  const controls = useContext(CardActions);
  const form = useContext(BotCardForm);
  const [linkError, setLinkError] = useState<ShellNotice>();
  const errorId = useId();
  const labelId = useId();
  const button = controls?.model.buttons.get(instanceKey(id, itemIndex));
  if (!controls || !button) return null;
  const override = record(props["@accessibility"])?.label;
  const visibleLabelId = override && override !== button.label ? labelId : undefined;
  if (button.kind === "link") return <>
    <Button ref={accessibilityRef} type="button" size="sm" variant={buttonVariants[variant]} className={buttonLayout}
      aria-describedby={[visibleLabelId, help?.id].filter(Boolean).join(" ") || undefined} onClick={async () => {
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

  const { card, messageId, outcome, attempt, disabled, respond, model } = controls;
  const retry = attempt?.card.cardId === card.id && attempt.card.messageId === messageId
    && attempt.action?.action.sourceComponentId === id
    && attempt.action.action.metadata.extensions.metheus.itemIndex === itemIndex ? attempt.action : undefined;
  const pending = outcome === "pending";
  const errors = !form?.disabled && Array.isArray(props.validationErrors) ? props.validationErrors as string[] : [];
  // The Bot may name the action, but only the client can identify a retry.
  const retrying = retry && !disabled;
  const describedBy = [controls.noticeId, retrying ? undefined : visibleLabelId, help?.id, errors.length ? errorId : undefined]
    .filter(Boolean).join(" ");
  const actionButton = <Button ref={accessibilityRef} type="button" size="sm" variant={buttonVariants[variant]}
    className={buttonLayout} disabled={disabled || !pending || (Boolean(attempt) && !retry)}
    aria-labelledby={retrying ? labelId : undefined} aria-describedby={describedBy || undefined}
    onClick={() => {
      if (retry) return respond({ card: { messageId, cardId: card.id }, action: retry });
      const template = model.graph.placements.get(id)?.template;
      const values = new Map<string, BotCardValue>();
      for (const fieldId of model.fields.keys()) {
        const placement = model.graph.placements.get(fieldId)!;
        const sameItem = itemIndex !== undefined && placement.template === template;
        if (!placement.outside && !sameItem) continue;
        const value = form?.value(fieldId, sameItem ? itemIndex : undefined);
        if (value !== undefined) values.set(fieldId, value);
      }
      return respond({ card: { messageId, cardId: card.id }, action: {
        version: "1.0",
        action: {
          ...button.event, surfaceId: card.id, sourceComponentId: id, timestamp: new Date().toISOString(),
          metadata: { extensions: { metheus: {
            revision: card.revision,
            ...(itemIndex === undefined ? {} : { itemIndex }),
            ...(values.size ? { values: Object.fromEntries(values) } : {}),
          } } },
        },
      } });
    }}>
    <span id={labelId}>{retrying ? translate(locale, "conversation.retryAction", { label: button.label }) : button.label}</span>
  </Button>;
  return <>
    {actionButton}
    {help?.content}
    {errors.length > 0 && <FieldError id={errorId} errors={errors.map(message => ({ message }))} />}
  </>;
}

function field(kind: BotCardFieldKind) {
  return createComponentImplementation(component(kind), ({ props, context, accessibilityRef }) =>
    <ValidatedField id={context.componentModel.id} itemIndex={context.dataContext.index} accessibilityRef={accessibilityRef}
      kind={kind} props={props} properties={context.componentModel.properties} />);
}

function ValidatedField({ id, itemIndex, kind, props, properties, accessibilityRef }: Omit<Parameters<typeof BotCardField>[0], "errorId" | "helpId">) {
  const help = useCardDescription(props);
  const form = useContext(BotCardForm);
  const controls = useContext(CardActions);
  const errorId = useId();
  const errors = !form?.disabled && Array.isArray(props.validationErrors) ? props.validationErrors as string[] : [];
  const problem = controls?.invalidField?.id === id && controls.invalidField.itemIndex === itemIndex
    ? controls.feedback?.problem : undefined;
  const reportVisibleProblem = controls?.reportVisibleProblem;
  useLayoutEffect(() => {
    if (!problem || !reportVisibleProblem) return;
    reportVisibleProblem(problem);
    return () => reportVisibleProblem(undefined);
  }, [problem, reportVisibleProblem]);
  const invalid = errors.length > 0 || Boolean(problem);
  return <div className="flex flex-col gap-1">
    {help?.content}
    <BotCardField id={id} itemIndex={itemIndex} kind={kind} props={props} properties={properties}
      accessibilityRef={accessibilityRef} helpId={help?.id} errorId={invalid ? errorId : undefined} />
    {invalid && <div id={errorId}>
      {errors.length > 0 && <FieldError errors={errors.map(message => ({ message }))} />}
      {problem && <ProblemDisplay problem={problem} variant="field" />}
    </div>}
  </div>;
}

const implementations = [
  createComponentImplementation(component("Text"), ({ props }) => <div className={
    props.variant === "caption" ? "text-xs text-muted-foreground" : undefined
  }><AssistantMarkdown text={typeof props.text === "string" ? props.text : ""} /></div>),
  layout("Row"),
  layout("Column"),
  createComponentImplementation(component("List"), ({ props, buildChild, accessibilityRef }) => {
    const { children, direction, align: cross } = props as {
      children: (string | { id: string; basePath: string })[];
      direction?: "vertical" | "horizontal"; align?: keyof typeof align;
    };
    return <ul ref={accessibilityRef} role="list" className={cn("flex min-w-0 gap-3", direction === "horizontal" ? "flex-row flex-wrap" : "flex-col",
      align[cross ?? "stretch"])}>
      {children.map((child, index) => <li key={index} className="min-w-0 max-w-full">
        {typeof child === "string" ? buildChild(child) : buildChild(child.id, child.basePath)}
      </li>)}
    </ul>;
  }),
  createComponentImplementation(component("Card"), ({ props, buildChild }) =>
    <Card size="sm"><CardContent>{buildChild(props.child)}</CardContent></Card>),
  createComponentImplementation(component("Button"), ({ props, context, accessibilityRef }) =>
    <CardButton id={context.componentModel.id} itemIndex={context.dataContext.index} props={props} accessibilityRef={accessibilityRef}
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
  createComponentImplementation(component("Progress"), ({ props }) => <BotCardProgress {...props} />),
  createComponentImplementation(component("Chart"), ({ props }) => <BotCardChart {...props} />),
  createComponentImplementation(component("Metric"), ({ props }) => <dl className="flex min-w-0 flex-col gap-1">
    <dt className="text-xs text-muted-foreground">{typeof props.label === "string" ? props.label : ""}</dt>
    <dd className="text-lg font-semibold tabular-nums">{["string", "number"].includes(typeof props.value) ? props.value : ""}</dd>
  </dl>),
  createComponentImplementation(component("Table"), ({ props }) => {
    const { headers, rows } = props as ComparisonTable;
    return <Table>
      <TableHeader><TableRow>
        {headers.map((header, index) => <TableHead key={index} scope="col">{header}</TableHead>)}
      </TableRow></TableHeader>
      <TableBody>
        {rows.map((row, index) => <TableRow key={index}>
          {row.map((cell, column) => <TableCell key={column}>{cell}</TableCell>)}
        </TableRow>)}
      </TableBody>
    </Table>;
  }),
  createComponentImplementation(component("Tabs"), ({ props, buildChild, accessibilityRef }) => {
    const tabs = props.tabs as CardTab[];
    return <Tabs defaultValue={0} className="min-w-0">
      <TabsList ref={accessibilityRef} className="max-w-full flex-wrap justify-start group-data-horizontal/tabs:h-auto">
        {tabs.map(({ title }, index) => <TabsTrigger key={index} value={index}
          className="h-auto min-h-7 max-w-full flex-auto whitespace-normal wrap-anywhere">
          <CardTabTitle title={title} index={index} />
        </TabsTrigger>)}
      </TabsList>
      {tabs.map(({ child }, index) => <TabsContent key={index} value={index} className="min-w-0 rounded-lg focus-visible:ring-3 focus-visible:ring-ring/50">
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
const catalog = schema.withEntries(implementations.filter(entry => schema.components.has(entry.name)),
  BASIC_FUNCTIONS.filter(fn => Object.hasOwn(definition.functions, fn.name) && fn.name !== "openUrl")
    // The SDK's length implementation handles arrays, but its Basic schema rejects
    // resolved choices, announcing a false validation error even with items selected.
    .map(fn => fn.name === "length" ? { ...fn, schema: schema.functions.get("length")!.schema } : fn));
const metheusCatalog = extensionSchema.withEntries(implementations.filter(entry => extensionSchema.components.has(entry.name)), []);

function validDirectives(value: unknown, relative: boolean, resolve?: ResolveBinding, depth = 0, display = false): boolean {
  if (depth > 47) return false;
  if (Array.isArray(value)) return value.every(child => validDirectives(child, relative, resolve, depth + 1, display));
  if (!value || typeof value !== "object") return true;
  const fields = Object.entries(value);
  if ("@path" in value) {
    const path = value["@path"];
    return fields.length === 1 && typeof path === "string" && validPointer(path, relative);
  }
  if ("@call" in value) {
    if (fields.length !== ("catalogId" in value ? 3 : 2) || ("catalogId" in value && value.catalogId !== catalog.id)
      || typeof value["@call"] !== "string" || !catalog.functions.has(value["@call"])
      || (display && schema.functions.get(value["@call"])?.returnType !== "string")
      || !schema.functions.get(value["@call"])?.schema.safeParse(record(value)?.args).success
      || !("args" in value) || !value.args || typeof value.args !== "object" || Array.isArray(value.args)
      || !validDirectives(value.args, relative, resolve, depth + 1)) return false;
    return value["@call"] !== "formatString" || ("value" in value.args && validFormatString(value.args.value, resolve));
  }
  return fields.every(([key, child]) => (!key.startsWith("@") || key.startsWith("@@"))
    && validDirectives(child, relative, resolve, depth + 1, display));
}

function validFormatString(template: unknown, resolve?: ResolveBinding): boolean {
  if (template && typeof template === "object" && "@path" in template && typeof template["@path"] === "string") {
    if (!resolve) return true;
    template = resolve(template["@path"]);
  }
  if (typeof template !== "string") return false;
  try {
    return new ExpressionParser().parse(template).every(function supported(part: unknown): boolean {
      if (!part || typeof part !== "object") return true;
      if ("path" in part) return typeof part.path === "string" && !part.path.split("/").some(segment => forbiddenSegment.test(segment));
      return "call" in part && typeof part.call === "string" && part.call !== "formatString"
        && catalog.functions.has(part.call) && "args" in part && !!part.args
        && typeof part.args === "object" && Object.values(part.args).every(supported);
    });
  } catch {
    return false;
  }
}

function withinDataDepth(value: unknown, remaining: number): boolean {
  if (!value || typeof value !== "object") return true;
  return remaining > 0 && Object.values(value).every(child => withinDataDepth(child, remaining - 1));
}

function cardSurface(card: BotCardPart) {
  const state = readCardSurface(card);
  if (!state || !withinDataDepth(state.dataModel, 8)) return;
  const { surfaceId, components, dataModel, batches } = state;
  // The message schema owns the envelope. Catalog schemas only see component properties.
  for (const { id, component, "@catalogId": explicit, "@accessibility": _accessibility, ...props } of batches.flat()) {
    const source = explicit === extension.catalogId ? extensionSchema : schema;
    if (!isValidUax31Identifier(id) || !source.components.get(component)?.schema.safeParse(props).success) return;
    if ((component === "Row" || component === "Column") && !Array.isArray(props.children)) return;
    if (component === "Image" && (typeof props.url !== "string" || !parseHttpsImageUrl(props.url))) return;
    if (component === "Table") {
      const { rows, headers } = props as ComparisonTable;
      if (rows.some(row => row.length !== headers.length)) return;
    }
  }
  const graph = buildCardGraph(components, dataModel);
  if (!graph) return;
  const byId = new Map(components.map(entry => [entry.id, entry]));
  const buttons = new Map<string, BotCardButton>();
  const formPaths = new Set<string>();
  const fields = new Map<string, { path: string | undefined; kind: BotCardFieldKind; fallback: BotCardValue | undefined }>();
  for (const { id, component, ...props } of components) {
    const placement = graph.placements.get(id)!;
    const instances: { index?: number; resolve: ResolveBinding }[] = (placement.template?.items ?? [])
      .map((item, index) => ({ index, resolve: bindingResolver(dataModel, item) }));
    if (placement.outside) instances.push({ resolve: bindingResolver(dataModel) });
    const relative = !placement.outside;
    const { action, "@checks": checks, "@catalogId": _catalog, "@accessibility": accessibility, ...properties } = props;
    const { hidden, ...accessibleText } = record(accessibility) ?? {};
    const hiddenCall = record(hidden)?.["@call"];
    if (typeof hiddenCall === "string") {
      const type = schema.functions.get(hiddenCall)?.returnType;
      if (type !== "boolean" && type !== "validationResult") return;
    }
    const call = record(record(action)?.functionCall);
    for (const resolve of instances.length ? instances.map(instance => instance.resolve) : [undefined]) {
      if (!validDirectives(accessibleText, relative, resolve, 1, true) || !validDirectives(hidden, relative, resolve, 2)
        || !validDirectives(checks, relative, resolve) || !validDirectives(properties, relative, resolve, 0, true)
        || !validDirectives(call ? call.args : action, relative, resolve)) return;
      if (component === "Progress") {
        const path = record(properties.value)?.["@path"];
        const value = typeof path === "string" ? resolve?.(path) : properties.value;
        if (!validProgress(properties.min, properties.max, value)) return;
      }
      if (component === "Chart" && resolve) {
        const path = record(properties.points)?.["@path"];
        if (typeof path !== "string" || !validChartPoints(resolve(path))) return;
      }
    }
    if (component === "Button") {
      if (typeof props.child !== "string") return;
      for (const { index, resolve } of instances) {
        const button = resolveButton({ component, action }, byId.get(props.child), resolve);
        if (!button) return;
        buttons.set(instanceKey(id, index), button);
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

  return { surface, buttons, data: dataModel, fields, graph };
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
  if (entered && "value" in entered) return Array.isArray(entered.value) ? names(entered.value) : String(entered.value);
  const parts = [];
  if (Array.isArray(prefilled)) {
    const removed = new Set(Array.isArray(entered?.removed) ? entered.removed : []);
    const kept = prefilled.filter(value => !removed.has(value));
    if (kept.length) parts.push(translate(locale, "conversation.card.kept", { values: names(kept) }));
  } else if (prefilled !== undefined) {
    parts.push(translate(locale, "conversation.card.kept", { values: String(prefilled) }));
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

export function BotCard(props: BotCardProps) {
  if (!supportsBotCardCatalog(props.card)) return <DegradedBotCard {...props} />;
  return <CurrentBotCard {...props} />;
}

function CurrentBotCard(props: BotCardProps) {
  const { locale } = useDisplayLanguage();
  const { card, outcome } = props;
  const model = useMemo(() => cardSurface(card), [card]);
  const descriptionId = useId();
  const [values, setValues] = useState<ReadonlyMap<string, BotCardValue>>(() => new Map());
  const [visibleFieldProblem, reportVisibleProblem] = useState<DisplayProblem>();
  useEffect(() => {
    if (!model || model.fields.size === 0) return;
    const filled = structuredClone(model.data);
    for (const [id, { path, kind, fallback }] of model.fields) {
      if (path === undefined) continue;
      const edit = outcome === "pending" ? values.get(id) : undefined;
      const value = kind === "TextField" && typeof edit === "string" ? edit.trim() : edit ?? fallback;
      if (value === undefined) continue;
      const split = path.lastIndexOf("/");
      const parent = resolvePointer(path.slice(0, split), filled) as object;
      const key = path.slice(split + 1).replaceAll("~1", "/").replaceAll("~0", "~");
      Reflect.set(parent, key, value);
    }
    model.surface.dataModel.set("", filled);
  }, [model, outcome, values]);
  if (isActionResponse(outcome)) return <ActionAnswer answer={outcome} summary={card.summary} />;
  if (!model) return null;
  const skipped = outcome === "skipped";
  const noticeId = outcome === "pending" && model.graph.interactive ? descriptionId : undefined;
  const feedback = outcome === "pending" ? props.feedback : undefined;
  const problem = feedback?.problem;
  const fieldId = problem && "code" in problem ? problem.field?.match(/^action\.values\.(.+)$/)?.[1] : undefined;
  const action = feedback?.input.action?.action;
  const placement = fieldId && model.graph.placements.get(fieldId);
  const invalidField = fieldId && model.fields.has(fieldId) && placement ? {
    id: fieldId,
    itemIndex: action && placement.template === model.graph.placements.get(action.sourceComponentId)?.template
      ? action.metadata.extensions.metheus.itemIndex : undefined,
  } : undefined;
  // Bound fields share their root data slot. Literal fields have a separate value per row.
  const fieldKey = (id: string, index?: number) => instanceKey(id, model.fields.get(id)?.path === undefined ? index : undefined);
  return <section aria-label={card.summary} data-skipped={skipped ? "" : undefined}
    className="flex w-full max-w-full min-w-0 flex-col gap-2 wrap-anywhere data-[skipped]:opacity-60">
    {skipped && <Badge variant="secondary">{translate(locale, "conversation.card.skipped")}</Badge>}
    <CardActions.Provider value={{ ...props, feedback, model, noticeId, invalidField, reportVisibleProblem }}>
      <BotCardForm.Provider value={{ data: model.data,
        value: (id, index) => skipped ? undefined : values.get(fieldKey(id, index)),
        disabled: props.disabled || Boolean(props.attempt) || outcome !== "pending",
        setValue: (id, index, value) => setValues(previous => new Map(previous).set(fieldKey(id, index), value)),
      }}>
        <A2uiSurface surface={model.surface} />
      </BotCardForm.Provider>
    </CardActions.Provider>
    {feedback && feedback.problem !== visibleFieldProblem && <ProblemDisplay problem={feedback.problem}
      actions={{ ...(props.reload && { reload: props.reload }), retry: () => void props.respond(feedback.input) }} busy={props.disabled} />}
    {noticeId && <CardDescription id={noticeId}>{translate(locale, "conversation.card.answerNotice")}</CardDescription>}
  </section>;
}
