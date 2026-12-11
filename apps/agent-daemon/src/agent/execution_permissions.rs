//! Daemon dispatch permissions attached to an admitted Scheduled Task execution.

use bevy_ecs::system::SystemParam;
use rig_basics::subagents::{MESSAGE, SpawnedAgent, TASK, WAIT};
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::autonomous_tasks::{self, ACTION_OUTPUT_TOKENS, BUDGET_EXHAUSTED};
use super::conversation::{BotAgent, UserMessageSource, owning_bot};
use super::recovery::Journal;
use super::staged_reply::CARD_TOOLS;
use crate::approvals::Source;
use crate::logging::agent_wait;
use crate::store::scheduled_tasks::ReportingMode;

/// Model feedback for operations forbidden by the Run’s read-only mode.
pub(crate) const READ_ONLY_REFUSAL: &str =
    "This Scheduled Task is read-only. Report findings or suggest the change in the Conversation.";

/// Permission selected for the plan and snapshotted when a Trigger starts a Run.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub(crate) enum PermissionMode {
    /// Use the Daemon’s normal tool approvals and access checks.
    #[default]
    Normal,
    /// Allow verified reads and internal Run coordination under current approvals.
    ReadOnly,
}

impl PermissionMode {
    fn allows_tool(self, name: &str) -> bool {
        self == Self::Normal
            || CARD_TOOLS.contains(&name)
            || matches!(
                name,
                TASK | MESSAGE
                    | WAIT
                    | crate::host_tools::READ
                    | super::reply_images::NAME
                    | super::web_fetch::NAME
                    | super::http_request::LIST
                    | super::http_request::REQUEST
                    | crate::web_search::NAME
                    | crate::mcp::LIST
                    | crate::mcp::CALL
                    // This tool's Run handler always refuses capture and records recovery guidance.
                    | super::credential_requests::NAME
            )
    }

    /// Check built-in Precheck operations before accessing the workspace.
    ///
    /// # Errors
    ///
    /// Returns a refusal if a read-only Run requests an operation outside the allowed set.
    pub(crate) fn check_precheck(self, name: &str) -> Result<(), &'static str> {
        // Prechecks have their own adapters. Each must declare its operation and
        // pass both this permission gate and the adapter's current approval policy.
        self.allows_tool(name)
            .then_some(())
            .ok_or(READ_ONLY_REFUSAL)
    }
}

/// The original Run and its approval context survive plan edits or deletion.
#[derive(Component, Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ExecutionScope {
    pub(crate) task: Uuid,
    pub(crate) run: Uuid,
    pub(crate) mode: PermissionMode,
    pub(crate) request: Option<i64>,
    #[serde(default)]
    pub(crate) autonomous: bool,
    #[serde(default)]
    pub(crate) reporting_mode: ReportingMode,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) precheck_failure: bool,
}

impl ExecutionScope {
    pub(crate) fn reports_new_findings(self) -> bool {
        !self.precheck_failure
            && (self.autonomous || self.reporting_mode == ReportingMode::NewFindings)
    }

    /// Use the authored request or exact saved duty that authorized the plan.
    pub(crate) fn approval_source(self, bot: Uuid) -> Option<Source> {
        let source = UserMessageSource {
            bot,
            message_id: self.request?,
        };
        Some(if self.autonomous {
            Source::Duties(source)
        } else {
            Source::User(source)
        })
    }
}

/// Resolve the Scheduled Task scope of a call or Agent.
#[derive(SystemParam)]
pub(crate) struct ExecutionScopes<'w, 's> {
    scopes: Query<'w, 's, &'static ExecutionScope>,
    parents: Query<'w, 's, &'static SpawnedBy>,
}

impl ExecutionScopes<'_, '_> {
    pub(super) fn for_agent(&self, mut agent: Entity) -> Option<ExecutionScope> {
        loop {
            if let Ok(scope) = self.scopes.get(agent) {
                return Some(*scope);
            }
            agent = self.parents.get(agent).ok()?.parent();
        }
    }

    /// Use the scope attached to a Scheduled Action spawn or inherit the calling Agent’s scope.
    pub(crate) fn for_call(&self, call: Entity, agent: Entity) -> Option<ExecutionScope> {
        self.scopes
            .get(call)
            .ok()
            .copied()
            .or_else(|| self.for_agent(agent))
    }

    /// Scheduled provenance is for approvals and account selection. Chat-only grants still
    /// require the current model call's authored input and delivery context.
    pub(crate) fn approval_source(
        &self,
        call: Entity,
        agent: Entity,
        bot: Uuid,
        source: Option<&UserMessageSource>,
    ) -> Option<Source> {
        match self.for_call(call, agent) {
            Some(scope) if scope.autonomous => scope.approval_source(bot),
            scope => source
                .copied()
                .map(Source::User)
                .or_else(|| scope?.approval_source(bot)),
        }
    }
}

pub(super) fn install(app: &mut App) {
    app.add_observer(on_spawned).add_systems(
        AgentPass,
        (
            guard.in_set(Stage::Gate),
            omit_writes.in_set(PrepareSystems::Edit),
        ),
    );
}

pub(super) fn install_budget(app: &mut App) {
    app.add_systems(AgentPass, reserve_model.in_set(GateSystems::After));
}

#[derive(Component)]
struct ReservedModelBudget;

type UnreservedModelCalls = (ReadyToStart, Without<ReservedModelBudget>);

fn reserve_model(
    mut calls: Query<
        (
            Entity,
            &ForAgent,
            &Adapted,
            &mut ModelRequest,
            &mut Decision,
        ),
        UnreservedModelCalls,
    >,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    scopes: ExecutionScopes,
    journal: Res<Journal>,
    mut commands: Commands,
) {
    for (call, &ForAgent(agent), adapted, mut model, mut decision) in &mut calls {
        if decision.is_decided()
            || !scopes
                .for_agent(agent)
                .is_some_and(|scope| scope.autonomous)
        {
            continue;
        }
        let request = model.request_mut();
        request.max_tokens = Some(
            request
                .max_tokens
                .unwrap_or(ACTION_OUTPUT_TOKENS)
                .min(ACTION_OUTPUT_TOKENS),
        );
        if owning_bot(agent, &agents).is_some_and(|bot| {
            let request = adapted.sent(&model);
            agent_wait("reserve_autonomous_tokens", || {
                autonomous_tasks::reserve(&journal.store, bot, &request)
            })
            .is_ok()
        }) {
            commands.entity(call).insert(ReservedModelBudget);
        } else {
            decision.decide(
                Decider::plugin("scheduled_tasks"),
                Outcome::refused(BUDGET_EXHAUSTED),
            );
        }
    }
}

fn on_spawned(
    added: On<Add<SpawnedAgent>>,
    requests: Query<(&SpawnedAgent, &ExecutionScope)>,
    mut commands: Commands,
) {
    if let Ok((&SpawnedAgent(agent), scope)) = requests.get(added.entity) {
        commands.entity(agent).insert(*scope);
    }
}

fn omit_writes(
    mut requests: Query<(&ForAgent, &mut ModelRequest), Added<ModelRequest>>,
    scopes: ExecutionScopes,
) {
    for (&ForAgent(agent), mut model) in &mut requests {
        if scopes
            .for_agent(agent)
            .is_some_and(|scope| scope.mode == PermissionMode::ReadOnly)
        {
            model
                .request_mut()
                .tools
                .retain(|tool| PermissionMode::ReadOnly.allows_tool(tool.name.as_str()));
        }
    }
}

fn guard(
    mut calls: Query<(Entity, &ForAgent, &ToolRequest, &mut Decision), ReadyToStart>,
    scopes: ExecutionScopes,
    agents: Query<(Entity, &AgentId)>,
) {
    for (call, &ForAgent(agent), tool, mut decision) in &mut calls {
        let Some(scope) = scopes.for_call(call, agent) else {
            continue;
        };
        if decision.is_decided() || scope.mode == PermissionMode::Normal {
            continue;
        }
        let function = &tool.call.function;
        let name = function.name.as_str();
        // Shell adapters refuse attachments for any Run and supply their own recovery guidance.
        if !scope.mode.allows_tool(name)
            && !crate::host_tools::credential_attempt(name, &function.arguments)
            && !crate::desktop_tools::credential_attempt(function)
        {
            decision.decide(
                Decider::plugin("scheduled_tasks"),
                Outcome::refused(READ_ONLY_REFUSAL),
            );
        } else if name == MESSAGE && !message_stays_in_scope(scope, tool, &agents, &scopes) {
            // Rig messages can steer the recipient's Turn. Keep messages within the same Run.
            decision.decide(Decider::plugin("scheduled_tasks"), Outcome::refused(
                "A read-only Scheduled Task can message only agents in its Run. Use the final answer to report to the Conversation.",
            ));
        }
    }
}

fn message_stays_in_scope(
    scope: ExecutionScope,
    tool: &ToolRequest,
    agents: &Query<(Entity, &AgentId)>,
    scopes: &ExecutionScopes,
) -> bool {
    let Some(target) = tool
        .call
        .function
        .arguments
        .get("agent")
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    let target = target.trim();
    let mut matches = agents
        .iter()
        .filter(|(_, id)| id.0 == target || id.short() == target);
    matches
        .next()
        .is_some_and(|(agent, _)| scopes.for_agent(agent) == Some(scope))
        && matches.next().is_none()
}

#[cfg(test)]
mod tests {
    use bevy_ecs::relationship::Relationship;
    use rig_core::message::{ToolCall, ToolFunction, ToolName};
    use serde_json::{Value, json};

    use super::*;

    fn tool(world: &mut World, agent: Entity, name: &str, arguments: Value) -> Entity {
        let function = ToolFunction::new(ToolName::new(name).unwrap(), arguments);
        world
            .spawn((
                ToolRequest {
                    call: ToolCall::from_wire("", function),
                },
                ForAgent(agent),
                Admitted,
            ))
            .id()
    }

    fn child_of(parent: Entity) -> SpawnedBy {
        Relationship::from(parent)
    }

    #[test]
    fn rig_gate_restricts_the_action_nested_agents_and_detached_retries() {
        let mut app = App::new();
        install(&mut app);
        let world = app.world_mut();
        let scope = ExecutionScope {
            task: Uuid::new_v4(),
            run: Uuid::new_v4(),
            mode: PermissionMode::ReadOnly,
            request: Some(42),
            autonomous: true,
            reporting_mode: ReportingMode::NewFindings,
            precheck_failure: false,
        };
        let root = world.spawn(AgentId("chat-root".into())).id();
        let action = world.spawn((AgentId("action".into()), child_of(root))).id();
        world.spawn((SpawnedAgent(action), scope));
        let child = world
            .spawn((AgentId("child".into()), child_of(action)))
            .id();
        let grandchild = world.spawn(child_of(child)).id();
        let normal = world
            .spawn((
                child_of(root),
                ExecutionScope {
                    mode: PermissionMode::Normal,
                    ..scope
                },
            ))
            .id();
        let scheduled_subagent = world.spawn(child_of(root)).id();
        world.spawn((SpawnedAgent(scheduled_subagent), scope));

        let mut blocked = Vec::new();
        for (agent, name) in [
            (action, "write"),
            (child, "shell"),
            (grandchild, "desktop_read"),
            (grandchild, "mcp_register"),
            (scheduled_subagent, "edit"),
        ] {
            blocked.push(tool(world, agent, name, json!({})));
        }
        blocked.push(tool(
            world,
            grandchild,
            MESSAGE,
            json!({"agent": "chat-root"}),
        ));
        let scoped_call = tool(world, root, "write", json!({}));
        let encoded = serde_json::to_string(&scope).unwrap();
        world
            .entity_mut(scoped_call)
            .insert(serde_json::from_str::<ExecutionScope>(&encoded).unwrap());
        blocked.push(scoped_call);

        let mut allowed = Vec::new();
        for name in [
            crate::host_tools::READ,
            super::super::reply_images::NAME,
            super::super::http_request::LIST,
            super::super::http_request::REQUEST,
            super::super::credential_requests::NAME,
            super::super::web_fetch::NAME,
            crate::web_search::NAME,
            crate::mcp::LIST,
            crate::mcp::CALL,
            TASK,
            WAIT,
        ] {
            allowed.push(tool(world, grandchild, name, json!({})));
        }
        allowed.push(tool(world, action, MESSAGE, json!({"agent": "child"})));
        allowed.push(tool(world, root, "write", json!({})));
        allowed.push(tool(world, normal, "write", json!({})));
        world.run_schedule(AgentPass);
        for call in blocked {
            assert!(
                world
                    .get::<Decision>(call)
                    .unwrap()
                    .get()
                    .unwrap()
                    .tool_result()
                    .is_refused()
            );
        }
        for call in allowed {
            assert!(!world.get::<Decision>(call).unwrap().is_decided());
        }
    }
}
