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
    ("en_card", "Please display a card", "show_card"),
    ("zh_card", "请展示卡片", "show_card"),
    ("en_a2ui", "Show an A2UI card", "show_card"),
    ("zh_a2ui", "a2ui卡片", "show_card"),
    (
        "en_components",
        "Show the card reference",
        "card_components",
    ),
    ("zh_components", "有哪些卡片组件？", "card_components"),
    ("en_description", "earlier conversation messages", "recall"),
    ("zh_recall", "搜索聊天记录", "recall"),
    ("zh_library_lookup", "查找知识库里的合同", "library_search"),
    (
        "en_library_lookup",
        "find uploaded documents",
        "library_search",
    ),
    ("zh_library_open", "阅读资料库文档", "library_read"),
    ("en_library_open", "read document section", "library_read"),
    (
        "en_question",
        "Ask a question about my preferences",
        "ask_question",
    ),
    ("zh_question", "向用户提问", "ask_question"),
    ("en_choice_card", "Use a choice card", "ask_question"),
    ("zh_choice_card", "你为什么不用选择卡？", "ask_question"),
    ("en_save", "Save a preference", "remember_user_memory"),
    ("zh_save", "请记住偏好", "remember_user_memory"),
    (
        "en_inspect",
        "View saved preferences",
        "inspect_user_memory",
    ),
    ("zh_inspect", "查看记忆里的偏好", "inspect_user_memory"),
    ("en_forget", "Remove a preference", "forget_user_memory"),
    ("zh_forget", "帮我删除记忆", "forget_user_memory"),
    ("en_duties", "Change ongoing duties", "set_bot_duties"),
    ("zh_duties", "修改你的职责", "set_bot_duties"),
    (
        "en_legacy",
        "Load plan management",
        "discover_scheduled_tasks",
    ),
    ("zh_legacy", "加载计划管理工具", "discover_scheduled_tasks"),
];

pub(super) const WORK: &[Case] = &[
    ("en_delegate", "Delegate work to a specialist", "task"),
    ("zh_delegate", "委派任务给子代理", "task"),
    ("en_message", "Send a message to another agent", "message"),
    ("zh_message", "给子代理发消息", "message"),
    ("en_near_match", "delegated work", "wait"),
    ("zh_wait", "等待子代理的结果", "wait"),
    ("en_status", "Check active work", "work_status"),
    ("zh_status", "查看工作进度", "work_status"),
    ("en_stop", "Please cancel work now", "stop_work"),
    ("zh_stop", "立即停止工作", "stop_work"),
    (
        "en_redirect",
        "Change direction on this task",
        "redirect_work",
    ),
    ("zh_redirect", "调整工作方向", "redirect_work"),
];

pub(super) const IMAGES: &[Case] = &[
    ("en_images", "Send a picture in the reply", "attach_images"),
    ("zh_images", "在回复中附上图片", "attach_images"),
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
