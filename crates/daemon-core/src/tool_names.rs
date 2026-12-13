//! Stable tool names shared by Precheck, recovery, and logging.

pub(crate) const WORKSPACE_READ: &str = "read";

/// Keep only known names. Dynamic names and user-authored titles may contain secrets.
pub(crate) fn tool_name(name: &str) -> &'static str {
    [
        WORKSPACE_READ,
        "edit",
        "write",
        "shell",
        "desktop_read",
        "desktop_edit",
        "desktop_write",
        "desktop_shell",
        "bot_computer_click",
        "bot_computer_type_text",
        "bot_computer_browser_open",
        "bot_computer_browser_click",
        "bot_computer_browser_download",
        "bot_computer_browser_fill",
        "bot_computer_browser_upload",
        "bot_computer_write",
        "bot_computer_edit",
        "bot_computer_shell",
        "http_request",
        "vault_list",
        "mcp_call",
        "attach_images",
        "ask_question",
        "recall",
        "scheduled_tasks",
        "request_credential",
    ]
    .into_iter()
    .find(|known| *known == name)
    .unwrap_or("tool")
}
