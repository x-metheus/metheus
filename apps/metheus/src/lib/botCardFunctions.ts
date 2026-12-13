import { A2uiExpressionError, Catalog, ExpressionParser, computed, getValue, isSignal, setValue, signal, type FunctionImplementation } from "@a2ui/web_core";
import { ValidationResultSchema } from "@a2ui/web_core/v1_0";
import { createBasicCatalogFunctions } from "@a2ui/web_core/catalogs/basic/v1";
import type { Locale } from "./i18n/locale.ts";
import definition from "../../../../crates/daemon-core/src/cards/bot-card-v1.json";
import { record, type ResolveBinding } from "./botCardActions.ts";
import { validPointer } from "./botCardGraph.ts";

export const schema = Catalog.fromJson(definition);
// After binding, dynamic slots must contain values. A draft object that looks
// like another directive must not pass as a resolved number, string or boolean.
function resolvedSlots(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(resolvedSlots);
  const node = record(value);
  if (!node) return value;
  switch (node.$ref) {
    case "#/$defs/DynamicString":
    case "#/$defs/DataBinding": return { type: "string" };
    case "#/$defs/DynamicNumber": return { type: "number" };
    case "#/$defs/DynamicBoolean": return { type: "boolean" };
    default: return Object.fromEntries(Object.entries(node).map(([key, v]) => [key, resolvedSlots(v)]));
  }
}
const resolvedSchema = Catalog.fromJson({ ...definition, functions: resolvedSlots(definition.functions) });

// Gesture actions are handled exclusively by CardButton through the native bridge.
function localImplementation(fn: FunctionImplementation): FunctionImplementation[] {
  const declared = resolvedSchema.functions.get(fn.name);
  if (!declared || declared.returnType !== fn.returnType || declared.allowedCallers === "agentOnly"
    || fn.allowedCallers === "agentOnly" || declared.requiresUserActivation || fn.requiresUserActivation) return [];
  function checked(value: unknown) {
    if (fn.returnType === "validationResult" ? ValidationResultSchema.safeParse(value).success : typeof value === fn.returnType) return value;
    throw new A2uiExpressionError("Invalid Bot Card function result", fn.name);
  }
  // The SDK implements array length checks, but its Basic schema only accepts strings.
  const argsSchema = fn.name === "length" ? schema.functions.get(fn.name)!.schema : fn.schema;
  return [{ ...fn, schema: argsSchema, allowedCallers: "rendererOnly" as const, execute(args, context, signal) {
    if (!declared.schema.safeParse(args).success) throw new A2uiExpressionError("Invalid Bot Card function arguments", fn.name);
    const result = fn.execute(args, context, signal);
    return isSignal(result) ? computed(() => checked(getValue(result))) : checked(result);
  } }];
}

function functionsForLocale(locale: Locale) {
  return createBasicCatalogFunctions({ locale }).flatMap(localImplementation);
}

// The allowed signatures are identical across languages.
export const localFunctions = functionsForLocale("en");

// Replacing an A2uiSurface remounts its root, losing focus and local navigation.
// Keep the catalog mounted and let the SDK invalidate only localized expressions.
export function localizedFunctions(initial: Locale) {
  const build = (locale: Locale) => new Map(functionsForLocale(locale).map(fn => [fn.name, fn]));
  const current = signal(build(initial));
  const functions = localFunctions.map((fn): FunctionImplementation => {
    if (!["formatNumber", "formatCurrency", "formatDate", "pluralize"].includes(fn.name)) return fn;
    return { ...fn, execute: (args, context, abort) => computed(() => {
      const result = getValue(current).get(fn.name)!.execute(args, context, abort);
      return isSignal(result) ? getValue(result) : result;
    }) };
  });
  let active = initial;
  return { functions, setLocale(locale: Locale) {
    if (locale === active) return;
    active = locale;
    setValue(current, build(locale));
  } };
}

// Check the receiving schema against each nested call's declared result without
// executing any expression. A2UI coerces validation results to their valid flag.
function argument(value: unknown, resolve?: ResolveBinding): unknown {
  if (Array.isArray(value)) return value.map(item => argument(item, resolve));
  const fields = record(value);
  if (typeof fields?.["@path"] === "string" && resolve) {
    const bound = resolve(fields["@path"]);
    // Preserve the type without treating directive-shaped data as a new expression.
    return record(bound) ? {} : bound === undefined ? value : bound;
  }
  if (typeof fields?.["@call"] !== "string") return value;
  if (fields["@call"] === "@index") return 0;
  switch (schema.functions.get(fields["@call"])?.returnType) {
    case "string": return "";
    case "validationResult":
    case "boolean": return false;
    case "number": return 0;
  }
}

// The SDK accepts general A2UI actions. Only the reviewed gesture function
// may reach the native browser command, including when the list is empty.
function validLocalAction(action: Record<string, unknown>): boolean {
  const call = record(action.functionCall);
  const declared = schema.functions.get("openUrl");
  return Object.keys(action).length === 1 && call?.["@call"] === "openUrl"
    && Object.keys(call).length === ("catalogId" in call ? 3 : 2)
    && (!("catalogId" in call) || call.catalogId === schema.id)
    && declared?.returnType === "void" && declared.requiresUserActivation === true
    && (declared.allowedCallers ?? "rendererOnly") === "rendererOnly" && declared.schema.safeParse(call.args).success;
}

export function validCardFunctions(component: string, props: Record<string, unknown>, relative: boolean, resolve?: ResolveBinding): boolean {
  const { action, "@checks": checks, "@catalogId": _catalog, "@accessibility": accessibility, ...properties } = props;
  const { hidden, ...accessibleText } = record(accessibility) ?? {};
  const hiddenCall = record(hidden)?.["@call"];
  if (typeof hiddenCall === "string") {
    const type = schema.functions.get(hiddenCall)?.returnType;
    if (type !== "boolean" && type !== "validationResult") return false;
  }
  const fields = record(action);
  if (fields && "functionCall" in fields && (component !== "Button" || !validLocalAction(fields))) return false;
  const call = record(fields?.functionCall);
  return validDirectives(accessibleText, relative, resolve, true, 1) && validDirectives(hidden, relative, resolve, false, 2)
    && validDirectives(checks, relative, resolve) && validDirectives(properties, relative, resolve, true)
    && validDirectives(call ? call.args : action, relative, resolve);
}

function validDirectives(value: unknown, relative: boolean, resolve?: ResolveBinding, display = false, depth = 0): boolean {
  if (depth > 47) return false;
  const childValid = (child: unknown) => validDirectives(child, relative, resolve, display, depth + 1);
  if (Array.isArray(value)) return value.every(childValid);
  const fields = record(value);
  if (!fields) return true;
  if ("@path" in fields) {
    const path = fields["@path"];
    return Object.keys(fields).length === 1 && typeof path === "string" && validPointer(path, relative);
  }
  if ("@call" in fields) {
    const name = fields["@call"];
    const args = record(fields.args);
    if (name === "@index") {
      if (!relative || display || Object.keys(fields).some(key => key !== "@call" && key !== "args")) return false;
      if (!("args" in fields)) return true;
      if (!args || Object.keys(args).some(key => key !== "offset") || !childValid(args)) return false;
      return !("offset" in args) || typeof argument(args.offset, resolve) === "number"
        || (!resolve && typeof record(args.offset)?.["@path"] === "string");
    }
    const fn = typeof name === "string" && schema.functions.get(name);
    if (!fn || !localFunctions.some(entry => entry.name === name) || !args
      || Object.keys(fields).length !== ("catalogId" in fields ? 3 : 2)
      || ("catalogId" in fields && fields.catalogId !== schema.id)
      || (display && fn.returnType !== "string") || !fn.schema.safeParse(args).success
      || !validDirectives(args, relative, resolve, false, depth + 1)) return false;
    const resolved = Object.fromEntries(Object.entries(args).map(([key, value]) => [key, argument(value, resolve)]));
    return fn.schema.safeParse(resolved).success && (name !== "formatString" || validFormatString(resolved.value, relative, resolve));
  }
  return Object.entries(fields).every(([key, child]) => (!key.startsWith("@") || key.startsWith("@@")) && childValid(child));
}

function validFormatString(template: unknown, relative: boolean, resolve?: ResolveBinding): boolean {
  if (!resolve && record(template)?.["@path"] !== undefined) return true;
  if (typeof template !== "string") return false;
  try {
    return new ExpressionParser().parse(template).every(part => validDirectives(interpolation(part), relative, resolve));
  } catch {
    return false;
  }
}

// The SDK's expression parser uses unprefixed names internally. Normalize its
// AST so interpolations pass the same checks as structured calls.
function interpolation(part: unknown): unknown {
  const node = record(part);
  if (!node) return part;
  if ("path" in node) return { "@path": node.path };
  const args = record(node.args);
  if (!args || node.call === "formatString") throw new Error("Invalid nested interpolation");
  return { "@call": node.call, args: Object.fromEntries(Object.entries(args).map(([k, v]) => [k, interpolation(v)])) };
}
