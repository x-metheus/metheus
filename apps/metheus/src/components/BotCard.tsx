import { createContext, useContext, useEffect, useId, useMemo, useState } from "react";
import { A2uiSurface, createComponentImplementation } from "@a2ui/react";
import { Catalog, ExpressionParser, MessageProcessor, isValidUax31Identifier } from "@a2ui/web_core";
import { BASIC_FUNCTIONS } from "@a2ui/web_core/catalogs/basic/v1";
import { CreateSurfaceMessageSchema, UpdateComponentsMessageSchema, UpdateDataModelMessageSchema } from "@a2ui/web_core/v1_0";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { FieldError } from "@/components/ui/field";
import { Separator } from "@/components/ui/separator";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import definition from "../../../agent-daemon/src/agent/bot-card-v1.json";
import type { BotCardPart, BotCardValue } from "../lib/agentDaemon.ts";
import { initialFieldValue, isFormField, record, resolveButton, resolvePointer, validFormComponent, type BotCardButton, type BotCardFieldKind } from "../lib/botCardActions.ts";
import type { CardControls, ConversationCard } from "../lib/conversationSession.ts";
import { parseHttpsImageUrl } from "../lib/remoteImageUrl.ts";
import { getShell } from "../lib/shell.ts";
import { AssistantMarkdown } from "./AssistantMarkdown.tsx";
import { BotCardField, BotCardForm } from "./BotCardForm.tsx";
import { BotCardIcon } from "./BotCardIcon.tsx";
import { answerNotice } from "./BotQuestionCard.tsx";
import { RemoteImageElement } from "./RemoteImageElement.tsx";

const schema = Catalog.fromJson({ ...definition, functions: {} });

function component(name: keyof typeof definition.components) {
  const api = schema.components.get(name);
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
        return <div key={index} className="flex min-w-0 flex-col" style={{ flexGrow: weight ?? (main === "stretch" ? 1 : undefined) }}>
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

function BotCardImage({ src, alt, className }: { src: string; alt: string; className: string }) {
  const [failed, setFailed] = useState(false);
  if (failed) return <span role="status" className="text-sm text-muted-foreground">Content unavailable</span>;
  return <RemoteImageElement src={src} alt={alt} className={className} loading="lazy"
    onError={() => setFailed(true)}
    fallback={<span className="text-sm text-muted-foreground">{alt || "Content unavailable"}</span>} />;
}

type ComparisonTable = { headers: string[]; rows: (string | number)[][] };
type CardTab = { title: unknown; child: string };

type BotCardProps = ConversationCard<BotCardPart> & CardControls;
const CardActions = createContext<(BotCardProps & { buttons: Map<string, BotCardButton>; noticeId: string | undefined }) | null>(null);
const buttonVariants = { default: "outline", primary: "default", borderless: "link" } as const;
const buttonLayout = "h-auto min-h-7 whitespace-normal wrap-anywhere";

function CardButton({ id, variant }: { id: string; variant: keyof typeof buttonVariants }) {
  const controls = useContext(CardActions);
  const form = useContext(BotCardForm);
  const [linkError, setLinkError] = useState(false);
  const button = controls?.buttons.get(id);
  if (!controls || !button) return null;
  if (button.kind === "link") return <>
    <Button type="button" size="sm" variant={buttonVariants[variant]} className={buttonLayout} onClick={async () => {
      setLinkError(false);
      try {
        await getShell().browser.open(button.url);
      } catch {
        setLinkError(true);
      }
    }}>{button.label}</Button>
    {linkError && <p role="alert" className="text-sm text-destructive">Could not open link.</p>}
  </>;

  const { card, messageId, outcome, attempt, disabled, respond } = controls;
  const retry = attempt?.card.cardId === card.id && attempt.card.messageId === messageId && attempt.action?.componentId === id
    ? attempt.action : undefined;
  const pending = outcome === "pending";
  return <Button type="button" size="sm" variant={buttonVariants[variant]}
    className={buttonLayout} disabled={disabled || !pending || (Boolean(attempt) && !retry)}
    aria-describedby={controls.noticeId}
    onClick={() => respond({ card: { messageId, cardId: card.id }, action: retry ?? {
      componentId: id,
      ...(form?.values.size ? { values: Object.fromEntries(form.values) } : {}),
    } })}>
    {retry && !disabled ? `Retry ${button.label}` : button.label}
  </Button>;
}

function field(kind: BotCardFieldKind) {
  return createComponentImplementation(component(kind), ({ props, context }) =>
    <ValidatedField id={context.componentModel.id} kind={kind} props={props} properties={context.componentModel.properties} />);
}

function ValidatedField({ id, kind, props, properties }: Omit<Parameters<typeof BotCardField>[0], "errorId">) {
  const form = useContext(BotCardForm);
  const errorId = useId();
  const errors = !form?.disabled && Array.isArray(props.validationErrors) ? props.validationErrors as string[] : [];
  const invalid = errors.length > 0;
  return <div data-invalid={invalid || undefined} className="flex flex-col gap-1">
    <BotCardField id={id} kind={kind} props={props} properties={properties} errorId={invalid ? errorId : undefined} />
    {invalid && <FieldError id={errorId} errors={errors.map(message => ({ message }))} />}
  </div>;
}

const catalog = schema.withEntries([
  createComponentImplementation(component("Text"), ({ props }) => <div className={
    props.variant === "caption" ? "text-xs text-muted-foreground" : undefined
  }><AssistantMarkdown text={typeof props.text === "string" ? props.text : ""} /></div>),
  layout("Row"),
  layout("Column"),
  createComponentImplementation(component("Card"), ({ props, buildChild }) =>
    <Card size="sm"><CardContent>{buildChild(props.child)}</CardContent></Card>),
  createComponentImplementation(component("Button"), ({ props, context }) =>
    <CardButton id={context.componentModel.id} variant={props.variant ?? "default"} />),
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
    <Badge variant={props.variant}>{typeof props.label === "string" ? props.label : ""}</Badge>),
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
  createComponentImplementation(component("Tabs"), ({ props, buildChild }) => {
    const tabs = props.tabs as CardTab[];
    return <Tabs defaultValue={0} className="min-w-0">
      <TabsList className="max-w-full justify-start overflow-x-auto">
        {tabs.map(({ title }, index) => <TabsTrigger key={index} value={index}>
          {typeof title === "string" || typeof title === "number" ? title : `Tab ${index + 1}`}
        </TabsTrigger>)}
      </TabsList>
      {tabs.map(({ child }, index) => <TabsContent key={index} value={index} className="min-w-0">
        {buildChild(child)}
      </TabsContent>)}
    </Tabs>;
  }),
  createComponentImplementation(component("Icon"), ({ props }) => <BotCardIcon name={props.name} />),
  createComponentImplementation(component("Image"), ({ props, context }) => {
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
    return <BotCardImage key={url} src={url} alt={typeof description === "string" ? description : ""}
      className={cn("rounded-lg", imageVariants[variant], size, imageFits[fit ?? "fill"])} />;
  }),
], BASIC_FUNCTIONS.filter(fn => Object.hasOwn(definition.functions, fn.name)));

const pointer = /^(?:\/(?:[^~/]|~[01])*)*$/;
const forbiddenSegment = /^(?:__proto__|constructor|prototype)$/;

function validDirectives(value: unknown, data: Record<string, unknown>, depth = 0): boolean {
  if (depth > 47) return false;
  if (Array.isArray(value)) return value.every(child => validDirectives(child, data, depth + 1));
  if (!value || typeof value !== "object") return true;
  const fields = Object.entries(value);
  if ("@path" in value) {
    const path = value["@path"];
    return fields.length === 1 && typeof path === "string" && pointer.test(path)
      && path.split("/").every(segment => !forbiddenSegment.test(segment));
  }
  if ("@call" in value) {
    if (fields.length !== 2 || typeof value["@call"] !== "string" || !Object.hasOwn(definition.functions, value["@call"])
      || !("args" in value) || !value.args || typeof value.args !== "object" || Array.isArray(value.args)
      || !validDirectives(value.args, data, depth + 1)) return false;
    return value["@call"] !== "formatString" || ("value" in value.args && validFormatString(value.args.value, data));
  }
  return fields.every(([key, child]) => (!key.startsWith("@") || key.startsWith("@@")) && validDirectives(child, data, depth + 1));
}

function validFormatString(template: unknown, data: Record<string, unknown>): boolean {
  if (template && typeof template === "object" && "@path" in template && typeof template["@path"] === "string") {
    if (template["@path"].length < 2) return false;
    template = resolvePointer(template["@path"], data);
  }
  if (typeof template !== "string") return false;
  try {
    return new ExpressionParser().parse(template).every(function supported(part: unknown): boolean {
      if (!part || typeof part !== "object") return true;
      if ("path" in part) return typeof part.path === "string" && !part.path.split("/").some(segment => forbiddenSegment.test(segment));
      return "call" in part && typeof part.call === "string" && part.call !== "formatString"
        && Object.hasOwn(definition.functions, part.call) && "args" in part && !!part.args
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
  if (card.catalogVersion !== definition.catalogVersion || card.messages.length !== 3) return;
  const create = CreateSurfaceMessageSchema.safeParse(card.messages[0]);
  const update = UpdateComponentsMessageSchema.safeParse(card.messages[1]);
  const data = UpdateDataModelMessageSchema.safeParse(card.messages[2]);
  if (!create.success || !update.success || !data.success) return;
  const { surfaceId, catalogId, ...options } = create.data.createSurface;
  const { components } = update.data.updateComponents;
  const { path, value } = data.data.updateDataModel;
  if (surfaceId !== card.id || catalogId !== catalog.id || Object.keys(options).length
    || update.data.updateComponents.surfaceId !== surfaceId || data.data.updateDataModel.surfaceId !== surfaceId
    || path !== "/" || !value || typeof value !== "object" || Array.isArray(value) || !withinDataDepth(value, 8)
    || components.length > 200) return;
  const dataModel = value as Record<string, unknown>;

  const graph = new Map<string, string[]>();
  const byId = new Map(components.map(entry => [entry.id, entry]));
  const buttons = new Map<string, BotCardButton>();
  const formPaths = new Set<string>();
  const fields = new Map<string, { path: string; kind: BotCardFieldKind; fallback?: BotCardValue }>();
  for (const { id, component, ...props } of components) {
    if (!isValidUax31Identifier(id) || graph.has(id)
      || !schema.components.get(component)?.schema.safeParse(props).success
      || !validFormComponent(component, props, dataModel, formPaths)) return;
    const { "@checks": checks, ...properties } = props;
    if (!validDirectives(checks, dataModel)) return;
    const path = record(props.value)?.["@path"];
    if (isFormField(component) && typeof path === "string") {
      const fallback = initialFieldValue(props, dataModel) !== undefined ? undefined
        : component === "CheckBox" ? false
        : component === "Slider" ? (props.min as number | undefined) ?? 0 : undefined;
      fields.set(id, { path, kind: component, ...(fallback !== undefined ? { fallback } : {}) });
    }
    if (component === "Button") {
      const { action, ...rest } = properties;
      const call = record(record(action)?.functionCall);
      if (!validDirectives(rest, dataModel) || !validDirectives(call ? call.args : action, dataModel)) return;
      const button = resolveButton({ component, action }, byId.get(props.child), dataModel);
      if (!button) return;
      buttons.set(id, button);
    } else if (!validDirectives(properties, dataModel)) return;
    if ((component === "Row" || component === "Column") && !Array.isArray(props.children)) return;
    if (component === "Image" && !parseHttpsImageUrl(props.url)) return;
    if (component === "Table" && (props as ComparisonTable).rows.some(row => row.length !== props.headers.length)) return;
    const children = component === "Tabs" ? (props.tabs as CardTab[]).map(tab => tab.child)
      : props.children ?? (props.child === undefined ? [] : [props.child]);
    graph.set(id, children);
  }
  const interactive = Array.from(buttons.values()).some(button => button.kind === "response");
  if (!graph.has("root") || (!interactive && components.some(({ component }) => isFormField(component)))) return;
  // This catalog checks v1.0 directives explicitly. The processor's legacy path scan
  // also treats ordinary fields named path as bindings, including inside literal arguments.
  const processor = new MessageProcessor([catalog]);
  if (processor.processMessagesWithErrors(card.messages).length) return;
  const surface = processor.model.surfacesMap.get(surfaceId);
  if (!surface || surface.componentsModel.validateReferences({ maxDepth: 49 }).length) return;

  // Count rendered instances, including a component reached through multiple parents.
  const sizes = new Map<string, { height: number; instances: number }>();
  function size(id: string): { height: number; instances: number } {
    const cached = sizes.get(id);
    if (cached) return cached;
    const subtree = { height: 1, instances: 1 };
    for (const child of graph.get(id) ?? []) {
      const next = size(child);
      subtree.height = Math.max(subtree.height, next.height + 1);
      subtree.instances += next.instances;
      if (subtree.instances > 2_000) break;
    }
    sizes.set(id, subtree);
    return subtree;
  }
  const root = size("root");
  if (root.height > 50 || root.instances > 2_000) return;
  return { surface, buttons, data: dataModel, fields, interactive };
}

export function BotCard(props: BotCardProps) {
  const { card, outcome } = props;
  const model = useMemo(() => cardSurface(card), [card]);
  const descriptionId = useId();
  const [values, setValues] = useState<ReadonlyMap<string, BotCardValue>>(() => new Map());
  useEffect(() => {
    if (!model || model.fields.size === 0) return;
    const filled = structuredClone(model.data);
    for (const [id, { path, kind, fallback }] of model.fields) {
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
  const answer = typeof outcome === "object" && "actionName" in outcome.botAuthored ? outcome.botAuthored : undefined;
  if (answer) return <Card size="sm" role="group" aria-label="Answered Bot Card" className="w-fit max-w-full">
    <CardHeader><CardTitle className="wrap-anywhere">{card.summary}</CardTitle></CardHeader>
    <CardContent><Badge className="h-auto max-w-full whitespace-normal wrap-anywhere">{answer.label}</Badge></CardContent>
  </Card>;
  if (!model) return null;
  const skipped = outcome === "skipped";
  const noticeId = outcome === "pending" && model.interactive ? descriptionId : undefined;
  return <section aria-label={card.summary} data-skipped={skipped ? "" : undefined}
    className="flex w-full max-w-full min-w-0 flex-col gap-2 data-[skipped]:opacity-60">
    {skipped && <Badge variant="secondary">Skipped</Badge>}
    <CardActions.Provider value={{ ...props, buttons: model.buttons, noticeId }}>
      <BotCardForm.Provider value={{ data: model.data, values: skipped ? new Map() : values,
        disabled: props.disabled || Boolean(props.attempt) || outcome !== "pending",
        setValue: (id, value) => setValues(previous => new Map(previous).set(id, value)),
      }}>
        <A2uiSurface surface={model.surface} />
      </BotCardForm.Provider>
    </CardActions.Provider>
    {noticeId && <CardDescription id={noticeId}>{answerNotice}</CardDescription>}
  </section>;
}
