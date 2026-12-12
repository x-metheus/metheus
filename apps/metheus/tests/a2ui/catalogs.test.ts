// Unmodified Apache-2.0 schemas from https://github.com/a2ui-project/a2ui/tree/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/json
import { expect, test } from "bun:test";
import Ajv from "ajv/dist/2020";
import { Catalog, DataContext, DataModel, MessageProcessor } from "@a2ui/web_core";
import { BASIC_FUNCTIONS } from "@a2ui/web_core/catalogs/basic/v1";
import { AgentToRendererMessageSchema, ErrorMessageSchema } from "@a2ui/web_core/v1_0";
import definition from "./catalog_definition.json";
import common from "./common_types.json";
import toRenderer from "./agent_to_renderer.json";
import toAgent from "./renderer_to_agent.json";
import basic from "../../../../crates/daemon-core/src/cards/bot-card-v1.json";
import metheus from "../../../../crates/daemon-core/src/cards/metheus-v1.json";
import surface from "../../../agent-daemon/tests/fixtures/bot-card-surface.json";
import renderError from "../../../agent-daemon/tests/fixtures/bot-card-error.json";
import action from "../../../agent-daemon/tests/fixtures/bot-card-action.json";
import vectors from "../../../agent-daemon/tests/fixtures/bot-cards.json";
import functionVectors from "../../../agent-daemon/tests/fixtures/bot-card-functions.json";
import traffic from "../../../agent-daemon/tests/fixtures/card-function-traffic.json";
import { localFunctions, schema as cardSchema } from "../../src/lib/botCardFunctions.ts";

const ajv = new Ajv({ strict: false, validateFormats: false, inlineRefs: false });
const catalogs = [basic, metheus];
for (const schema of [common, ...catalogs]) ajv.addSchema(schema);
// The official message schemas use catalog.json as the negotiated union. Keep
// each catalog's internal references anchored to its own schema resource.
ajv.addSchema({
  $id: new URL("catalog.json", common.$id).href,
  $defs: {
    anyComponent: { oneOf: catalogs.map(catalog => ({ $ref: `${catalog.$id}#/$defs/anyComponent` })) },
    anyFunction: { $ref: `${basic.$id}#/$defs/anyFunction` },
  },
});

test("the reviewed catalogs satisfy the official A2UI 1.0 catalog definition", () => {
  const validate = ajv.compile(definition);
  expect(Object.keys(basic.components)).toHaveLength(15);
  expect(Object.keys(metheus.components).sort()).toEqual(["Badge", "Chart", "Metric", "Progress", "Table"]);
  for (const catalog of catalogs) {
    expect(validate(catalog), JSON.stringify(validate.errors)).toBe(true);
    expect(catalog.protocolVersion).toBe("1.0");
    expect(catalog.catalogId).toBe(catalog.$id);
    for (const [name, fn] of Object.entries(catalog.functions)) {
      expect(fn.properties["@call"].const).toBe(name);
      expect(BASIC_FUNCTIONS.find(entry => entry.name === name)?.returnType).toEqual(fn.returnType);
    }
  }
});

test("every shipped component has an accepted example and an isolated rejection", () => {
  const accepted = new Set<string>();
  const rejected = new Set<string>();
  for (const { card, error } of vectors) {
    const [root] = card.components;
    if (!error) {
      for (const { component } of card.components) accepted.add(component);
    } else if (card.components.length === 1 && root?.id === "root") {
      // A bad sibling or a missing root says nothing about this component.
      rejected.add(root.component);
    }
  }
  const shipped = catalogs.flatMap(catalog => Object.keys(catalog.components));
  expect(shipped.filter(name => !accepted.has(name))).toEqual([]);
  expect(shipped.filter(name => !rejected.has(name))).toEqual([]);
});

function processor() {
  const schema = Catalog.fromJson(basic);
  const extension = Catalog.fromJson(metheus);
  return new MessageProcessor([
    schema.withEntries([...schema.components.values()], localFunctions),
    extension.withEntries([...extension.components.values()], []),
  ]);
}

test("the official processor resolves the registered catalogs and rejects unknown routing", () => {
  const wire = surface.map(message => AgentToRendererMessageSchema.parse(message));
  const live = processor();
  expect(live.processMessagesWithErrors(wire)).toEqual([]);
  const model = live.model.surfacesMap.get(surface[0]!.createSurface!.surfaceId)!;
  expect(model.dataModel.get("/build/status")).toBe("Ready");
  expect(model.sendDataModel).toBe(false);
  const wrongId = structuredClone(wire);
  const data = wrongId.at(-1)!;
  if ("updateDataModel" in data) data.updateDataModel.surfaceId = "wrong";
  expect(processor().processMessagesWithErrors(wrongId)).not.toHaveLength(0);
  const wrongCatalog = structuredClone(wire);
  const update = wrongCatalog[1]!;
  if ("updateComponents" in update) update.updateComponents.components[0]!.text.catalogId = "unregistered";
  expect(processor().processMessagesWithErrors(wrongCatalog)).not.toHaveLength(0);
});

test("withdrawal removes the updated surface and later patches cannot resurrect it", () => {
  const live = processor();
  const surfaceId = surface[0]!.createSurface!.surfaceId;
  const withdrawal = { version: "1.0", deleteSurface: { surfaceId } };
  expect(ajv.compile(toRenderer)(withdrawal)).toBe(true);
  expect(live.processMessagesWithErrors(surface.map(message => AgentToRendererMessageSchema.parse(message)))).toEqual([]);
  expect(live.model.surfacesMap.has(surfaceId)).toBe(true);
  expect(live.processMessagesWithErrors([AgentToRendererMessageSchema.parse(withdrawal)])).toEqual([]);
  expect(live.model.surfacesMap.has(surfaceId)).toBe(false);
  const late = AgentToRendererMessageSchema.parse(surface.at(-1));
  expect(live.processMessagesWithErrors([late])).toMatchObject([{ error: { surfaceId } }]);
  expect(live.model.surfacesMap.has(surfaceId)).toBe(false);
});

test("a list index can be used as a catalogless numeric argument", () => {
  const validate = ajv.compile({ $ref: `${common.$id}#/$defs/FunctionCall` });
  const call = { "@call": "formatNumber", catalogId: basic.catalogId, args: { value: { "@call": "@index" } } };
  expect(validate(call), JSON.stringify(validate.errors)).toBe(true);
});

test("only a registered call fits the negotiated catalog and every fallback error preserves its ID", () => {
  const agent = ajv.compile(toRenderer);
  const renderer = ajv.compile(toAgent);
  for (const { request, response } of traffic) {
    expect(renderer(request)).toBe(request.callAgentFunction.functionCallId === "local-only");
    expect(agent(response), JSON.stringify(agent.errors)).toBe(true);
    expect(response.agentFunctionResponse.functionCallId).toBe(request.callAgentFunction.functionCallId);
  }
});

test("resolved arguments must be data of the declared type, even when they resemble directives", () => {
  const catalog = cardSchema.withEntries([], localFunctions);
  const context = new DataContext(new DataModel(), "");
  expect(catalog.invoker("formatNumber", { value: 42 }, context)).toBe("42");
  expect(() => catalog.invoker("formatNumber", { value: { "@path": "/amount" } }, context)).toThrow();
});

test("length validates resolved ChoicePicker arrays against both limits", () => {
  const catalog = cardSchema.withEntries([], localFunctions);
  const context = new DataContext(new DataModel(), "");
  const check = (value: string[]) => catalog.invoker("length", { value, min: 1, max: 1 }, context);
  expect(check([])).toMatchObject({ valid: false });
  expect(check(["bolts"])).toMatchObject({ valid: true });
  expect(check(["bolts", "washers"])).toMatchObject({ valid: false });
});

test("the registered renderer functions refuse an agent caller", async () => {
  const catalog = cardSchema.withEntries([...cardSchema.components.values()], localFunctions);
  const processor = new MessageProcessor([catalog]);
  processor.processMessages([{ version: "1.0", createSurface: { surfaceId: "card", catalogId: catalog.id } }]);
  const call = { version: "1.0", callRendererFunction: {
    functionCallId: "forbidden", surfaceId: "card",
    callFunction: { "@call": "formatNumber", catalogId: catalog.id, args: { value: 42 } },
  } };
  expect(ajv.compile(toRenderer)(call)).toBe(true);
  const replies = await processor.processMessagesAsync([AgentToRendererMessageSchema.parse(call)]);
  expect(replies).toMatchObject([{ rendererFunctionResponse: {
    functionCallId: "forbidden", error: { code: "INVALID_FUNCTION_CALL" },
  } }]);
  expect(ajv.compile(toAgent)(replies[0])).toBe(true);
});

test.each([...vectors, ...functionVectors])("A2UI schema and processor classify $name", vector => {
  const { card, schemaError = false, processorError = schemaError } = vector;
  const surfaceId = surface[0]!.createSurface!.surfaceId;
  const components = card.components.map(({ id, component, properties }) => ({
    id, component, ...properties, ...(Object.hasOwn(metheus.components, component) && { "@catalogId": metheus.catalogId }),
  }));
  const message = { version: "1.0", createSurface: { surfaceId, catalogId: basic.catalogId, components, dataModel: card.data, sendDataModel: false } };
  // Catalog validation, SDK processing and Metheus admission have different responsibilities.
  const agent = ajv.compile(toRenderer);
  expect(agent(message), JSON.stringify(agent.errors)).toBe(!schemaError);
  const live = processor();
  const errors = live.processMessagesWithErrors([AgentToRendererMessageSchema.parse(message)]);
  if (processorError) {
    expect(errors[0]?.error.surfaceId).toBe(surfaceId);
  } else {
    expect(errors).toEqual([]);
    expect(live.model.surfacesMap.get(surfaceId)?.sendDataModel).toBe(false);
  }
});

test("the official message schemas accept mixed surfaces and standard actions", () => {
  const agent = ajv.compile(toRenderer);
  const renderer = ajv.compile(toAgent);
  for (const message of surface) expect(agent(message), JSON.stringify(agent.errors)).toBe(true);
  expect(renderer(action), JSON.stringify(renderer.errors)).toBe(true);
  expect(renderer(renderError), JSON.stringify(renderer.errors)).toBe(true);
  expect(ErrorMessageSchema.safeParse(renderError).success).toBe(true);
  expect(agent(renderError)).toBe(false);
  expect(agent(action)).toBe(false);
  expect(renderer(surface[0])).toBe(false);
  expect(agent({ ...surface[0], version: "0.9" })).toBe(false);
});
