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
        "library_search",
        "library_read",
        "library_save",
        "library_transcribe",
        "scheduled_tasks",
        "request_credential",
    ]
    .into_iter()
    .find(|known| *known == name)
    .unwrap_or("tool")
}
