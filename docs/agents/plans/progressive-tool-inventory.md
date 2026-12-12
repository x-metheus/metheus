# Native tool inventory during migration

[Progressive Tool Discovery](progressive-tool-discovery.md) starts with these registration policies. `Native::shared` and `Native::root_only` default to deferred loading. A legacy registration keeps its previous offer until its migration. Rig access, device, configuration, reply and Run restrictions still apply to every row.

| Policy | Scope | Names |
| --- | --- | --- |
| Core | Shared | `tool_search`, `task`, `message`, `wait` |
| Core | Root only | `work_status`, `stop_work`, `redirect_work` |
| Deferred | Root only | `scheduled_tasks` |
| Legacy | Root only | `discover_scheduled_tasks`, `set_status`, `set_bot_duties`, `recall`, `remember_user_memory`, `inspect_user_memory`, `forget_user_memory`, `mcp_register` |
| Legacy | Shared | `ask_question`, `show_card`, `card_components`, `attach_images`, `mcp_list`, `mcp_call` |
| Deferred | Shared | `request_credential`, `vault_list`, `http_request`, `web_search`, `web_fetch` |
| Deferred | Shared, Agent Workspace | `read`, `edit`, `write`, `shell` |
| Deferred | Root only, Target Device | `desktop_read`, `desktop_edit`, `desktop_write`, `desktop_shell` |

File, shell, credential and network operations depend on the requested task and destination. Deferring their schemas keeps ordinary chat small without adding a Core Tool. Search checks the workspace, paired sender and online targets, HTTP configuration and Web Search provider availability. Scheduled Runs omit interactive Credential Requests and Target Device tools. Direct attempts still reach the existing recovery handlers for Credential Requests and shell credential attachments.

The shared Core Tools let Agents find capabilities and coordinate delegations. The root controls keep status, cancellation and redirection immediately available while work is underway. Only `tool_search` adds to the initial offer in this step. The [scripted provider fixtures](../../../apps/agent-daemon/tests/conversation/tool_discovery.rs) keep the original names and byte measurements separate from the current expectations.
