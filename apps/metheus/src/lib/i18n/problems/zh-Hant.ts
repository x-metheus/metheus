import type { enProblemControls } from "./en.ts";
import { problemMessages } from "./types.ts";

export const zhHantProblems = problemMessages({
  bot_not_found: "找不到這個 Bot。",
  provider_unconfigured: "請先設定模型供應商並選擇模型。",
  provider_switch_confirmation_required: "切換供應商或模型可能會中斷這個 Agent Daemon 上正在工作的 Bot。請先確認再切換。",
  settings_storage_failed: "Agent Daemon 無法讀取或儲存這些設定。",
  settings_request_invalid: "Agent Daemon 無法讀取這次的設定請求。",
  provider_configuration_not_found: "此模型供應商設定已無法使用。請重新載入供應商清單。",
  provider_configuration_changed: "此模型供應商設定已變更。請重新載入後再編輯。",
  provider_revision_invalid: "請重新載入模型供應商設定後再儲存。",
  provider_name_invalid: "請輸入不含控制字元的供應商名稱。",
  provider_base_url_invalid: "請輸入完整的 HTTP 或 HTTPS 基礎網址，且不要包含使用者名稱、密碼、查詢參數或片段。",
  provider_api_key_invalid: "API 金鑰只能包含可列印的 ASCII 字元，且不能有空格。",
  provider_api_key_required: "請輸入這個供應商的 API 金鑰。",
  provider_api_key_must_be_omitted: "若要在不驗證身分的情況下連線，請將 API 金鑰留白。",
  provider_api_key_rejected: "供應商拒絕了這組 API 金鑰。請檢查或更換金鑰。",
  provider_model_invalid: "請輸入模型 ID，開頭和結尾不能有空格，也不能包含控制字元。",
  provider_model_not_listed: "供應商未列出此模型。請重新載入清單並選擇可用的模型。",
  provider_discovery_failed: "無法載入供應商的模型。請檢查基礎網址，或再試一次。",
  provider_model_list_too_large: "供應商的模型清單超過 {max_mib} MiB。請使用傳回較小清單的供應商網址。",
  web_search_api_key_invalid: "網頁搜尋 API 金鑰只能包含可列印的 ASCII 字元，且不能有空格。",
  web_search_default_provider_unconfigured: "請選擇已儲存 API 金鑰的網頁搜尋供應商，或為目前的供應商儲存金鑰。",
});

export const zhHantProblemControls = {
  openProviders: "開啟模型供應商設定",
  openCredentialVault: "開啟憑證庫設定",
  retry: "再試一次",
  reload: "重新載入",
  pairAgain: "重新配對",
  details: "詳細資料",
  readSettings: "無法讀取 Agent Daemon 設定。",
  readProviders: "無法載入已儲存的模型供應商設定。",
  updateProviders: "無法更新模型供應商設定。",
  discoverModels: "無法載入供應商的模型。",
  customProvidersUnavailable: "請更新 Agent Daemon 以使用自訂供應商。",
} satisfies typeof enProblemControls;
