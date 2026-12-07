import type { enProblemControls } from "./en.ts";
import { problemMessages } from "./types.ts";

export const zhHansProblems = problemMessages({
  bot_not_found: "找不到这个 Bot。",
  provider_unconfigured: "请先配置模型服务商并选择模型。",
  provider_switch_confirmation_required: "切换服务商或模型可能会中断此 Agent Daemon 上正在工作的 Bot。请确认后再切换。",
  settings_storage_failed: "Agent Daemon 无法读取或保存这些设置。",
  settings_request_invalid: "Agent Daemon 无法读取这次设置请求。",
  provider_configuration_not_found: "此模型服务商配置已不可用。请重新加载服务商列表。",
  provider_configuration_changed: "此模型服务商配置已更改。请重新加载后再编辑。",
  provider_revision_invalid: "请重新加载模型服务商配置后再保存。",
  provider_name_invalid: "请输入不含控制字符的服务商名称。",
  provider_base_url_invalid: "请输入完整的 HTTP 或 HTTPS 基础 URL，且不要包含用户名、密码、查询参数或片段。",
  provider_api_key_invalid: "API 密钥只能包含可打印的 ASCII 字符，且不能有空格。",
  provider_api_key_required: "请输入此服务商的 API 密钥。",
  provider_api_key_must_be_omitted: "如需在不验证身份的情况下连接，请将 API 密钥留空。",
  provider_api_key_rejected: "服务商拒绝了此 API 密钥。请检查或更换密钥。",
  provider_model_invalid: "请输入模型 ID，首尾不能有空格，也不能包含控制字符。",
  provider_model_not_listed: "服务商未列出此模型。请重新加载列表并选择可用的模型。",
  provider_discovery_failed: "无法加载服务商的模型。请检查基础 URL，或重试。",
  provider_model_list_too_large: "服务商的模型列表超过 {max_mib} MiB。请使用返回较小列表的服务商 URL。",
  web_search_api_key_invalid: "网页搜索 API 密钥只能包含可打印的 ASCII 字符，且不能有空格。",
  web_search_default_provider_unconfigured: "请选择已保存 API 密钥的网页搜索服务商，或为当前服务商保存密钥。",
});

export const zhHansProblemControls = {
  openProviders: "打开模型服务商设置",
  openCredentialVault: "打开凭据库设置",
  retry: "重试",
  reload: "重新加载",
  pairAgain: "重新配对",
  details: "详细信息",
  readSettings: "无法读取 Agent Daemon 设置。",
  readProviders: "无法加载已保存的模型服务商配置。",
  updateProviders: "无法更新模型服务商配置。",
  discoverModels: "无法加载服务商的模型。",
  customProvidersUnavailable: "请更新 Agent Daemon 以使用自定义服务商。",
} satisfies typeof enProblemControls;
