import type { enProblemControls } from "./en.ts";
import { problemMessages } from "./types.ts";

export const jaProblems = problemMessages({
  bot_not_found: "この Bot は見つかりませんでした。",
  provider_unconfigured: "続行するには、プロバイダーを設定してモデルを選択してください。",
  provider_switch_confirmation_required: "プロバイダーやモデルを切り替えると、この Agent Daemon で作業中の Bot が中断される場合があります。続行するには切り替えを確認してください。",
  settings_storage_failed: "Agent Daemon は設定を読み込み、または保存できませんでした。",
  settings_request_invalid: "Agent Daemon は設定のリクエストを読み取れませんでした。",
  provider_configuration_not_found: "このプロバイダー設定は利用できなくなりました。プロバイダーの一覧を再読み込みしてください。",
  provider_configuration_changed: "プロバイダー設定が変更されました。再読み込みしてから編集してください。",
  provider_revision_invalid: "プロバイダー設定を再読み込みしてから保存してください。",
  provider_name_invalid: "制御文字を含まないプロバイダー名を入力してください。",
  provider_base_url_invalid: "HTTP または HTTPS の完全なベース URL を入力してください。ユーザー名、パスワード、クエリ、フラグメントは含めないでください。",
  provider_api_key_invalid: "API キーには、スペースを除く印字可能な ASCII 文字を使用してください。",
  provider_api_key_required: "このプロバイダーの API キーを入力してください。",
  provider_api_key_must_be_omitted: "認証なしで接続するには、API キーを空欄にしてください。",
  provider_api_key_rejected: "プロバイダーが API キーを拒否しました。キーを確認するか、入力し直してください。",
  provider_model_invalid: "前後にスペースがなく、制御文字を含まないモデル ID を入力してください。",
  provider_model_not_listed: "このモデルはプロバイダーの一覧にありません。一覧を再読み込みし、利用可能なモデルを選択してください。",
  provider_discovery_failed: "プロバイダーのモデル一覧を取得できませんでした。ベース URL を確認するか、もう一度お試しください。",
  provider_model_list_too_large: "プロバイダーのモデル一覧が {max_mib} MiB を超えています。サイズの小さい一覧を返すプロバイダーの URL を使用してください。",
  web_search_api_key_invalid: "ウェブ検索の API キーには、スペースを除く印字可能な ASCII 文字を使用してください。",
  web_search_default_provider_unconfigured: "API キーを保存済みのウェブ検索プロバイダーを選ぶか、このプロバイダーのキーを保存してください。",
});

export const jaProblemControls = {
  openProviders: "プロバイダー設定を開く",
  openCredentialVault: "認証情報保管庫の設定を開く",
  retry: "再試行",
  reload: "再読み込み",
  pairAgain: "再ペアリング",
  details: "詳細",
  readSettings: "Agent Daemon の設定を読み込めませんでした。",
  readProviders: "保存済みのプロバイダー設定を読み込めませんでした。",
  updateProviders: "プロバイダー設定を更新できませんでした。",
  discoverModels: "プロバイダーのモデル一覧を取得できませんでした。",
  customProvidersUnavailable: "カスタムプロバイダーを使用するには、Agent Daemon を更新してください。",
} satisfies typeof enProblemControls;
