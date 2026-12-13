//! Stable tool names shared by Precheck, recovery, and logging.

use crate::bot_computer::browser;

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
        browser::OPEN,
        browser::CLICK,
        browser::DOWNLOAD,
        browser::FILL,
        browser::UPLOAD,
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
