//! A tool name supplied by the model cannot select an environment. Apply the
//! same operation boundaries to discovery and to direct calls, including retries.
use rig_core::{message::ToolFunction, tool::Tool};
use rig_harness::rig_tools::{Read, Shell};

use super::{
    ATTACH_IMAGES, Device, chinese_desktop_selectors, chinese_mentions_scope, chinese_operation,
    chinese_workspace_clause, located_clauses, mentions_scope, names_desktop, names_workspace,
    normalized_scope, operation_tool, operations, source_scope,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Environment {
    Computer,
    Workspace,
    Desktop,
}

pub(super) struct Selection<'a> {
    steps: Vec<(Environment, &'a str)>,
}

fn ambiguous(text: &str, qualified: bool) -> bool {
    let personal = [
        "my computer",
        "my laptop",
        "local file",
        "local copy",
        "my downloads",
        "my desktop",
        "本机",
        "本地文件",
        "我的电脑",
        "我的下载",
    ];
    let unresolved = [
        "my account",
        "existing account",
        "signed-in account",
        "my file",
        "my contract",
        "我的账号",
        "现有账号",
        "已有账号",
        "我的账户",
        "我的文件",
        "那份文件",
        "那份合同",
    ];
    (!qualified && personal.iter().any(|name| text.contains(name)))
        || unresolved.iter().any(|phrase| text.contains(phrase))
        || (text.contains("the file") && !text.trim_end_matches('.').contains(['.', '/']))
        || text.contains(" or ")
        || text.contains('或')
}

// In a mixed request, `job.py` inside `run python job.py` is a filename,
// never approval to execute `job.py` by itself. Strip only target grammar.
fn computer_step(clause: &str) -> Option<(&'static str, &str)> {
    let clause = clause.trim_start_matches("然后").trim();
    if let Some(qualified) = clause.strip_prefix('在')
        && let Some(end) = qualified.find(['上', '里', '中'])
        && matches!(
            qualified[..end].trim(),
            "bot电脑" | "bot 电脑" | "bot computer"
        )
    {
        return chinese_operation(&qualified[end + '上'.len_utf8()..]);
    }
    if let Some(step) = chinese_operation(clause) {
        return Some(step);
    }
    let action = operation_tool(clause)?;
    let clause = clause
        .strip_prefix("could you ")
        .or_else(|| clause.strip_prefix("can you "))
        .unwrap_or(clause);
    let (_, args) = clause
        .strip_prefix("please ")
        .unwrap_or(clause)
        .split_once(' ')?;
    let args = args.trim_end_matches('.');
    let args = [
        " on the bot computer",
        " on bot computer",
        " in the bot computer",
        " in bot computer",
    ]
    .iter()
    .find_map(|suffix| args.strip_suffix(suffix))
    .unwrap_or(args);
    Some((action, args.trim()))
}

fn exact_command(args: &str, command: &str) -> bool {
    let args = args.trim();
    let quoted = args.chars().next().and_then(|open| {
        args.strip_prefix(open)?
            .strip_suffix(super::closing_quote(open)?)
    });
    args == command || quoted == Some(command)
}

impl<'a> Selection<'a> {
    pub(super) fn new(text: &'a str, devices: &'a [Device]) -> Self {
        let mut steps = Vec::new();
        for (location, clause) in located_clauses(text).flat_map(|(location, part)| {
            operations(part, devices)
                .enumerate()
                .map(move |(index, clause)| (location.filter(|_| index == 0), clause))
        }) {
            let clause = clause
                .trim_start()
                .strip_prefix("then ")
                .unwrap_or(clause)
                .trim();
            let is_desktop = |part: &str| {
                names_desktop(part, devices)
                    || chinese_desktop_selectors(part, devices).next().is_some()
            };
            let desktop = is_desktop(clause) || location.is_some_and(is_desktop);
            let workspace = names_workspace(clause) || location.is_some_and(names_workspace);
            let computer = [
                "bot computer",
                "bot screen",
                "bot 电脑",
                "bot电脑",
                "bot 屏幕",
                "bot屏幕",
            ]
            .iter()
            .any(|name| clause.contains(name));
            if ambiguous(clause, desktop || workspace || computer) {
                return Self { steps: Vec::new() };
            }
            if desktop {
                steps.push((Environment::Desktop, clause));
            }
            if workspace {
                steps.push((Environment::Workspace, clause));
            }
            let action = operation_tool(clause).is_some()
                || chinese_operation(clause.trim_start_matches("然后")).is_some();
            if computer || (!desktop && !workspace && action) {
                steps.push((Environment::Computer, clause));
            }
        }
        if steps.is_empty() {
            steps.push((Environment::Computer, text));
        }
        Self { steps }
    }

    pub(super) fn allows(&self, environment: Environment) -> bool {
        self.steps.iter().any(|(target, _)| *target == environment)
    }

    pub(super) fn single_environment(&self) -> Option<Environment> {
        let target = self.steps.first()?.0;
        self.steps
            .iter()
            .all(|(other, _)| *other == target)
            .then_some(target)
    }

    pub(super) fn requires_source(&self, destination: Environment) -> bool {
        self.steps.iter().any(|&(target, clause)| {
            target != destination
                && (operation_tool(clause) == Some(Read::NAME)
                    || chinese_workspace_clause(clause).is_some_and(|(tool, _)| tool == Read::NAME)
                    || clause.contains("读取")
                    || clause.contains("查看"))
        })
    }

    // A workspace step must not make a different computer's file or command
    // eligible. Device identity and the existing workspace policy still apply.
    pub(super) fn allows_scope(
        &self,
        destination: Environment,
        function: &ToolFunction,
        devices: &[Device],
    ) -> bool {
        let name = function.name.as_str();
        let computer_tool = super::computer_operation(name);
        if (destination == Environment::Computer && computer_tool.is_none())
            || self.single_environment().is_some()
        {
            return true;
        }
        let matches = |scope: &str| {
            let basename = scope.rsplit('/').next().unwrap_or(scope);
            let mut found = false;
            for &(target, clause) in &self.steps {
                let clause = clause.replace('\\', "/");
                let step = (target == Environment::Computer)
                    .then(|| computer_step(&clause))
                    .flatten();
                if !chinese_mentions_scope(&clause, devices, scope)
                    && !step.is_some_and(|(_, args)| mentions_scope(args, scope))
                    && !(target == Environment::Desktop && mentions_scope(&clause, basename))
                {
                    continue;
                }
                if target != destination {
                    return false;
                }
                if target == Environment::Computer
                    && let Some(tool) = computer_tool
                {
                    let Some((action, args)) = step else {
                        return false;
                    };
                    if action != tool || (tool == Shell::NAME && !exact_command(args, scope)) {
                        return false;
                    }
                }
                if target == Environment::Workspace {
                    let tool = if function.name.as_str() == ATTACH_IMAGES {
                        Read::NAME
                    } else {
                        function.name.as_str()
                    };
                    let action = operation_tool(&clause)
                        .or_else(|| chinese_workspace_clause(&clause).map(|(action, _)| action));
                    if action != Some(tool) {
                        return false;
                    }
                }
                found = true;
            }
            found
        };
        if name == ATTACH_IMAGES {
            return function
                .arguments
                .get("paths")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|paths| {
                    paths.iter().all(|path| {
                        path.as_str()
                            .and_then(normalized_scope)
                            .is_some_and(|path| matches(&path))
                    })
                });
        }
        source_scope(
            function,
            super::native_tool(name).or(computer_tool).unwrap_or(name),
        )
        .is_some_and(|scope| matches(&scope))
    }

    pub(super) fn refusal(&self) -> &'static str {
        match self.single_environment() {
            Some(Environment::Computer) => {
                "The selected target is the Bot Computer. Do not switch to the Agent Workspace or a paired device."
            }
            Some(Environment::Workspace) => {
                "Use only the requested Agent Workspace. Ask in Chat before changing targets."
            }
            Some(Environment::Desktop) => {
                "Use only the requested desktop. Ask in Chat which paired desktop, file or account to use."
            }
            _ => {
                "Ask in Chat to clarify the requested device, file or account before acting. Do not guess or switch targets."
            }
        }
    }
}
