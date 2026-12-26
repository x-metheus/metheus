use rig_core::catalog::ModelSpec;
use rig_core::completion::{CompletionRequest, SystemPrompt, ToolDefinition};
use rig_core::effect::{EffectKind, FamilyDescriptor, HandlerDescriptor, family, model_key};
use rig_core::message::{
    AssistantContent, AssistantMessage, Opaque, Origin, ProviderCallId, Reasoning, ToolCall,
    ToolFunction, ToolName,
};
use rig_core::operation::Completion;
use rig_core::providers::openai::responses_api::wire::Responses;
use rig_core::providers::registry::ProviderId;
use rig_core::providers::{anthropic::wire::AnthropicConfig, openai::OpenAIConfig};
use rig_core::serve::{Dispatch, ErasedHandler, Reply, Serve};
use rig_core::wire::{Body, Encoded, Mode, Operation, Wire};
use rig_ecs::effects::Handler;
use rig_harness::prelude::{
    Adapted, Admitted, CallOf, Connection, ForAgent, ModelRequest, Outcome, Turn, TurnCall, World,
};
use serde_json::{Value, json};

use super::*;
use crate::agent::memory::{ContextRefusal, fit_subagent_tool_context};

struct MustNotDispatch;

impl Serve for MustNotDispatch {
    type Family = family::Completion;

    fn descriptor(&self) -> HandlerDescriptor {
        HandlerDescriptor {
            key: model_key("openai/gpt-4"),
            family: FamilyDescriptor::Completion {
                model: "openai/gpt-4".into(),
                capabilities: Default::default(),
            },
            layers: Vec::new(),
        }
    }

    async fn serve(&self, _: EffectKind, _: Dispatch) -> Reply {
        panic!("an oversized request reached the model")
    }
}

#[test]
fn unfit_continuation_is_refused_before_start_as_non_retryable_context() {
    let mut world = World::new();
    let tool = call("call_a", json!({}));
    let history = Conversation::from_messages([
        Message::user("fixed user input".repeat(2000)),
        Message::Assistant(AssistantMessage::new(vec![AssistantContent::ToolCall(
            tool.clone(),
        )])),
        results(&[tool], "minimal"),
    ]);
    let agent = world.spawn_empty().id();
    let turn = world
        .spawn(Turn {
            start: history.id(0).unwrap(),
            ..Default::default()
        })
        .id();
    let mut spec = ModelSpec::new(ProviderId::catalog("openai").unwrap(), "gpt-4");
    spec.context_window = Some(4096);
    let call = world
        .spawn((
            TurnCall,
            Admitted,
            CallOf(turn),
            ForAgent(agent),
            Adapted(Connection {
                spec: spec.into(),
                handler: Handler(ErasedHandler::new(MustNotDispatch)),
            }),
            ModelRequest {
                history: Some(history),
                prompt: Some(SystemPrompt::default()),
                ..ModelRequest::new(CompletionRequest::from(Vec::new()))
            },
        ))
        .id();
    world.run_system_cached(fit_subagent_tool_context).unwrap();
    let context = world
        .get::<ContextRefusal>(turn)
        .expect("coded context failure");
    assert!(matches!(context, ContextRefusal::AfterTools));
    let error = world.get::<Outcome>(call).unwrap().0.as_ref().unwrap_err();
    assert_eq!(error.code.as_deref(), Some("turn_context_after_tools"));
    assert!(!error.retryable);
}

fn call(id: &str, args: Value) -> ToolCall {
    ToolCall::new(
        ProviderCallId::new(id).unwrap().into(),
        ToolFunction::new(ToolName::new("lookup").unwrap(), args),
    )
}

fn results(calls: &[ToolCall], body: &str) -> Message {
    Message::tool_results(
        calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                let mut result = call.result(vec![ToolResultContent::text(body)]);
                result.is_error = index == 1;
                result
            })
            .collect(),
    )
}

fn reply(origin: Origin, content: Vec<AssistantContent>) -> Message {
    Message::Assistant(AssistantMessage::new(content).with_origin(origin))
}

fn encoded(wire: &impl Wire<Op = Completion, Payload = Encoded>, history: &Conversation) -> Value {
    let mut request =
        CompletionRequest::from(Vec::new())
            .max_tokens(256)
            .tool(ToolDefinition::new(
                ToolName::new("lookup").unwrap(),
                "lookup",
                json!({"type": "object"}),
            ));
    request.chat_history = history.messages().to_vec();
    let request = Completion::prepare(request, &wire.describe()).unwrap();
    let request = wire.encode(request, Mode::Streaming).unwrap().request;
    let Body::Bytes(bytes) = request.into_body() else {
        panic!("expected a JSON request body")
    };
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn chat_keeps_contiguous_tool_messages_for_every_sibling() {
    let model = "gpt-4.1-mini";
    let calls = [call("call_a", json!({})), call("call_b", json!({}))];
    let original = Conversation::from_messages([
        Message::user("Look it up"),
        reply(
            Origin::new("openai.chat", "openai", model),
            calls
                .iter()
                .cloned()
                .map(AssistantContent::ToolCall)
                .collect(),
        ),
        results(&calls, &"🫠".repeat(4000)),
    ]);
    let mut projection = original.request_view();
    assert!(compact(&mut projection, 0, 2000, &[], |_| false) <= 2000);
    assert!(
        original.messages()[2]
            .results()
            .all(|result| result.content[0].as_text().unwrap().len() > RESULT_BYTES)
    );
    assert_eq!(
        projection.messages()[2]
            .results()
            .map(|result| result.is_error)
            .collect::<Vec<_>>(),
        [false, true]
    );

    let body = encoded(&OpenAIConfig::new("fixture-key").chat(model), &projection);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    for (index, id) in ["call_a", "call_b"].into_iter().enumerate() {
        assert_eq!(messages[1]["tool_calls"][index]["id"], id);
        assert_eq!(messages[index + 2]["role"], "tool");
        assert_eq!(messages[index + 2]["tool_call_id"], id);
        let marker = [OMITTED, OMITTED_ERROR][index];
        assert!(messages[index + 2]["content"].to_string().contains(marker));
    }
}

#[test]
fn dropping_a_tool_exchange_keeps_the_committed_interim_reply_once() {
    let model = "gpt-4.1-mini";
    let interim = "I saved the first record.";
    let tool = call("call_a", json!({"value": "large input ".repeat(4000)}));
    let original = Conversation::from_messages([
        Message::user("Save the records"),
        reply(
            Origin::new("openai.chat", "openai", model),
            vec![
                AssistantContent::text(interim),
                AssistantContent::ToolCall(tool.clone()),
            ],
        ),
        results(&[tool], "saved"),
    ]);
    let committed = original.id(1).unwrap();
    let mut projection = original.request_view();
    assert!(crate::agent::memory::fit_tool_context(
        &mut projection,
        0,
        &SystemPrompt::default(),
        None,
        512,
        &[],
        |id| id == committed,
    ));
    assert_eq!(projection.id(1), Some(committed));
    let body = encoded(&OpenAIConfig::new("fixture-key").chat(model), &projection);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["content"], interim);
    assert!(messages[1].get("tool_calls").is_none());
    assert_eq!(original.messages().len(), 3);
}

#[test]
fn anthropic_preserves_client_status_and_the_native_server_tool_pair() {
    let model = "claude-haiku-4-5-20251001";
    let calls = [call("toolu_a", json!({})), call("toolu_b", json!({}))];
    let native = [
        json!({"type":"server_tool_use", "id":"srvtoolu_1", "name":"web_search", "input":{"query":"test"}}),
        json!({"type":"web_search_tool_result", "tool_use_id":"srvtoolu_1", "content":[{"type":"web_search_result", "url":"https://example.org", "title":"test", "encrypted_content":"cipher"}]}),
    ];
    let content = native
        .iter()
        .cloned()
        .map(|item| AssistantContent::Opaque(Opaque { item, replay: true }))
        .chain(calls.iter().cloned().map(AssistantContent::ToolCall))
        .collect();
    let mut projection = Conversation::from_messages([
        Message::user("Look it up"),
        reply(
            Origin::new("anthropic.messages", "anthropic", model),
            content,
        ),
        results(&calls, &"x".repeat(12000)),
    ]);
    assert!(compact(&mut projection, 0, 2000, &[], |_| false) <= 2000);
    let body = encoded(
        &AnthropicConfig::new("fixture-key").completion(model),
        &projection,
    );
    let assistant = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(assistant[0], native[0]);
    assert_eq!(assistant[1], native[1]);
    let answers = body["messages"][2]["content"].as_array().unwrap();
    assert_eq!(answers.len(), 2);
    for (index, id) in ["toolu_a", "toolu_b"].into_iter().enumerate() {
        assert_eq!(assistant[index + 2]["id"], id);
        assert_eq!(answers[index]["type"], "tool_result");
        assert_eq!(answers[index]["tool_use_id"], id);
        assert_eq!(
            answers[index]["is_error"].as_bool().unwrap_or_default(),
            index == 1
        );
        let marker = [OMITTED, OMITTED_ERROR][index];
        assert!(answers[index]["content"].to_string().contains(marker));
    }
}

#[test]
fn responses_keeps_reasoning_and_native_item_identity_when_results_shrink() {
    let model = "gpt-5.2";
    let origin = Origin::new("openai.responses", "openai", model);
    let calls = [call("call_a", json!({})), call("call_b", json!({}))];
    let reasoning = AssistantContent::Reasoning(Reasoning::new("plan")).with_native(
        json!({"type":"reasoning", "id":"rs_1", "encrypted_content":"cipher", "summary":[]}),
    );
    let content = std::iter::once(reasoning)
        .chain(calls.iter().cloned().enumerate().map(|(index, call)| {
            let wire_id = call.id.wire().to_string();
            AssistantContent::ToolCall(call)
                .with_native(json!({"type":"function_call", "id":format!("fc_{index}"),
            "call_id":wire_id, "name":"lookup", "arguments":"{}", "status":"completed"}))
        }))
        .collect();
    let mut projection = Conversation::from_messages([
        Message::user("Look it up"),
        reply(origin, content),
        results(&calls, &"x".repeat(12000)),
    ]);
    assert!(compact(&mut projection, 0, 2000, &[], |_| false) <= 2000);
    let wire = Responses::new(OpenAIConfig::new("fixture-key"), model).with_store(false);
    let body = encoded(&wire, &projection);
    let input = body["input"].as_array().unwrap();
    assert_eq!(input[1]["id"], "rs_1");
    assert_eq!(input[1]["encrypted_content"], "cipher");
    for (index, id) in ["call_a", "call_b"].into_iter().enumerate() {
        assert_eq!(input[index + 2]["id"], format!("fc_{index}"));
        assert_eq!(input[index + 2]["call_id"], id);
        assert_eq!(input[index + 4]["type"], "function_call_output");
        assert_eq!(input[index + 4]["call_id"], id);
        let marker = [OMITTED, OMITTED_ERROR][index];
        assert!(input[index + 4]["output"].to_string().contains(marker));
    }

    // The Responses handler leaves another connection revision's origin
    // unrecognized. Rig then emits canonical calls without the native items.
    let mut foreign = projection.entry(1).unwrap();
    let Message::Assistant(reply) = Arc::make_mut(&mut foreign.message) else {
        unreachable!()
    };
    reply.origin.as_mut().unwrap().provider = "custom/foreign/1".into();
    projection.splice(1..2, [foreign], Author::plugin("fixture"));
    let body = encoded(&wire, &projection);
    let input = body["input"].as_array().unwrap();
    assert!(
        input
            .iter()
            .all(|item| item["id"] != "rs_1" && item["id"] != "fc_0")
    );
    assert!(
        input
            .iter()
            .any(|item| item["type"] == "function_call_output" && item["call_id"] == "call_a")
    );
}

#[test]
fn admission_keeps_protected_calls_and_reasoning_even_when_the_target_is_impossible() {
    let origin = Origin::new("openai.responses", "custom/same/revision", "gpt-5.2");
    let reasoning = AssistantContent::Reasoning(Reasoning::new("plan")).with_native(
        json!({"type":"reasoning", "id":"rs_1", "encrypted_content":"cipher", "summary":[]}),
    );
    let keep = call("loaded", json!({}));
    let sibling = call("sibling", json!({"query":"x".repeat(8000)}));
    let history = Conversation::from_messages([
        Message::user("Earlier turn"),
        Message::user("Look it up"),
        reply(origin.clone(), vec![reasoning.clone()]),
        reply(
            origin.clone(),
            vec![
                AssistantContent::ToolCall(keep.clone()),
                AssistantContent::ToolCall(sibling.clone()),
            ],
        ),
        results(&[keep.clone(), sibling], "loaded schema"),
    ]);
    let expected = Conversation::from_messages([
        Message::user("Look it up"),
        reply(origin.clone(), vec![reasoning]),
        reply(origin, vec![AssistantContent::ToolCall(keep.clone())]),
        results(std::slice::from_ref(&keep), "loaded schema"),
    ]);
    let protected = std::slice::from_ref(&keep.id);
    let cost = history_tokens(expected.messages());
    assert_eq!(
        admission_cost(&history, 1, 17, 0, protected, |_| false),
        Some(17 + cost)
    );
    assert_eq!(history.messages()[4].results().count(), 2);
    let mut projection = history.request_view();
    assert_eq!(
        compact(&mut projection, 1, cost, protected, |_| false),
        cost
    );
    assert_eq!(&projection.messages()[1..], expected.messages());
}

#[test]
fn removes_the_oldest_complete_group_and_its_preceding_reasoning() {
    let origin = Origin::new("openai.responses", "custom/same/revision", "gpt-5.2");
    let reasoning = AssistantContent::Reasoning(Reasoning::new("plan")).with_native(
        json!({"type":"reasoning", "id":"rs_old", "encrypted_content":"cipher", "summary":[]}),
    );
    let old = [
        call("old_a", json!({"query":"x".repeat(8000)})),
        call("old_b", json!({})),
    ];
    let recent = call("recent", json!({}));
    let mut projection = Conversation::from_messages([
        Message::user("Look it up"),
        reply(origin.clone(), vec![reasoning]),
        reply(
            origin.clone(),
            old.iter()
                .cloned()
                .map(AssistantContent::ToolCall)
                .collect(),
        ),
        results(&old[..1], "old first"),
        results(&old[1..], "old second"),
        reply(origin, vec![AssistantContent::ToolCall(recent.clone())]),
        results(&[recent], "new result"),
    ]);
    let expected = [0, 5, 6].map(|index| projection.id(index).unwrap());
    assert!(compact(&mut projection, 0, 512, &[], |_| false) <= 512);
    assert!(projection.entries().map(|entry| entry.id).eq(expected));

    // Even removing the last complete group cannot make fixed user input fit.
    assert!(compact(&mut projection, 0, 1, &[], |_| false) > 1);
    assert_eq!(projection.messages().len(), 1);
    assert_eq!(projection.id(0), Some(expected[0]));
}
