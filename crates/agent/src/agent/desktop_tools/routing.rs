//! A tool name supplied by the model cannot select an environment. Apply the
//! same operation boundaries to discovery and to direct calls, including retries.
use rig_core::{message::ToolFunction, tool::Tool};
use rig_harness::rig_tools::Read;

use super::{
    ATTACH_FILES, Device, chinese_desktop_selectors, chinese_mentions_scope, chinese_operation,
    chinese_workspace_clause, located_clauses, mentions_scope, names_computer, names_desktop,
    names_workspace, normalized_scope, operation_tool, request_body, source_scope,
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

// A read can mean a file or a graphical observation. Never route screen
// observations to the host, even when the screen is unavailable.
fn workspace_action(body: &str, operation: &str) -> bool {
    if operation != Read::NAME || body.starts_with("attach ") || body.starts_with("附上") {
        return true;
    }
    let body = body.trim_end_matches(['.', '。']);
    if body.split_whitespace().any(|word| {
        matches!(
            word,
            "window" | "windows" | "title" | "titles" | "screen" | "page" | "tab" | "browser"
        )
    }) || ["窗口", "标题", "屏幕", "网页", "浏览器"]
        .iter()
        .any(|term| body.contains(term))
        || body.contains("://")
    {
        return false;
    }
    body.starts_with("read ") || body.starts_with("读取") || body.contains(['/', '.'])
}

// Preserve explicit screen scopes when matching a mixed request.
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
    let (_, args) = request_body(clause).split_once(' ')?;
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

impl<'a> Selection<'a> {
    pub(super) fn new(text: &'a str, devices: &'a [Device]) -> Self {
        let mut steps = Vec::new();
        for (location, clause) in located_clauses(text, devices) {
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
            let computer = names_computer(clause) || location.is_some_and(names_computer);
            if ambiguous(clause, desktop || workspace || computer) {
                return Self { steps: Vec::new() };
            }
            if desktop {
                steps.push((Environment::Desktop, clause));
            }
            if workspace {
                steps.push((Environment::Workspace, clause));
            }
            if computer {
                steps.push((Environment::Computer, clause));
            } else if !desktop && !workspace {
                let body = request_body(clause.trim_start_matches("然后"));
                let operation =
                    operation_tool(body).or_else(|| chinese_operation(body).map(|(op, _)| op));
                if let Some(operation) = operation {
                    let target = if workspace_action(body, operation) {
                        Environment::Workspace
                    } else {
                        Environment::Computer
                    };
                    steps.push((target, clause));
                }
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
        if destination == Environment::Computer || self.single_environment().is_some() {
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
                if target == Environment::Workspace {
                    let tool = if function.name.as_str() == ATTACH_FILES {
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
        if name == ATTACH_FILES {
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
        source_scope(function, super::native_tool(name).unwrap_or(name))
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
