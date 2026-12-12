//! Stable case label, model query, eligible target. Add cases alongside each migration.

pub(super) type Case = (&'static str, &'static str, &'static str);

pub(super) const SCHEDULED_TASKS: &[Case] = &[
    (
        "zh_timer",
        "请帮我创建一个定时任务每天打卡",
        "scheduled_tasks",
    ),
    ("zh_plan", "查看我的计划任务有哪些", "scheduled_tasks"),
    (
        "en_reminders",
        "Can you list my reminders?",
        "scheduled_tasks",
    ),
    ("en_schedule", "Help me schedule a task", "scheduled_tasks"),
    ("en_name", "SCHEDULED_TASKS", "scheduled_tasks"),
];

pub(super) const CONVERSATION: &[Case] = &[
    ("en_description", "earlier conversation messages", "recall"),
    ("en_near_match", "delegated work", "wait"),
];

pub(super) const WEB: &[Case] = &[
    ("en_keyword", "Look this up on the internet", "web_search"),
    ("zh_lookup", "请帮我搜索网页上的资料", "web_search"),
    ("en_fetch", "Please open URL from the report", "web_fetch"),
    ("zh_fetch", "帮我读取网页内容", "web_fetch"),
    ("mixed_name", "能用Web Search找一下吗", "web_search"),
    ("zh_collision_search", "网页", "web_search"),
    ("zh_collision_fetch", "网页", "web_fetch"),
    ("zh_prompt", "我想请求凭据", "request_credential"),
    (
        "en_prompt",
        "Ask for a one-time credential",
        "request_credential",
    ),
    ("zh_http", "请调用接口获取数据", "http_request"),
    ("en_http", "Call API for this account", "http_request"),
    ("zh_vault", "查看凭据库里有哪些账号", "vault_list"),
    (
        "en_vault",
        "Find saved credentials for my app",
        "vault_list",
    ),
];
