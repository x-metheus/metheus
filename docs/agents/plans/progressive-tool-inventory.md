# Native tool inventory during migration

[Progressive Tool Discovery](progressive-tool-discovery.md) starts with these registration policies. `Native::shared` and `Native::root_only` default to deferred loading. A legacy registration keeps its previous offer until its migration. Rig access, device, configuration, reply and Run restrictions still apply to every row.

| Policy | Scope | Names |
| --- | --- | --- |
| Core | Shared | `tool_search`, `task`, `message`, `wait` |
| Core | Root only | `work_status`, `stop_work`, `redirect_work` |
| Deferred | Root only | `scheduled_tasks`, `discover_scheduled_tasks`, `set_status`, `set_bot_duties`, `recall`, `remember_user_memory`, `inspect_user_memory`, `forget_user_memory` |
| Deferred | Shared, reply required | `ask_question`, `show_card`, `card_components`, `attach_images` (also requires workspace read access) |
| Legacy | Root only | `mcp_register` |
| Legacy | Shared | `request_credential`, `vault_list`, `http_request`, `web_search`, `web_fetch`, `mcp_list`, `mcp_call` |
| Legacy | Shared, Agent Workspace | `read`, `edit`, `write`, `shell` |
| Legacy | Root only, Target Device | `desktop_read`, `desktop_edit`, `desktop_write`, `desktop_shell` |

Scheduled Runs retain the existing `desktop_shell` exception subject to Run permissions. The [scripted provider fixtures](../../../apps/agent-daemon/tests/conversation/tool_discovery.rs) keep the original names and byte measurements separate from current expectations. Both `tool_search` and direct calls to `discover_scheduled_tasks` can load `scheduled_tasks`.

### Conversation controls

The two [work control scenarios](../../../apps/agent-daemon/tests/conversation/work_control.rs) and the [interleaved Subagent report](../../../apps/agent-daemon/tests/conversation/subagent_reports.rs) exercise `task` eight times, `wait` three times and `message` once. Their definitions cost 3,672 bytes together in the Chat Completions fixture, excluding array punctuation. Keeping them shared avoids separate searches when Agents delegate and coordinate nested work.

The same scripts redirect twice, check status once and stop work once. These three root definitions cost 1,673 bytes together. Keeping them immediately available lets a user check, correct or cancel work while it is still running. These counts describe scripted use only.
