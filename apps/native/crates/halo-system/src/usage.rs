//! Existing provider usage reads, credential refresh, and snapshot conversion.
//!
//! These calls are blocking and can invoke the installed provider tooling or
//! contact its usage endpoint. Request a provider only when its Usage card
//! should refresh. Authentication and cache publication stay internal.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    error::Error as StdError,
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD},
    Engine as _,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[cfg(target_os = "macos")]
use security_framework::passwords::set_generic_password;

const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_RESET_CREDITS_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const CODEX_REFRESH_URL: &str = "https://auth.openai.com/oauth/token";
const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_KEYCHAIN_SERVICE: &str = "Codex Auth";
const CODEX_CREDIT_USD_RATE: f64 = 0.04;
const CCUSAGE_PACKAGE: &str = "ccusage@20.0.18";
const CCUSAGE_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const CCUSAGE_TIMEOUT: Duration = Duration::from_secs(15);
const OPENUSAGE_PROXY_CONFIG_PATH: &str = ".openusage/config.json";
const AGY_LS_SERVICE: &str = "exa.language_server_pb.LanguageServerService";
const AGY_KEYCHAIN_SERVICE: &str = "gemini";
const AGY_KEYCHAIN_ACCOUNT: &str = "antigravity";
const AGY_CLOUD_CODE_BASE_URLS: [&str; 2] = [
    "https://cloudcode-pa.googleapis.com",
    "https://daily-cloudcode-pa.googleapis.com",
];
const AGY_CLOUD_QUOTA_SUMMARY_PATH: &str = "/v1internal:retrieveUserQuotaSummary";
const AGY_CLOUD_LOAD_CODE_ASSIST_PATH: &str = "/v1internal:loadCodeAssist";
const AGY_GOOGLE_OAUTH_URL: &str = "https://oauth2.googleapis.com/token";
const AGY_GOOGLE_CLIENT_ID_ENV: &str = "AGENT_HALO_AGY_GOOGLE_CLIENT_ID";
const AGY_GOOGLE_CLIENT_SECRET_ENV: &str = "AGENT_HALO_AGY_GOOGLE_CLIENT_SECRET";
const AGY_GOOGLE_OAUTH_CONFIG_PATH: &str = ".config/agent-halo/agy-google-oauth.json";
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CLAUDE_REFRESH_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_NON_PROD_CLIENT_ID: &str = "22422756-60c9-4084-8eb7-27705fd5cf9a";
const CLAUDE_SCOPES: &str =
    "user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";
const CLAUDE_KEYCHAIN_SERVICE_PREFIX: &str = "Claude Code";
const CLAUDE_DEFAULT_HOME: &str = ".claude";
const CLAUDE_CREDENTIALS_FILE: &str = ".credentials.json";
const CLAUDE_REFRESH_BUFFER_MS: i64 = 5 * 60 * 1000;
const CURSOR_STATE_DB: &str = "Library/Application Support/Cursor/User/globalStorage/state.vscdb";
const CURSOR_USAGE_URL: &str =
    "https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage";
const CURSOR_PLAN_URL: &str = "https://api2.cursor.sh/aiserver.v1.DashboardService/GetPlanInfo";
const CURSOR_USAGE_EXPORT_URL: &str = "https://cursor.com/api/dashboard/export-usage-events-csv";
const CURSOR_REFRESH_URL: &str = "https://api2.cursor.sh/oauth/token";
const CURSOR_CLIENT_ID: &str = "KbZUR41cY7W6zRSdpSUJ7I7mLYBKOCmB";
const CURSOR_ACCESS_KEYCHAIN_SERVICE: &str = "cursor-access-token";
const CURSOR_REFRESH_KEYCHAIN_SERVICE: &str = "cursor-refresh-token";

#[derive(Debug, Clone, Deserialize, Serialize)]
struct CodexAuthFile {
    #[serde(rename = "OPENAI_API_KEY")]
    openai_api_key: Option<String>,
    tokens: Option<CodexAuthTokens>,
    last_refresh: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct CodexAuthTokens {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    account_id: Option<String>,
}

#[derive(Debug, Clone)]
enum CodexAuthSource {
    File(PathBuf),
    Keychain(String),
}

#[derive(Debug, Clone)]
struct CodexAuthState {
    auth: CodexAuthFile,
    source: CodexAuthSource,
}

#[derive(Debug, Deserialize)]
struct OpenUsageProxyConfigFile {
    proxy: Option<OpenUsageProxyConfig>,
}

#[derive(Debug, Deserialize)]
struct OpenUsageProxyConfig {
    enabled: Option<bool>,
    url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSnapshot {
    pub provider_id: UsageProvider,
    pub display_name: String,
    pub plan: Option<String>,
    pub lines: Vec<UsageMetricLine>,
    pub fetched_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum UsageMetricLine {
    #[serde(rename_all = "camelCase")]
    Progress {
        label: String,
        used: f64,
        limit: f64,
        format: UsageProgressFormat,
        resets_at: Option<String>,
        period_duration_ms: Option<u64>,
    },
    Text {
        label: String,
        value: String,
    },
    #[serde(rename_all = "camelCase")]
    BarChart {
        label: String,
        points: Vec<UsageBarChartPoint>,
        note: Option<String>,
        color: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBarChartPoint {
    pub label: String,
    pub value: f64,
    pub value_label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UsageProgressFormat {
    Percent,
}

#[derive(Debug, Deserialize)]
struct CodexUsageEnvelope {
    plan_type: Option<String>,
    rate_limit: Option<CodexRateLimit>,
    additional_rate_limits: Option<Vec<CodexAdditionalRateLimit>>,
    code_review_rate_limit: Option<CodexReviewRateLimit>,
    credits: Option<CodexCredits>,
    rate_limit_reset_credits: Option<CodexResetCredits>,
}

#[derive(Debug, Deserialize)]
struct CodexAdditionalRateLimit {
    limit_name: Option<String>,
    metered_feature: Option<String>,
    rate_limit: Option<CodexRateLimit>,
}

#[derive(Debug, Deserialize)]
struct CodexRateLimit {
    primary_window: Option<CodexRateLimitWindow>,
    secondary_window: Option<CodexRateLimitWindow>,
}

#[derive(Debug, Deserialize)]
struct CodexReviewRateLimit {
    primary_window: Option<CodexRateLimitWindow>,
}

#[derive(Debug, Deserialize)]
struct CodexRateLimitWindow {
    used_percent: Option<Value>,
    reset_at: Option<Value>,
    reset_after_seconds: Option<Value>,
    limit_window_seconds: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexWindowKind {
    Session,
    Weekly,
}

#[derive(Debug, Clone, Copy)]
struct CodexWindowCandidate<'a> {
    window: Option<&'a CodexRateLimitWindow>,
    header_percent: Option<f64>,
    fallback_kind: CodexWindowKind,
}

#[derive(Debug, Deserialize)]
struct CodexCredits {
    balance: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct CodexResetCredits {
    available_count: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct CodexResetCreditsEnvelope {
    available_count: Option<Value>,
    credits: Option<Vec<CodexResetCredit>>,
}

#[derive(Debug, Deserialize)]
struct CodexResetCredit {
    status: Option<String>,
    expires_at: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct CcusageDailyUsage {
    daily: Vec<CcusageDay>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CcusageDay {
    date: String,
    total_tokens: Option<Value>,
    cost_usd: Option<Value>,
    total_cost: Option<Value>,
    models: Option<BTreeMap<String, CcusageModelUsage>>,
    model_breakdowns: Option<Vec<Value>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CcusageModelUsage {
    total_tokens: Option<Value>,
    input_tokens: Option<Value>,
    cached_input_tokens: Option<Value>,
    cache_creation_tokens: Option<Value>,
    cache_read_tokens: Option<Value>,
    output_tokens: Option<Value>,
    reasoning_output_tokens: Option<Value>,
}

#[derive(Debug, Clone)]
struct CcusageCacheEntry {
    key: String,
    fetched_at: Instant,
    usage: CcusageDailyUsage,
}

static CLAUDE_LAST_GOOD_USAGE: OnceLock<Mutex<HashMap<String, UsageSnapshot>>> = OnceLock::new();

static CODEX_CCUSAGE_CACHE: OnceLock<Mutex<Option<CcusageCacheEntry>>> = OnceLock::new();
static CODEX_CCUSAGE_IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

#[derive(Debug, Deserialize)]
struct CodexRefreshResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ClaudeCredentialsFile {
    #[serde(rename = "claudeAiOauth")]
    claude_ai_oauth: Option<ClaudeOauth>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ClaudeOauth {
    #[serde(rename = "accessToken")]
    access_token: Option<String>,
    #[serde(rename = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(rename = "expiresAt")]
    expires_at: Option<i64>,
    #[serde(rename = "subscriptionType")]
    subscription_type: Option<String>,
    #[serde(rename = "rateLimitTier")]
    rate_limit_tier: Option<String>,
    scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
struct ClaudeAuthState {
    credentials: ClaudeCredentialsFile,
    service_name: Option<String>,
    file_path: Option<PathBuf>,
    inference_only: bool,
    oauth_config: ClaudeOauthConfig,
}

#[derive(Debug, Clone)]
struct ClaudeOauthConfig {
    usage_url: String,
    refresh_url: String,
    client_id: String,
    oauth_file_suffix: String,
}

#[derive(Debug, Deserialize)]
struct OAuthRefreshResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

#[derive(Debug, Clone)]
enum CursorAuthSource {
    Sqlite,
    Keychain,
}

#[derive(Debug, Clone)]
struct CursorAuthState {
    access_token: Option<String>,
    refresh_token: Option<String>,
    source: CursorAuthSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CursorSession {
    user_id: String,
    cookie_value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CursorUsageExportDay {
    date: String,
    total_tokens: u64,
    models: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CursorUsageExport {
    daily: Vec<CursorUsageExportDay>,
}

fn codex_usage_blocking() -> Result<UsageSnapshot, String> {
    let auth_candidates = load_codex_auth_candidates()?;
    let client = usage_client("Codex")?;

    let mut last_auth_error = None;
    for mut auth_state in auth_candidates {
        if codex_access_token_needs_refresh(&auth_state) {
            if let Err(message) = refresh_codex_auth(&client, &mut auth_state) {
                last_auth_error = Some(message);
                continue;
            }
        }

        match fetch_codex_usage_snapshot(&client, &auth_state) {
            Ok(snapshot) => return Ok(snapshot),
            Err(CodexUsageFetchError::Auth) => {
                let previous_fingerprint = codex_auth_fingerprint(&auth_state);
                let refreshed_source = match reload_codex_auth_source(&auth_state) {
                    Ok(source) => source,
                    Err(message) => {
                        last_auth_error = Some(message);
                        continue;
                    }
                };
                if codex_auth_fingerprint(&refreshed_source) != previous_fingerprint {
                    match fetch_codex_usage_snapshot(&client, &refreshed_source) {
                        Ok(snapshot) => return Ok(snapshot),
                        Err(CodexUsageFetchError::Auth) => {}
                        Err(error) => return Err(format_codex_usage_error(error)),
                    }
                }
                auth_state = refreshed_source;
                if let Err(message) = refresh_codex_auth(&client, &mut auth_state) {
                    last_auth_error = Some(message);
                    continue;
                }
                match fetch_codex_usage_snapshot(&client, &auth_state) {
                    Ok(snapshot) => return Ok(snapshot),
                    Err(CodexUsageFetchError::Auth) => {
                        last_auth_error =
                            Some(format_codex_usage_error(CodexUsageFetchError::Auth));
                    }
                    Err(error) => return Err(format_codex_usage_error(error)),
                }
            }
            Err(error) => return Err(format_codex_usage_error(error)),
        }
    }

    Err(last_auth_error
        .unwrap_or_else(|| "Codex session expired. Run `codex` to log in again.".to_string()))
}

fn fetch_codex_usage_snapshot(
    client: &reqwest::blocking::Client,
    auth_state: &CodexAuthState,
) -> Result<UsageSnapshot, CodexUsageFetchError> {
    let (usage, headers) = fetch_codex_usage(client, auth_state)?;
    let reset_credits = fetch_codex_reset_credits_best_effort(client, auth_state);
    let mut snapshot = build_codex_usage_snapshot(usage, &headers, reset_credits.as_ref());
    append_codex_local_usage(&mut snapshot, auth_state);
    Ok(snapshot)
}

fn format_codex_usage_error(error: CodexUsageFetchError) -> String {
    match error {
        CodexUsageFetchError::Auth => {
            "Codex session expired. Run `codex` to log in again.".to_string()
        }
        CodexUsageFetchError::RateLimited(_) => {
            "Codex usage is rate limited. Try again shortly.".to_string()
        }
        CodexUsageFetchError::Other(message) => message,
    }
}

fn agy_usage_blocking() -> Result<UsageSnapshot, String> {
    let cli_error = match read_antigravity_cli_usage() {
        Ok(snapshot) => return Ok(snapshot),
        Err(AntigravityCliError::Unavailable) => {
            return Err("Antigravity CLI usage is temporarily unavailable. Refresh to retry; legacy quota sources were not substituted.".to_string());
        }
        Err(error @ (AntigravityCliError::NotInstalled | AntigravityCliError::NotSignedIn)) => {
            error
        }
    };
    if let Some(snapshot) = probe_antigravity_ls_usage() {
        return Ok(snapshot);
    }

    let client = usage_client("Antigravity")?;
    let mut has_local_credentials = false;
    if let Some(mut auth) = load_antigravity_auth() {
        has_local_credentials = true;
        if auth.access_token.is_none() {
            let _ = refresh_antigravity_auth(&client, &mut auth);
        }
        match fetch_antigravity_cloud_snapshot(&client, &auth) {
            Ok(Some(snapshot)) => return Ok(snapshot),
            Err(AntigravityCloudError::Auth) => {
                if refresh_antigravity_auth(&client, &mut auth).is_ok() {
                    if let Ok(Some(snapshot)) = fetch_antigravity_cloud_snapshot(&client, &auth) {
                        return Ok(snapshot);
                    }
                }
            }
            Ok(None) | Err(AntigravityCloudError::Unavailable) => {}
        }
    }

    if cli_error == AntigravityCliError::NotSignedIn {
        return Err(
            "Antigravity not signed in. Run `agy login` or sign in to Antigravity, then refresh."
                .to_string(),
        );
    }
    if !discover_antigravity_ls_processes().is_empty() {
        return Err(if has_local_credentials {
            "Agy is running, but its local session did not return usage. Check that Agy is signed in, then refresh.".to_string()
        } else {
            "Agy is running, but its session is not signed in. Sign in to Agy or Antigravity, then refresh.".to_string()
        });
    }
    Err(if has_local_credentials {
        "Antigravity usage is temporarily unavailable. Local credentials were found, but Cloud Code did not return quota data. Try again shortly.".to_string()
    } else {
        "Antigravity usage unavailable. Start `agy` or Antigravity, then refresh.".to_string()
    })
}

fn claude_usage_blocking() -> Result<UsageSnapshot, String> {
    let candidates = load_claude_auth_candidates();
    if candidates.is_empty() {
        return Err("Claude Code auth not found. Run `claude` to log in.".to_string());
    }
    let client = usage_client("Claude Code")?;
    let mut last_error = None;

    for mut auth in candidates {
        if !claude_can_fetch_live_usage(&auth) {
            last_error =
                Some("Re-login for live usage. Run `claude` and sign in again.".to_string());
            continue;
        }

        if claude_needs_refresh(&auth) {
            if let Err(message) = refresh_claude_token(&client, &mut auth) {
                last_error = Some(message);
                continue;
            }
        }

        match fetch_claude_usage(&client, &auth) {
            Ok(usage) => {
                return Ok(store_claude_last_good(
                    &auth,
                    build_claude_usage_snapshot(usage, &auth),
                ))
            }
            Err(CodexUsageFetchError::Auth) => {
                if let Err(message) = refresh_claude_token(&client, &mut auth) {
                    last_error = Some(message);
                    continue;
                }
                match fetch_claude_usage(&client, &auth) {
                    Ok(usage) => {
                        return Ok(store_claude_last_good(
                            &auth,
                            build_claude_usage_snapshot(usage, &auth),
                        ))
                    }
                    Err(CodexUsageFetchError::Auth) => {
                        last_error = Some(
                            "Claude Code session expired. Run `claude` to log in again."
                                .to_string(),
                        );
                    }
                    Err(CodexUsageFetchError::RateLimited(retry_after)) => {
                        return Ok(claude_rate_limited_snapshot(&auth, retry_after));
                    }
                    Err(CodexUsageFetchError::Other(message)) => last_error = Some(message),
                }
            }
            Err(CodexUsageFetchError::RateLimited(retry_after)) => {
                return Ok(claude_rate_limited_snapshot(&auth, retry_after));
            }
            Err(CodexUsageFetchError::Other(message)) => last_error = Some(message),
        }
    }

    Err(last_error.unwrap_or_else(|| {
        "Claude Code usage unavailable. Run `claude` to log in again.".to_string()
    }))
}

fn cursor_usage_blocking() -> Result<UsageSnapshot, String> {
    let mut auth = load_cursor_auth().ok_or_else(|| {
        "Cursor auth not found. Sign in via Cursor app or run `agent login`.".to_string()
    })?;
    let client = usage_client("Cursor")?;
    let usage = read_cursor_period_usage(
        &mut auth,
        |auth| fetch_cursor_json(&client, CURSOR_USAGE_URL, auth),
        |auth| refresh_cursor_token(&client, auth),
        |_| {},
    )?;
    let plan = fetch_cursor_json(&client, CURSOR_PLAN_URL, &auth)
        .ok()
        .and_then(|value| {
            value
                .get("planInfo")
                .and_then(|info| info.get("planName"))
                .and_then(Value::as_str)
                .map(format_plan_label)
        });
    let mut snapshot = build_cursor_usage_snapshot(usage, plan)?;
    if let Ok(access_token) = cursor_access_token(&auth) {
        if let Ok(export) = fetch_cursor_usage_export(&client, &access_token, local_now()) {
            append_cursor_usage_export(&mut snapshot, &export, local_now());
        }
    }
    Ok(snapshot)
}

fn read_cursor_period_usage(
    auth: &mut CursorAuthState,
    fetch: impl Fn(&CursorAuthState) -> Result<Value, CodexUsageFetchError>,
    refresh: impl FnOnce(&mut CursorAuthState) -> Result<(), String>,
    publish: impl FnOnce(&Value),
) -> Result<Value, String> {
    let usage = match fetch(auth) {
        Ok(value) => value,
        Err(CodexUsageFetchError::Auth) => {
            refresh(auth)?;
            fetch(auth).map_err(|error| match error {
                CodexUsageFetchError::Auth => {
                    "Cursor session expired. Sign in via Cursor app or run `agent login`."
                        .to_string()
                }
                CodexUsageFetchError::RateLimited(_) => {
                    "Cursor usage is rate limited. Try again shortly.".to_string()
                }
                CodexUsageFetchError::Other(message) => message,
            })?
        }
        Err(CodexUsageFetchError::RateLimited(_)) => {
            return Err("Cursor usage is rate limited. Try again shortly.".to_string())
        }
        Err(CodexUsageFetchError::Other(message)) => return Err(message),
    };
    publish(&usage);
    Ok(usage)
}

#[derive(Debug)]
enum CodexUsageFetchError {
    Auth,
    RateLimited(Option<u64>),
    Other(String),
}

fn load_codex_auth_candidates() -> Result<Vec<CodexAuthState>, String> {
    let mut candidates = Vec::new();
    let mut api_key_auth_state: Option<CodexAuthState> = None;

    for path in codex_auth_paths()? {
        if !path.exists() {
            continue;
        }

        let text = fs::read_to_string(&path).map_err(|error| {
            format!("Failed to read Codex auth file {}: {error}", path.display())
        })?;
        if let Some(auth) = parse_codex_auth_payload(&text) {
            if has_codex_oauth_token(&auth) {
                candidates.push(CodexAuthState {
                    auth: auth.clone(),
                    source: CodexAuthSource::File(path.clone()),
                });
            }
            if has_codex_api_key(&auth) && api_key_auth_state.is_none() {
                api_key_auth_state = Some(CodexAuthState {
                    auth,
                    source: CodexAuthSource::File(path),
                });
            }
        }
    }

    if let Some(auth) = load_codex_auth_from_keychain() {
        candidates.push(CodexAuthState {
            auth,
            source: CodexAuthSource::Keychain(CODEX_KEYCHAIN_SERVICE.to_string()),
        });
    }

    if let Some(auth_state) = api_key_auth_state {
        candidates.push(auth_state);
    }

    if candidates.is_empty() {
        Err("Codex auth not found. Run `codex` to authenticate.".to_string())
    } else {
        Ok(candidates)
    }
}

fn codex_auth_paths() -> Result<Vec<PathBuf>, String> {
    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        let trimmed = codex_home.trim();
        if !trimmed.is_empty() {
            return Ok(vec![PathBuf::from(trimmed).join("auth.json")]);
        }
    }

    let home = std::env::var("HOME").map_err(|_| "HOME is not set".to_string())?;
    Ok(vec![
        PathBuf::from(&home)
            .join(".config")
            .join("codex")
            .join("auth.json"),
        PathBuf::from(home).join(".codex").join("auth.json"),
    ])
}

fn load_codex_auth_from_keychain() -> Option<CodexAuthFile> {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("security")
            .args(["find-generic-password", "-s", CODEX_KEYCHAIN_SERVICE, "-w"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        parse_codex_auth_payload(text.trim()).filter(has_codex_auth_token)
    }

    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn parse_codex_auth_payload(text: &str) -> Option<CodexAuthFile> {
    serde_json::from_str::<CodexAuthFile>(text)
        .ok()
        .or_else(|| {
            decode_hex_utf8(text)
                .and_then(|decoded| serde_json::from_str::<CodexAuthFile>(&decoded).ok())
        })
}

fn decode_hex_utf8(text: &str) -> Option<String> {
    let hex = text
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    if hex.is_empty()
        || !hex.len().is_multiple_of(2)
        || !hex.chars().all(|char| char.is_ascii_hexdigit())
    {
        return None;
    }

    let bytes = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).ok())
        .collect::<Option<Vec<_>>>()?;
    String::from_utf8(bytes).ok()
}

fn has_codex_auth_token(auth: &CodexAuthFile) -> bool {
    has_codex_oauth_token(auth) || has_codex_api_key(auth)
}

fn has_codex_oauth_token(auth: &CodexAuthFile) -> bool {
    auth.tokens
        .as_ref()
        .and_then(|tokens| tokens.access_token.as_deref())
        .is_some_and(|token| !token.trim().is_empty())
}

fn has_codex_api_key(auth: &CodexAuthFile) -> bool {
    auth.openai_api_key
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
}

fn codex_access_token(auth_state: &CodexAuthState) -> Result<String, String> {
    let Some(tokens) = auth_state.auth.tokens.as_ref() else {
        if auth_state
            .auth
            .openai_api_key
            .as_deref()
            .is_some_and(|key| !key.trim().is_empty())
        {
            return Err("Codex usage is not available for API-key auth. Run `codex` to authenticate with ChatGPT.".to_string());
        }
        return Err("Codex OAuth token missing. Run `codex` to authenticate.".to_string());
    };

    tokens
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| "Codex access token missing. Run `codex` to authenticate.".to_string())
}

fn codex_access_token_needs_refresh(auth_state: &CodexAuthState) -> bool {
    let Some(token) = auth_state
        .auth
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.access_token.as_deref())
    else {
        return false;
    };
    let Some(expires_at) = jwt_expiry_seconds(token) else {
        return false;
    };
    expires_at <= time::OffsetDateTime::now_utc().unix_timestamp() + 5 * 60
}

fn jwt_expiry_seconds(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| URL_SAFE.decode(payload))
        .ok()?;
    let payload = serde_json::from_slice::<Value>(&decoded).ok()?;
    value_to_i64(payload.get("exp"))
}

fn fetch_codex_usage(
    client: &reqwest::blocking::Client,
    auth_state: &CodexAuthState,
) -> Result<(CodexUsageEnvelope, reqwest::header::HeaderMap), CodexUsageFetchError> {
    let token = codex_access_token(auth_state).map_err(CodexUsageFetchError::Other)?;
    let mut request = client
        .get(CODEX_USAGE_URL)
        .bearer_auth(token)
        .header(reqwest::header::ACCEPT, "application/json");

    if let Some(account_id) = auth_state
        .auth
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.account_id.as_deref())
        .map(str::trim)
        .filter(|account_id| !account_id.is_empty())
    {
        request = request.header("ChatGPT-Account-Id", account_id);
    }

    let response = request.send().map_err(|error| {
        CodexUsageFetchError::Other(format_http_send_error("Codex usage", &error))
    })?;

    let status = response.status();
    let headers = response.headers().clone();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(CodexUsageFetchError::Auth);
    }
    if !status.is_success() {
        return Err(CodexUsageFetchError::Other(format!(
            "Codex usage request failed (HTTP {})",
            status.as_u16()
        )));
    }

    response
        .json::<CodexUsageEnvelope>()
        .map(|usage| (usage, headers))
        .map_err(|error| {
            CodexUsageFetchError::Other(format!("Codex usage response invalid: {error}"))
        })
}

fn fetch_codex_reset_credits_best_effort(
    client: &reqwest::blocking::Client,
    auth_state: &CodexAuthState,
) -> Option<CodexResetCreditsEnvelope> {
    let token = codex_access_token(auth_state).ok()?;
    let mut request = client
        .get(CODEX_RESET_CREDITS_URL)
        .bearer_auth(token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header("OpenAI-Beta", "codex-1")
        .header("originator", "Codex Desktop");

    if let Some(account_id) = auth_state
        .auth
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.account_id.as_deref())
        .map(str::trim)
        .filter(|account_id| !account_id.is_empty())
    {
        request = request.header("ChatGPT-Account-Id", account_id);
    }

    let response = request.send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<CodexResetCreditsEnvelope>().ok()
}

fn refresh_codex_auth(
    client: &reqwest::blocking::Client,
    auth_state: &mut CodexAuthState,
) -> Result<(), String> {
    let source_fingerprint = codex_auth_fingerprint(auth_state);
    let refresh_token = auth_state
        .auth
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.refresh_token.as_deref())
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| "Codex refresh token missing. Run `codex` to log in again.".to_string())?;

    let response = client
        .post(CODEX_REFRESH_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CODEX_CLIENT_ID),
            ("refresh_token", refresh_token.as_str()),
        ])
        .send()
        .map_err(|error| format_http_send_error("Codex token refresh", &error))?;

    if !response.status().is_success() {
        return Err(format!(
            "Codex token refresh failed (HTTP {}). Run `codex` to log in again.",
            response.status().as_u16()
        ));
    }

    let refreshed = response
        .json::<CodexRefreshResponse>()
        .map_err(|error| format!("Codex token refresh response invalid: {error}"))?;
    let tokens = auth_state
        .auth
        .tokens
        .as_mut()
        .ok_or_else(|| "Codex OAuth token missing. Run `codex` to authenticate.".to_string())?;

    tokens.access_token = refreshed
        .access_token
        .or_else(|| tokens.access_token.clone());
    tokens.refresh_token = refreshed
        .refresh_token
        .or_else(|| tokens.refresh_token.clone());
    tokens.id_token = refreshed.id_token.or_else(|| tokens.id_token.clone());
    auth_state.auth.last_refresh = Some(now_iso());
    save_codex_auth(auth_state, &source_fingerprint)?;
    Ok(())
}

fn reload_codex_auth_source(auth_state: &CodexAuthState) -> Result<CodexAuthState, String> {
    let auth = match &auth_state.source {
        CodexAuthSource::File(path) => {
            let text = fs::read_to_string(path).map_err(|error| {
                format!(
                    "Failed to re-read Codex auth file {}: {error}",
                    path.display()
                )
            })?;
            parse_codex_auth_payload(&text)
                .filter(has_codex_auth_token)
                .ok_or_else(|| {
                    format!(
                        "Codex auth file {} no longer contains valid credentials.",
                        path.display()
                    )
                })?
        }
        CodexAuthSource::Keychain(service) => read_keychain_password(service, None)
            .and_then(|text| parse_codex_auth_payload(&text))
            .filter(has_codex_auth_token)
            .ok_or_else(|| {
                "Codex Keychain credentials are unavailable. Run `codex` to log in again."
                    .to_string()
            })?,
    };
    Ok(CodexAuthState {
        auth,
        source: auth_state.source.clone(),
    })
}

fn save_codex_auth(
    auth_state: &CodexAuthState,
    expected_source_fingerprint: &str,
) -> Result<(), String> {
    if codex_source_fingerprint(auth_state).as_deref() != Some(expected_source_fingerprint) {
        return Err(
            "Codex credentials changed while refreshing; retry usage to use the newest login."
                .to_string(),
        );
    }
    let text = serde_json::to_string_pretty(&auth_state.auth)
        .map_err(|error| format!("Failed to encode refreshed Codex credentials: {error}"))?;
    match &auth_state.source {
        CodexAuthSource::File(path) => fs::write(path, text).map_err(|error| {
            format!(
                "Failed to save refreshed Codex credentials to {}: {error}",
                path.display()
            )
        }),
        CodexAuthSource::Keychain(service) => {
            write_keychain_password(service, &text).map_err(|error| {
                format!("Failed to save refreshed Codex Keychain credentials: {error}")
            })
        }
    }
}

fn codex_source_fingerprint(auth_state: &CodexAuthState) -> Option<String> {
    reload_codex_auth_source(auth_state)
        .ok()
        .map(|state| codex_auth_fingerprint(&state))
}

fn codex_auth_fingerprint(auth_state: &CodexAuthState) -> String {
    let mut hasher = Sha256::new();
    if let Some(tokens) = auth_state.auth.tokens.as_ref() {
        for value in [
            &tokens.access_token,
            &tokens.refresh_token,
            &tokens.account_id,
        ] {
            hasher.update(value.as_deref().unwrap_or_default().as_bytes());
            hasher.update([0]);
        }
    }
    format!("{:x}", hasher.finalize())
}

fn build_codex_usage_snapshot(
    usage: CodexUsageEnvelope,
    headers: &reqwest::header::HeaderMap,
    reset_credits: Option<&CodexResetCreditsEnvelope>,
) -> UsageSnapshot {
    let mut lines = Vec::new();
    lines.extend(codex_classified_window_lines(
        usage.rate_limit.as_ref(),
        (
            read_percent_header(headers, "x-codex-primary-used-percent"),
            read_percent_header(headers, "x-codex-secondary-used-percent"),
        ),
        ("Session", "Weekly"),
    ));
    if let Some(additional_limits) = usage.additional_rate_limits.as_ref() {
        if let Some(entry) = additional_limits
            .iter()
            .find(|entry| is_codex_spark_entry(entry))
        {
            lines.extend(codex_classified_window_lines(
                entry.rate_limit.as_ref(),
                (None, None),
                ("Spark", "Spark Weekly"),
            ));
        }
    }
    if let Some(window) = usage
        .code_review_rate_limit
        .as_ref()
        .and_then(|limit| limit.primary_window.as_ref())
    {
        if let Some(value) = value_to_f64(window.used_percent.as_ref()) {
            lines.push(progress_line(
                "Reviews",
                value,
                Some(window),
                Some(7 * 24 * 60 * 60 * 1000),
            ));
        }
    }
    if let Some((available, expiries)) = read_codex_reset_credits(&usage, reset_credits) {
        lines.push(UsageMetricLine::Text {
            label: "Rate Limit Resets".to_string(),
            value: format_reset_credit_value(available, &expiries),
        });
    }
    if let Some(balance) = usage.credits.and_then(|credits| credits.balance) {
        let Some(balance) = value_to_f64(Some(&balance)) else {
            return UsageSnapshot {
                provider_id: UsageProvider::Codex,
                display_name: "Codex".to_string(),
                plan: usage.plan_type.and_then(format_codex_plan),
                lines,
                fetched_at: now_iso(),
            };
        };
        let credits = balance.max(0.0).floor() as i64;
        lines.push(UsageMetricLine::Text {
            label: "Credits".to_string(),
            value: format!(
                "${:.2} · {} credits",
                credits as f64 * CODEX_CREDIT_USD_RATE,
                credits
            ),
        });
    }

    UsageSnapshot {
        provider_id: UsageProvider::Codex,
        display_name: "Codex".to_string(),
        plan: usage.plan_type.and_then(format_codex_plan),
        lines,
        fetched_at: now_iso(),
    }
}

fn append_codex_local_usage(snapshot: &mut UsageSnapshot, auth_state: &CodexAuthState) {
    let Some(usage) = codex_ccusage_daily(auth_state) else {
        return;
    };

    let (today_key, yesterday_key) = codex_history_day_keys(local_now());
    let today = usage
        .daily
        .iter()
        .find(|day| ccusage_day_key(&day.date).as_deref() == Some(today_key.as_str()));
    let yesterday = usage
        .daily
        .iter()
        .find(|day| ccusage_day_key(&day.date).as_deref() == Some(yesterday_key.as_str()));

    snapshot.lines.push(UsageMetricLine::Text {
        label: "Today".to_string(),
        value: format_ccusage_optional_day(today),
    });
    snapshot.lines.push(UsageMetricLine::Text {
        label: "Yesterday".to_string(),
        value: format_ccusage_optional_day(yesterday),
    });
    if let Some(latest_day) = ccusage_latest_day(&usage.daily) {
        snapshot.lines.push(UsageMetricLine::Text {
            label: "Latest Token Log".to_string(),
            value: ccusage_day_display_label(&latest_day.date),
        });
    }

    let total_tokens: f64 = usage.daily.iter().filter_map(ccusage_day_tokens).sum();
    let cost_values = usage.daily.iter().filter_map(ccusage_day_cost);
    let mut has_cost = false;
    let mut total_cost = 0.0;
    for cost in cost_values {
        has_cost = true;
        total_cost += cost;
    }
    if total_tokens > 0.0 || has_cost {
        snapshot.lines.push(UsageMetricLine::Text {
            label: "Last 30 Days".to_string(),
            value: format_cost_tokens(if has_cost { Some(total_cost) } else { None }, total_tokens),
        });
    }

    for day in ccusage_recent_days(&usage.daily, 7) {
        snapshot.lines.push(UsageMetricLine::Text {
            label: format!("Daily {}", ccusage_day_display_label(&day.date)),
            value: format_ccusage_day(Some(day)),
        });
    }

    let mut chart_points = ccusage_chart_points(&usage.daily);
    if !chart_points.is_empty() {
        if chart_points.len() > 31 {
            chart_points = chart_points.split_off(chart_points.len() - 31);
        }
        snapshot.lines.push(UsageMetricLine::BarChart {
            label: "Usage Trend".to_string(),
            points: chart_points,
            note: Some("Estimated from local Codex logs for this home.".to_string()),
            color: Some("#74AA9C".to_string()),
        });
    }

    for (model, percent) in ccusage_model_shares(&usage.daily) {
        snapshot.lines.push(UsageMetricLine::Text {
            label: model,
            value: format_percent_label(percent),
        });
    }
}

fn codex_ccusage_daily(auth_state: &CodexAuthState) -> Option<CcusageDailyUsage> {
    let key = codex_ccusage_cache_key(auth_state);
    let cache = CODEX_CCUSAGE_CACHE.get_or_init(|| Mutex::new(None));
    if let Some(usage) = cached_codex_ccusage_usage(cache, &key) {
        return Some(usage);
    }

    let in_flight = CODEX_CCUSAGE_IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
    let is_leader = in_flight.lock().ok()?.insert(key.clone());
    if !is_leader {
        let deadline = Instant::now() + CCUSAGE_TIMEOUT;
        loop {
            if let Some(usage) = cached_codex_ccusage_usage(cache, &key) {
                return Some(usage);
            }
            let still_running = in_flight
                .lock()
                .ok()
                .is_some_and(|guard| guard.contains(&key));
            if !still_running {
                return codex_ccusage_daily(auth_state);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    let usage = {
        let since = codex_ccusage_since_string(30);
        let home_path = codex_home_for_ccusage(auth_state);
        run_ccusage_codex_daily(&since, home_path.as_deref())
    };

    let Some(usage) = usage else {
        if let Ok(mut guard) = in_flight.lock() {
            guard.remove(&key);
        }
        return None;
    };
    publish_codex_ccusage_usage(cache, in_flight, key, &usage);
    Some(usage)
}

fn cached_codex_ccusage_usage(
    cache: &Mutex<Option<CcusageCacheEntry>>,
    key: &str,
) -> Option<CcusageDailyUsage> {
    cache
        .lock()
        .ok()
        .and_then(|guard| {
            guard
                .as_ref()
                .filter(|entry| entry.key == key && entry.fetched_at.elapsed() < CCUSAGE_CACHE_TTL)
                .cloned()
        })
        .map(|entry| entry.usage)
}

fn publish_codex_ccusage_usage(
    cache: &Mutex<Option<CcusageCacheEntry>>,
    in_flight: &Mutex<HashSet<String>>,
    key: String,
    usage: &CcusageDailyUsage,
) {
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CcusageCacheEntry {
            key: key.clone(),
            fetched_at: Instant::now(),
            usage: usage.clone(),
        });
    }
    if let Ok(mut guard) = in_flight.lock() {
        guard.remove(&key);
    }
}

fn codex_ccusage_cache_key(auth_state: &CodexAuthState) -> String {
    let home = codex_home_for_ccusage(auth_state).unwrap_or_else(|| "default".to_string());
    let account = auth_state
        .auth
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.account_id.as_deref())
        .map(str::trim)
        .filter(|account| !account.is_empty())
        .unwrap_or("unresolved");
    format!("{home}\u{0}{account}")
}

fn codex_home_for_ccusage(auth_state: &CodexAuthState) -> Option<String> {
    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        let trimmed = codex_home.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    match &auth_state.source {
        CodexAuthSource::File(path) => path.parent().map(|path| path.to_string_lossy().to_string()),
        CodexAuthSource::Keychain(_) => None,
    }
}

fn run_ccusage_codex_daily(since: &str, codex_home: Option<&str>) -> Option<CcusageDailyUsage> {
    for runner in ccusage_runners(since) {
        let child_result = Command::new(&runner.program)
            .args(&runner.args)
            .env("PATH", enriched_cli_path())
            .envs(codex_home.map(|home| ("CODEX_HOME", home)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let Ok(mut child) = child_result else {
            continue;
        };
        let deadline = Instant::now() + CCUSAGE_TIMEOUT;
        loop {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            thread::sleep(Duration::from_millis(100));
        }

        let mut stdout = String::new();
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stdout.take() {
            let _ = pipe.read_to_string(&mut stdout);
        }
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let Ok(status) = child.wait() else {
            continue;
        };
        if !status.success() {
            let _ = stderr;
            continue;
        }
        if let Some(usage) = parse_ccusage_output(&stdout) {
            return Some(usage);
        }
    }
    None
}

struct CcusageRunnerCommand {
    program: String,
    args: Vec<String>,
}

fn ccusage_runners(since: &str) -> Vec<CcusageRunnerCommand> {
    let suffix = vec![
        "codex".to_string(),
        "daily".to_string(),
        "--json".to_string(),
        "--order".to_string(),
        "desc".to_string(),
        "--since".to_string(),
        since.to_string(),
    ];
    let mut runners = Vec::new();
    if let Some(program) = first_existing_command(&[
        home_join(".bun/bin/bunx"),
        Some("/opt/homebrew/bin/bunx".into()),
        Some("/usr/local/bin/bunx".into()),
        Some("bunx".into()),
    ]) {
        runners.push(CcusageRunnerCommand {
            program,
            args: [
                vec!["--silent".to_string(), CCUSAGE_PACKAGE.to_string()],
                suffix.clone(),
            ]
            .concat(),
        });
    }
    if let Some(program) = first_existing_command(&[
        Some("/opt/homebrew/bin/pnpm".into()),
        Some("/usr/local/bin/pnpm".into()),
        Some("pnpm".into()),
    ]) {
        runners.push(CcusageRunnerCommand {
            program,
            args: [
                vec![
                    "-s".to_string(),
                    "dlx".to_string(),
                    CCUSAGE_PACKAGE.to_string(),
                ],
                suffix.clone(),
            ]
            .concat(),
        });
    }
    if let Some(program) = first_existing_command(&[
        Some("/opt/homebrew/bin/yarn".into()),
        Some("/usr/local/bin/yarn".into()),
        Some("yarn".into()),
    ]) {
        runners.push(CcusageRunnerCommand {
            program,
            args: [
                vec![
                    "dlx".to_string(),
                    "-q".to_string(),
                    CCUSAGE_PACKAGE.to_string(),
                ],
                suffix.clone(),
            ]
            .concat(),
        });
    }
    if let Some(program) = first_existing_command(&[
        Some("/opt/homebrew/bin/npm".into()),
        Some("/usr/local/bin/npm".into()),
        Some("npm".into()),
    ]) {
        runners.push(CcusageRunnerCommand {
            program,
            args: [
                vec![
                    "exec".to_string(),
                    "--yes".to_string(),
                    format!("--package={CCUSAGE_PACKAGE}"),
                    "--".to_string(),
                    "ccusage".to_string(),
                ],
                suffix.clone(),
            ]
            .concat(),
        });
    }
    if let Some(program) = first_existing_command(&[
        Some("/opt/homebrew/bin/npx".into()),
        Some("/usr/local/bin/npx".into()),
        Some("npx".into()),
    ]) {
        runners.push(CcusageRunnerCommand {
            program,
            args: [
                vec!["--yes".to_string(), CCUSAGE_PACKAGE.to_string()],
                suffix,
            ]
            .concat(),
        });
    }
    runners
}

fn parse_ccusage_output(stdout: &str) -> Option<CcusageDailyUsage> {
    serde_json::from_str::<CcusageDailyUsage>(stdout)
        .ok()
        .or_else(|| {
            let start = stdout.find('{')?;
            serde_json::from_str::<CcusageDailyUsage>(&stdout[start..]).ok()
        })
}

fn first_existing_command(candidates: &[Option<String>]) -> Option<String> {
    for candidate in candidates.iter().flatten() {
        if candidate.contains('/') {
            if Path::new(candidate).is_file() {
                return Some(candidate.clone());
            }
        } else {
            return Some(candidate.clone());
        }
    }
    None
}

fn home_join(relative: &str) -> Option<String> {
    home_dir().map(|home| home.join(relative).to_string_lossy().to_string())
}

fn enriched_cli_path() -> String {
    let mut entries = Vec::new();
    if let Some(home) = home_dir() {
        entries.push(home.join(".bun/bin").to_string_lossy().to_string());
        entries.push(home.join(".nvm/current/bin").to_string_lossy().to_string());
        entries.push(home.join(".local/bin").to_string_lossy().to_string());
    }
    entries.push("/opt/homebrew/bin".to_string());
    entries.push("/usr/local/bin".to_string());
    if let Ok(path) = std::env::var("PATH") {
        entries.extend(path.split(':').map(ToOwned::to_owned));
    }
    let mut seen = BTreeMap::new();
    entries
        .into_iter()
        .filter(|entry| !entry.is_empty())
        .filter(|entry| seen.insert(entry.clone(), ()).is_none())
        .collect::<Vec<_>>()
        .join(":")
}

fn codex_ccusage_since_string(days_back: i64) -> String {
    codex_ccusage_since_string_at(local_now(), days_back)
}

fn codex_ccusage_since_string_at(now: time::OffsetDateTime, days_back: i64) -> String {
    let since = now - time::Duration::days(days_back);
    format!(
        "{:04}{:02}{:02}",
        since.year(),
        u8::from(since.month()),
        since.day()
    )
}

fn local_now() -> time::OffsetDateTime {
    let now = time::OffsetDateTime::now_utc();
    time::UtcOffset::current_local_offset()
        .map(|offset| now.to_offset(offset))
        .unwrap_or(now)
}

fn codex_history_day_keys(now: time::OffsetDateTime) -> (String, String) {
    (
        local_day_key(now),
        local_day_key(now - time::Duration::days(1)),
    )
}

fn local_day_key(date: time::OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

fn ccusage_day_key(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.len() >= 10
        && value.as_bytes().get(4) == Some(&b'-')
        && value.as_bytes().get(7) == Some(&b'-')
    {
        return Some(value[..10].to_string());
    }
    if value.len() == 8 && value.chars().all(|ch| ch.is_ascii_digit()) {
        return Some(format!("{}-{}-{}", &value[..4], &value[4..6], &value[6..8]));
    }
    None
}

fn ccusage_day_tokens(day: &CcusageDay) -> Option<f64> {
    value_to_f64(day.total_tokens.as_ref()).filter(|value| *value >= 0.0)
}

fn ccusage_day_cost(day: &CcusageDay) -> Option<f64> {
    value_to_f64(day.cost_usd.as_ref())
        .or_else(|| value_to_f64(day.total_cost.as_ref()))
        .filter(|value| value.is_finite())
}

fn format_ccusage_day(day: Option<&CcusageDay>) -> String {
    let tokens = day.and_then(ccusage_day_tokens).unwrap_or(0.0);
    let cost = day.and_then(ccusage_day_cost).or(Some(0.0));
    format_cost_tokens(cost, tokens)
}

fn format_ccusage_optional_day(day: Option<&CcusageDay>) -> String {
    day.map(|day| format_ccusage_day(Some(day)))
        .unwrap_or_else(|| "No local token log".to_string())
}

fn format_cost_tokens(cost: Option<f64>, tokens: f64) -> String {
    let mut parts = Vec::new();
    if let Some(cost) = cost {
        parts.push(format!("${:.2}", cost.max(0.0)));
    }
    parts.push(format!("{} tokens", format_compact_number(tokens)));
    parts.join(" · ")
}

fn format_compact_number(value: f64) -> String {
    let abs = value.abs();
    let (divisor, suffix) = if abs >= 1_000_000_000.0 {
        (1_000_000_000.0, "B")
    } else if abs >= 1_000_000.0 {
        (1_000_000.0, "M")
    } else if abs >= 1_000.0 {
        (1_000.0, "K")
    } else {
        return format!("{}", value.round() as i64);
    };
    let scaled = value / divisor;
    if scaled.abs() >= 10.0 {
        format!("{}{suffix}", scaled.round() as i64)
    } else {
        format!("{:.1}{suffix}", scaled).replace(".0", "")
    }
}

fn ccusage_chart_points(days: &[CcusageDay]) -> Vec<UsageBarChartPoint> {
    let mut points = days
        .iter()
        .filter_map(|day| {
            let key = ccusage_day_key(&day.date)?;
            let value = ccusage_day_tokens(day)?;
            Some((key, value))
        })
        .collect::<Vec<_>>();
    points.sort_by(|a, b| a.0.cmp(&b.0));
    points
        .into_iter()
        .map(|(key, value)| UsageBarChartPoint {
            label: format!(
                "{}/{}",
                key[5..7].trim_start_matches('0'),
                key[8..10].trim_start_matches('0')
            ),
            value,
            value_label: format!("{} tokens", format_compact_number(value)),
        })
        .collect()
}

fn ccusage_recent_days(days: &[CcusageDay], limit: usize) -> Vec<&CcusageDay> {
    let mut keyed = days
        .iter()
        .filter_map(|day| ccusage_day_key(&day.date).map(|key| (key, day)))
        .collect::<Vec<_>>();
    keyed.sort_by(|a, b| b.0.cmp(&a.0));
    keyed.into_iter().take(limit).map(|(_, day)| day).collect()
}

fn ccusage_latest_day(days: &[CcusageDay]) -> Option<&CcusageDay> {
    ccusage_recent_days(days, 1).into_iter().next()
}

fn ccusage_day_display_label(raw: &str) -> String {
    ccusage_day_key(raw)
        .map(|key| {
            format!(
                "{}/{}",
                key[5..7].trim_start_matches('0'),
                key[8..10].trim_start_matches('0')
            )
        })
        .unwrap_or_else(|| raw.to_string())
}

fn ccusage_model_shares(days: &[CcusageDay]) -> Vec<(String, f64)> {
    let mut totals: BTreeMap<String, f64> = BTreeMap::new();
    let mut total_tokens = 0.0;
    for day in days {
        if let Some(models) = &day.models {
            for (name, usage) in models {
                let tokens = ccusage_model_tokens(usage);
                if tokens <= 0.0 {
                    continue;
                }
                *totals.entry(name.clone()).or_default() += tokens;
                total_tokens += tokens;
            }
        }
        if let Some(breakdowns) = &day.model_breakdowns {
            for breakdown in breakdowns {
                let name = maybe_string(breakdown.get("modelName"))
                    .or_else(|| maybe_string(breakdown.get("name")))
                    .or_else(|| maybe_string(breakdown.get("model")));
                let Some(name) = name else {
                    continue;
                };
                let tokens = ccusage_model_tokens_from_value(breakdown);
                if tokens <= 0.0 {
                    continue;
                }
                *totals.entry(name).or_default() += tokens;
                total_tokens += tokens;
            }
        }
    }
    if total_tokens <= 0.0 {
        return Vec::new();
    }
    let mut shares = totals
        .into_iter()
        .map(|(name, tokens)| (name, (tokens / total_tokens) * 100.0))
        .collect::<Vec<_>>();
    shares.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    shares.truncate(5);
    shares
}

fn ccusage_model_tokens(usage: &CcusageModelUsage) -> f64 {
    value_to_f64(usage.total_tokens.as_ref()).unwrap_or_else(|| {
        [
            usage.input_tokens.as_ref(),
            usage.cached_input_tokens.as_ref(),
            usage.cache_creation_tokens.as_ref(),
            usage.cache_read_tokens.as_ref(),
            usage.output_tokens.as_ref(),
            usage.reasoning_output_tokens.as_ref(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|value| value_to_f64(Some(value)))
        .sum()
    })
}

fn ccusage_model_tokens_from_value(value: &Value) -> f64 {
    value_to_f64(value.get("totalTokens")).unwrap_or_else(|| {
        [
            "inputTokens",
            "cachedInputTokens",
            "cacheCreationTokens",
            "cacheReadTokens",
            "outputTokens",
            "reasoningOutputTokens",
        ]
        .into_iter()
        .filter_map(|key| value_to_f64(value.get(key)))
        .sum()
    })
}

fn format_percent_label(percent: f64) -> String {
    if percent > 0.0 && percent < 0.1 {
        return "<0.1%".to_string();
    }
    let rounded = (percent * 10.0).round() / 10.0;
    if (rounded.fract()).abs() < f64::EPSILON {
        format!("{}%", rounded as i64)
    } else {
        format!("{rounded:.1}%")
    }
}

fn read_codex_reset_credits(
    usage: &CodexUsageEnvelope,
    dedicated: Option<&CodexResetCreditsEnvelope>,
) -> Option<(i64, Vec<time::OffsetDateTime>)> {
    let dedicated_count = dedicated
        .and_then(|credits| credits.available_count.as_ref())
        .and_then(|value| value_to_f64(Some(value)));
    let embedded_count = usage
        .rate_limit_reset_credits
        .as_ref()
        .and_then(|credits| credits.available_count.as_ref())
        .and_then(|value| value_to_f64(Some(value)));
    let count = dedicated_count.or(embedded_count)?.max(0.0).floor() as i64;
    let expiries = dedicated
        .and_then(|credits| credits.credits.as_ref())
        .map(|credits| {
            let mut expiries = credits
                .iter()
                .filter(|credit| {
                    credit
                        .status
                        .as_deref()
                        .map(|status| status.eq_ignore_ascii_case("available"))
                        .unwrap_or(true)
                })
                .filter_map(|credit| parse_reset_credit_expiry(credit.expires_at.as_ref()))
                .collect::<Vec<_>>();
            expiries.sort();
            expiries
        })
        .unwrap_or_default();
    Some((count, expiries))
}

fn parse_reset_credit_expiry(value: Option<&Value>) -> Option<time::OffsetDateTime> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok()),
        Value::String(text) => {
            time::OffsetDateTime::parse(text.trim(), &time::format_description::well_known::Rfc3339)
                .ok()
        }
        _ => None,
    }
}

fn format_reset_credit_value(count: i64, expiries: &[time::OffsetDateTime]) -> String {
    let base = format!("{count} available");
    let Some(first_expiry) = expiries.first() else {
        return base;
    };
    format!("{base} · expires {}", format_relative_time(*first_expiry))
}

fn format_relative_time(target: time::OffsetDateTime) -> String {
    let seconds = target.unix_timestamp() - time::OffsetDateTime::now_utc().unix_timestamp();
    let abs = seconds.unsigned_abs();
    let (value, unit) = if abs >= 86_400 {
        ((abs as f64 / 86_400.0).ceil() as u64, "d")
    } else if abs >= 3_600 {
        ((abs as f64 / 3_600.0).ceil() as u64, "h")
    } else {
        ((abs as f64 / 60.0).ceil().max(1.0) as u64, "m")
    };
    if seconds >= 0 {
        format!("in {value}{unit}")
    } else {
        format!("{value}{unit} ago")
    }
}

fn is_codex_spark_entry(entry: &CodexAdditionalRateLimit) -> bool {
    [
        entry.limit_name.as_deref(),
        entry.metered_feature.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .any(|value| value.to_ascii_lowercase().contains("spark"))
}

fn codex_window_kind(window: Option<&CodexRateLimitWindow>) -> Option<CodexWindowKind> {
    match value_to_u64(window?.limit_window_seconds.as_ref())? {
        18_000 => Some(CodexWindowKind::Session),
        604_800 => Some(CodexWindowKind::Weekly),
        _ => None,
    }
}

fn codex_classified_window_lines(
    rate_limit: Option<&CodexRateLimit>,
    header_percents: (Option<f64>, Option<f64>),
    labels: (&str, &str),
) -> Vec<UsageMetricLine> {
    let mut candidates = Vec::new();
    if let Some(rate_limit) = rate_limit {
        let primary_window = rate_limit.primary_window.as_ref();
        if primary_window.is_some() || header_percents.0.is_some() {
            candidates.push(CodexWindowCandidate {
                window: primary_window,
                header_percent: header_percents.0,
                fallback_kind: CodexWindowKind::Session,
            });
        }
        let secondary_window = rate_limit.secondary_window.as_ref();
        if secondary_window.is_some() || header_percents.1.is_some() {
            candidates.push(CodexWindowCandidate {
                window: secondary_window,
                header_percent: header_percents.1,
                fallback_kind: CodexWindowKind::Weekly,
            });
        }
    } else {
        if header_percents.0.is_some() {
            candidates.push(CodexWindowCandidate {
                window: None,
                header_percent: header_percents.0,
                fallback_kind: CodexWindowKind::Session,
            });
        }
        if header_percents.1.is_some() {
            candidates.push(CodexWindowCandidate {
                window: None,
                header_percent: header_percents.1,
                fallback_kind: CodexWindowKind::Weekly,
            });
        }
    }

    [
        (CodexWindowKind::Session, labels.0, 5 * 60 * 60 * 1000),
        (CodexWindowKind::Weekly, labels.1, 7 * 24 * 60 * 60 * 1000),
    ]
    .into_iter()
    .filter_map(|(kind, label, fallback_duration_ms)| {
        let candidate = candidates
            .iter()
            .find(|candidate| codex_window_kind(candidate.window) == Some(kind))
            .or_else(|| {
                candidates.iter().find(|candidate| {
                    codex_window_kind(candidate.window).is_none() && candidate.fallback_kind == kind
                })
            })?;
        let used = candidate.header_percent.or_else(|| {
            candidate
                .window
                .and_then(|window| value_to_f64(window.used_percent.as_ref()))
        })?;
        Some(progress_line(
            label,
            used,
            candidate.window,
            Some(fallback_duration_ms),
        ))
    })
    .collect()
}

fn progress_line(
    label: &str,
    used: f64,
    window: Option<&CodexRateLimitWindow>,
    fallback_duration_ms: Option<u64>,
) -> UsageMetricLine {
    let period_duration_ms = window
        .and_then(|window| value_to_u64(window.limit_window_seconds.as_ref()))
        .map(|seconds| seconds * 1000)
        .or(fallback_duration_ms);
    let reset_at = window.and_then(rate_limit_reset_iso);
    let used = normalize_fresh_rate_limit_used(used, window, period_duration_ms);

    UsageMetricLine::Progress {
        label: label.to_string(),
        used: used.clamp(0.0, 100.0),
        limit: 100.0,
        format: UsageProgressFormat::Percent,
        resets_at: reset_at,
        period_duration_ms,
    }
}

fn rate_limit_reset_iso(window: &CodexRateLimitWindow) -> Option<String> {
    if let Some(seconds) = value_to_i64(window.reset_at.as_ref()) {
        return unix_seconds_to_iso(seconds);
    }
    let reset_after = value_to_i64(window.reset_after_seconds.as_ref())?;
    unix_seconds_to_iso(time::OffsetDateTime::now_utc().unix_timestamp() + reset_after)
}

fn normalize_fresh_rate_limit_used(
    used: f64,
    window: Option<&CodexRateLimitWindow>,
    period_duration_ms: Option<u64>,
) -> f64 {
    if used > 1.0 {
        return used;
    }
    let Some(window) = window else { return used };
    let Some(period_ms) = period_duration_ms else {
        return used;
    };
    let Some(reset_after_seconds) = rate_limit_reset_after_seconds(window) else {
        return used;
    };
    let period_seconds = (period_ms / 1000) as i64;
    if period_seconds > 0 && reset_after_seconds >= period_seconds.saturating_sub(60) {
        0.0
    } else {
        used
    }
}

fn rate_limit_reset_after_seconds(window: &CodexRateLimitWindow) -> Option<i64> {
    if let Some(value) = value_to_i64(window.reset_after_seconds.as_ref()) {
        return Some(value);
    }
    value_to_i64(window.reset_at.as_ref())
        .map(|reset_at| reset_at - time::OffsetDateTime::now_utc().unix_timestamp())
}

fn value_to_f64(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|value| value.is_finite())
}

fn value_to_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn value_to_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().map(|value| value as u64)),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn usage_client(provider: &str) -> Result<reqwest::blocking::Client, String> {
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("Agent Halo");

    if let Some(proxy_url) = openusage_proxy_url() {
        let proxy = reqwest::Proxy::all(&proxy_url)
            .map_err(|error| format!("Invalid OpenUsage proxy config: {error}"))?;
        let no_proxy = reqwest::NoProxy::from_string("localhost,127.0.0.1,::1");
        builder = builder.proxy(proxy.no_proxy(no_proxy));
    }

    builder
        .build()
        .map_err(|error| format!("Failed to create {provider} usage client: {error}"))
}

fn openusage_proxy_url() -> Option<String> {
    static OPENUSAGE_PROXY_URL: OnceLock<Option<String>> = OnceLock::new();
    OPENUSAGE_PROXY_URL
        .get_or_init(|| {
            let path = home_path(OPENUSAGE_PROXY_CONFIG_PATH)?;
            let text = fs::read_to_string(path).ok()?;
            let config = serde_json::from_str::<OpenUsageProxyConfigFile>(&text).ok()?;
            let proxy = config.proxy?;
            if proxy.enabled != Some(true) {
                return None;
            }
            let url = proxy.url?.trim().to_string();
            if is_supported_proxy_url(&url) {
                Some(url)
            } else {
                None
            }
        })
        .clone()
}

fn is_supported_proxy_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("socks5://") || lower.starts_with("http://") || lower.starts_with("https://")
}

fn format_http_send_error(label: &str, error: &reqwest::Error) -> String {
    let mut message = format!("{label} request failed: {error}");
    if let Some(source) = error.source() {
        message.push_str(&format!(" ({source})"));
    }
    if error.is_connect() && openusage_proxy_url().is_none() {
        message.push_str(
            ". If this network needs a proxy, add ~/.openusage/config.json with proxy.enabled and proxy.url.",
        );
    }
    message
}

fn read_keychain_password(service: &str, account: Option<&str>) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let mut args = vec!["find-generic-password", "-s", service];
        if let Some(account) = account {
            args.push("-a");
            args.push(account);
        }
        args.push("-w");
        let output = Command::new("security").args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8(output.stdout)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (service, account);
        None
    }
}

fn write_keychain_password(service: &str, value: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let account = keychain_account_for_service(service)?;
        set_generic_password(service, &account, value.as_bytes())
            .map_err(|error| format!("Keychain update failed: {error}"))
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (service, value);
        Err("Keychain writes require macOS".to_string())
    }
}

#[cfg(target_os = "macos")]
fn keychain_account_for_service(service: &str) -> Result<String, String> {
    let output = Command::new("security")
        .args(["find-generic-password", "-s", service])
        .output()
        .map_err(|error| format!("could not inspect Keychain item: {error}"))?;
    if !output.status.success() {
        return Err(
            "Keychain item is unavailable; run the provider CLI to log in again.".to_string(),
        );
    }
    let metadata = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    metadata
        .lines()
        .find_map(|line| line.trim().strip_prefix("\"acct\"<blob>=\""))
        .and_then(|value| value.strip_suffix('"'))
        .filter(|account| !account.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            "Keychain item account is unavailable; refusing to overwrite credentials.".to_string()
        })
}

fn parse_json_or_hex<T: for<'de> Deserialize<'de>>(text: &str) -> Option<T> {
    if let Ok(value) = serde_json::from_str::<T>(text) {
        return Some(value);
    }
    let mut hex = text.trim();
    if let Some(stripped) = hex.strip_prefix("0x").or_else(|| hex.strip_prefix("0X")) {
        hex = stripped;
    }
    if hex.is_empty()
        || !hex.len().is_multiple_of(2)
        || !hex.chars().all(|ch| ch.is_ascii_hexdigit())
    {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).ok())
        .collect::<Option<Vec<_>>>()?;
    let decoded = String::from_utf8(bytes).ok()?;
    serde_json::from_str::<T>(&decoded).ok()
}

fn home_path(relative: &str) -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(relative))
}

fn maybe_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

fn format_plan_label(value: &str) -> String {
    value
        .split(['_', '-', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn dollars_from_cents(cents: f64) -> String {
    format!("${:.2}", cents / 100.0)
}

fn progress_metric(
    label: &str,
    used: f64,
    resets_at: Option<String>,
    period_duration_ms: Option<u64>,
) -> UsageMetricLine {
    UsageMetricLine::Progress {
        label: label.to_string(),
        used: used.clamp(0.0, 100.0),
        limit: 100.0,
        format: UsageProgressFormat::Percent,
        resets_at,
        period_duration_ms,
    }
}

fn load_claude_auth_candidates() -> Vec<ClaudeAuthState> {
    let oauth_config = claude_oauth_config();
    claude_auth_candidates_from(
        load_stored_claude_auths(&oauth_config),
        env_text("CLAUDE_CODE_OAUTH_TOKEN"),
        oauth_config,
    )
}

fn claude_auth_candidates_from(
    mut candidates: Vec<ClaudeAuthState>,
    env_access_token: Option<String>,
    oauth_config: ClaudeOauthConfig,
) -> Vec<ClaudeAuthState> {
    if let Some(env_access_token) = env_access_token {
        let mut credentials = ClaudeCredentialsFile {
            claude_ai_oauth: Some(ClaudeOauth {
                access_token: None,
                refresh_token: None,
                expires_at: None,
                subscription_type: None,
                rate_limit_tier: None,
                scopes: None,
            }),
        };
        if let Some(oauth) = credentials.claude_ai_oauth.as_mut() {
            oauth.access_token = Some(env_access_token);
        }
        candidates.push(ClaudeAuthState {
            credentials,
            service_name: None,
            file_path: None,
            inference_only: true,
            oauth_config,
        });
    }
    candidates
}

fn load_stored_claude_auths(oauth_config: &ClaudeOauthConfig) -> Vec<ClaudeAuthState> {
    let mut candidates = load_claude_keychain_auths(oauth_config);
    if let Some(file_auth) = load_claude_file_auth(oauth_config) {
        candidates.push(file_auth);
    }
    candidates
}

fn load_claude_keychain_auths(oauth_config: &ClaudeOauthConfig) -> Vec<ClaudeAuthState> {
    let mut candidates = Vec::new();
    for service in claude_keychain_service_candidates(oauth_config) {
        let Some(text) = read_keychain_password(&service, None) else {
            continue;
        };
        let Some(credentials) = parse_json_or_hex::<ClaudeCredentialsFile>(&text) else {
            continue;
        };
        if !claude_credentials_have_access_token(&credentials) {
            continue;
        }
        candidates.push(ClaudeAuthState {
            credentials,
            service_name: Some(service),
            file_path: None,
            inference_only: false,
            oauth_config: oauth_config.clone(),
        });
    }
    candidates
}

fn load_claude_file_auth(oauth_config: &ClaudeOauthConfig) -> Option<ClaudeAuthState> {
    let path = claude_credentials_path()?;
    let text = fs::read_to_string(&path).ok()?;
    let credentials = parse_json_or_hex::<ClaudeCredentialsFile>(&text)?;
    if !claude_credentials_have_access_token(&credentials) {
        return None;
    }
    Some(ClaudeAuthState {
        credentials,
        service_name: None,
        file_path: Some(path),
        inference_only: false,
        oauth_config: oauth_config.clone(),
    })
}

fn claude_credentials_have_access_token(credentials: &ClaudeCredentialsFile) -> bool {
    credentials
        .claude_ai_oauth
        .as_ref()
        .and_then(|oauth| oauth.access_token.as_deref())
        .map(str::trim)
        .is_some_and(|token| !token.is_empty())
}

fn claude_oauth_config() -> ClaudeOauthConfig {
    let mut base_api = CLAUDE_USAGE_URL
        .strip_suffix("/api/oauth/usage")
        .unwrap_or("https://api.anthropic.com")
        .to_string();
    let mut refresh_url = CLAUDE_REFRESH_URL.to_string();
    let mut client_id = CLAUDE_CLIENT_ID.to_string();
    let mut oauth_file_suffix = String::new();

    let is_ant_user = env_text("USER_TYPE").as_deref() == Some("ant");
    if is_ant_user && env_flag("USE_LOCAL_OAUTH") {
        base_api = env_text("CLAUDE_LOCAL_OAUTH_API_BASE")
            .unwrap_or_else(|| "http://localhost:8000".to_string())
            .trim_end_matches('/')
            .to_string();
        refresh_url = format!("{base_api}/v1/oauth/token");
        client_id = CLAUDE_NON_PROD_CLIENT_ID.to_string();
        oauth_file_suffix = "-local-oauth".to_string();
    } else if is_ant_user && env_flag("USE_STAGING_OAUTH") {
        base_api = "https://api-staging.anthropic.com".to_string();
        refresh_url = "https://platform.staging.ant.dev/v1/oauth/token".to_string();
        client_id = CLAUDE_NON_PROD_CLIENT_ID.to_string();
        oauth_file_suffix = "-staging-oauth".to_string();
    }

    if let Some(custom) = env_text("CLAUDE_CODE_CUSTOM_OAUTH_URL") {
        base_api = custom.trim_end_matches('/').to_string();
        refresh_url = format!("{base_api}/v1/oauth/token");
        oauth_file_suffix = "-custom-oauth".to_string();
    }
    if let Some(override_client_id) = env_text("CLAUDE_CODE_OAUTH_CLIENT_ID") {
        client_id = override_client_id;
    }

    ClaudeOauthConfig {
        usage_url: format!("{base_api}/api/oauth/usage"),
        refresh_url,
        client_id,
        oauth_file_suffix,
    }
}

fn claude_keychain_service_candidates(oauth_config: &ClaudeOauthConfig) -> Vec<String> {
    let base = format!(
        "{}{}-credentials",
        CLAUDE_KEYCHAIN_SERVICE_PREFIX, oauth_config.oauth_file_suffix
    );
    let mut candidates = Vec::new();
    if let Some(config_dir) = env_text("CLAUDE_CONFIG_DIR") {
        let mut hasher = Sha256::new();
        hasher.update(config_dir.as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        candidates.push(format!("{}-{}", base, &digest[..8]));
    }
    candidates.push(base);
    candidates
}

fn claude_credentials_path() -> Option<PathBuf> {
    if let Some(config_dir) = env_text("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(config_dir).join(CLAUDE_CREDENTIALS_FILE));
    }
    home_dir().map(|home| home.join(CLAUDE_DEFAULT_HOME).join(CLAUDE_CREDENTIALS_FILE))
}

fn env_text(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn env_flag(name: &str) -> bool {
    env_text(name)
        .map(|value| {
            !matches!(
                value.to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        })
        .unwrap_or(false)
}

fn claude_access_token(auth: &ClaudeAuthState) -> Result<String, String> {
    auth.credentials
        .claude_ai_oauth
        .as_ref()
        .and_then(|oauth| oauth.access_token.as_deref())
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| "Claude Code access token missing. Run `claude` to log in.".to_string())
}

fn claude_can_fetch_live_usage(auth: &ClaudeAuthState) -> bool {
    if auth.inference_only {
        return false;
    }
    let Some(scopes) = auth
        .credentials
        .claude_ai_oauth
        .as_ref()
        .and_then(|oauth| oauth.scopes.as_ref())
    else {
        return true;
    };
    scopes.is_empty() || scopes.iter().any(|scope| scope == "user:profile")
}

fn claude_needs_refresh(auth: &ClaudeAuthState) -> bool {
    let Some(expires_at) = auth
        .credentials
        .claude_ai_oauth
        .as_ref()
        .and_then(|oauth| oauth.expires_at)
    else {
        return false;
    };
    let now_ms = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
    expires_at - now_ms <= CLAUDE_REFRESH_BUFFER_MS
}

fn fetch_claude_usage(
    client: &reqwest::blocking::Client,
    auth: &ClaudeAuthState,
) -> Result<Value, CodexUsageFetchError> {
    let response = client
        .get(&auth.oauth_config.usage_url)
        .bearer_auth(claude_access_token(auth).map_err(CodexUsageFetchError::Other)?)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header(reqwest::header::USER_AGENT, "claude-code/2.1.69")
        .send()
        .map_err(|error| {
            CodexUsageFetchError::Other(format_http_send_error("Claude Code usage", &error))
        })?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED
        || response.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Err(CodexUsageFetchError::Auth);
    }
    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(CodexUsageFetchError::RateLimited(read_retry_after_seconds(
            response.headers(),
        )));
    }
    if !response.status().is_success() {
        return Err(CodexUsageFetchError::Other(format!(
            "Claude Code usage request failed (HTTP {})",
            response.status().as_u16()
        )));
    }
    response.json::<Value>().map_err(|error| {
        CodexUsageFetchError::Other(format!("Claude Code usage response invalid: {error}"))
    })
}

fn read_retry_after_seconds(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

fn refresh_claude_token(
    client: &reqwest::blocking::Client,
    auth: &mut ClaudeAuthState,
) -> Result<(), String> {
    *auth = reload_claude_auth_source(auth)?;
    let source_fingerprint = claude_auth_fingerprint(auth);
    let oauth = auth
        .credentials
        .claude_ai_oauth
        .as_mut()
        .ok_or_else(|| "Claude Code OAuth data missing. Run `claude` to log in.".to_string())?;
    let refresh_token = oauth
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            "Claude Code refresh token missing. Run `claude` to log in again.".to_string()
        })?;
    let response = client
        .post(&auth.oauth_config.refresh_url)
        .json(&serde_json::json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": auth.oauth_config.client_id,
            "scope": CLAUDE_SCOPES,
        }))
        .send()
        .map_err(|error| format_http_send_error("Claude Code token refresh", &error))?;
    if !response.status().is_success() {
        return Err(format!(
            "Claude Code token refresh failed (HTTP {})",
            response.status().as_u16()
        ));
    }
    let refreshed = response
        .json::<OAuthRefreshResponse>()
        .map_err(|error| format!("Claude Code token refresh response invalid: {error}"))?;
    oauth.access_token = refreshed
        .access_token
        .or_else(|| oauth.access_token.clone());
    oauth.refresh_token = refreshed
        .refresh_token
        .or_else(|| oauth.refresh_token.clone());
    if let Some(expires_in) = refreshed.expires_in {
        oauth.expires_at =
            Some((time::OffsetDateTime::now_utc().unix_timestamp() + expires_in) * 1000);
    }
    save_claude_auth(auth, &source_fingerprint)?;
    Ok(())
}

fn reload_claude_auth_source(auth: &ClaudeAuthState) -> Result<ClaudeAuthState, String> {
    let credentials = if let Some(path) = &auth.file_path {
        let text = fs::read_to_string(path).map_err(|error| {
            format!(
                "Failed to re-read Claude Code credentials {}: {error}",
                path.display()
            )
        })?;
        parse_json_or_hex::<ClaudeCredentialsFile>(&text)
            .filter(claude_credentials_have_access_token)
            .ok_or_else(|| {
                format!(
                    "Claude Code credentials {} no longer contain a valid access token.",
                    path.display()
                )
            })?
    } else if let Some(service) = &auth.service_name {
        read_keychain_password(service, None)
            .and_then(|text| parse_json_or_hex::<ClaudeCredentialsFile>(&text))
            .filter(claude_credentials_have_access_token)
            .ok_or_else(|| {
                "Claude Code Keychain credentials are unavailable. Run `claude` to log in again."
                    .to_string()
            })?
    } else {
        return Err(
            "Claude Code environment token cannot be refreshed for live usage.".to_string(),
        );
    };

    Ok(ClaudeAuthState {
        credentials,
        service_name: auth.service_name.clone(),
        file_path: auth.file_path.clone(),
        inference_only: auth.inference_only,
        oauth_config: auth.oauth_config.clone(),
    })
}

fn save_claude_auth(
    auth: &ClaudeAuthState,
    expected_source_fingerprint: &str,
) -> Result<(), String> {
    if auth.inference_only {
        return Err(
            "Claude Code environment token cannot be refreshed for live usage.".to_string(),
        );
    }
    if claude_source_fingerprint(auth).as_deref() != Some(expected_source_fingerprint) {
        return Err("Claude Code credentials changed while refreshing; retry usage to use the newest login.".to_string());
    }
    let text = serde_json::to_string(&auth.credentials)
        .map_err(|error| format!("Failed to encode refreshed Claude Code credentials: {error}"))?;
    if let Some(path) = &auth.file_path {
        fs::write(path, text).map_err(|error| {
            format!(
                "Failed to save refreshed Claude Code credentials to {}: {error}",
                path.display()
            )
        })?;
    } else if let Some(service) = &auth.service_name {
        write_keychain_password(service, &text).map_err(|error| {
            format!("Failed to save refreshed Claude Code Keychain credentials: {error}")
        })?;
    } else {
        return Err("Claude Code credential source is unavailable for persistence.".to_string());
    }
    Ok(())
}

fn claude_source_fingerprint(auth: &ClaudeAuthState) -> Option<String> {
    let credentials = if let Some(path) = &auth.file_path {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| parse_json_or_hex::<ClaudeCredentialsFile>(&text))
    } else if let Some(service) = &auth.service_name {
        read_keychain_password(service, None)
            .and_then(|text| parse_json_or_hex::<ClaudeCredentialsFile>(&text))
    } else {
        None
    }?;
    Some(claude_credentials_fingerprint(&credentials))
}

fn claude_credentials_fingerprint(credentials: &ClaudeCredentialsFile) -> String {
    let mut hasher = Sha256::new();
    if let Some(oauth) = credentials.claude_ai_oauth.as_ref() {
        for value in [&oauth.access_token, &oauth.refresh_token] {
            hasher.update(value.as_deref().unwrap_or_default().as_bytes());
            hasher.update([0]);
        }
    }
    format!("{:x}", hasher.finalize())
}

fn claude_auth_fingerprint(auth: &ClaudeAuthState) -> String {
    claude_credentials_fingerprint(&auth.credentials)
}

fn build_claude_usage_snapshot(usage: Value, auth: &ClaudeAuthState) -> UsageSnapshot {
    let mut lines = Vec::new();
    for (key, label, period) in [
        ("five_hour", "Session", Some(5 * 60 * 60 * 1000)),
        ("seven_day", "Weekly", Some(7 * 24 * 60 * 60 * 1000)),
        (
            "seven_day_opus",
            "Opus weekly",
            Some(7 * 24 * 60 * 60 * 1000),
        ),
        (
            "seven_day_omelette",
            "Design weekly",
            Some(7 * 24 * 60 * 60 * 1000),
        ),
    ] {
        if let Some(window) = usage.get(key) {
            if let Some(used) = value_to_f64(window.get("utilization")) {
                lines.push(progress_metric(
                    label,
                    used,
                    maybe_string(window.get("resets_at")),
                    period,
                ));
            }
        }
    }
    if let Some(extra) = usage.get("extra_usage") {
        if value_to_f64(extra.get("used_credits")).unwrap_or(0.0) > 0.0
            || value_to_f64(extra.get("monthly_limit")).unwrap_or(0.0) > 0.0
        {
            let used = value_to_f64(extra.get("used_credits")).unwrap_or(0.0);
            let limit = value_to_f64(extra.get("monthly_limit")).unwrap_or(0.0);
            let value = if limit > 0.0 {
                format!(
                    "{} / {}",
                    dollars_from_cents(used),
                    dollars_from_cents(limit)
                )
            } else {
                dollars_from_cents(used)
            };
            lines.push(UsageMetricLine::Text {
                label: "Extra usage".to_string(),
                value,
            });
        }
    }
    UsageSnapshot {
        provider_id: UsageProvider::Claude,
        display_name: "Claude Code".to_string(),
        plan: claude_plan_label(auth),
        lines,
        fetched_at: now_iso(),
    }
}

fn store_claude_last_good(auth: &ClaudeAuthState, snapshot: UsageSnapshot) -> UsageSnapshot {
    let cache = CLAUDE_LAST_GOOD_USAGE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut guard) = cache.lock() {
        guard.insert(claude_auth_fingerprint(auth), snapshot.clone());
    }
    snapshot
}

fn claude_rate_limited_snapshot(
    auth: &ClaudeAuthState,
    retry_after_seconds: Option<u64>,
) -> UsageSnapshot {
    if let Some(mut snapshot) = read_claude_last_good(auth) {
        snapshot.lines.push(UsageMetricLine::Text {
            label: "Status".to_string(),
            value: claude_rate_limit_message(retry_after_seconds, true),
        });
        return snapshot;
    }
    build_claude_status_snapshot(auth, claude_rate_limit_message(retry_after_seconds, false))
}

fn read_claude_last_good(auth: &ClaudeAuthState) -> Option<UsageSnapshot> {
    CLAUDE_LAST_GOOD_USAGE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()
        .and_then(|guard| guard.get(&claude_auth_fingerprint(auth)).cloned())
}

fn claude_rate_limit_message(retry_after_seconds: Option<u64>, has_cached_usage: bool) -> String {
    let retry = retry_after_seconds
        .map(format_retry_after)
        .map(|value| format!(" · retry in {value}"))
        .unwrap_or_default();
    if has_cached_usage {
        format!("Live usage rate limited{retry}; showing last good values.")
    } else {
        format!("Live usage rate limited{retry}. Try again shortly.")
    }
}

fn format_retry_after(seconds: u64) -> String {
    if seconds >= 3_600 {
        format!("{}h", ((seconds as f64) / 3_600.0).ceil() as u64)
    } else if seconds >= 60 {
        format!("{}m", ((seconds as f64) / 60.0).ceil() as u64)
    } else {
        format!("{}s", seconds.max(1))
    }
}

fn build_claude_status_snapshot(auth: &ClaudeAuthState, message: String) -> UsageSnapshot {
    UsageSnapshot {
        provider_id: UsageProvider::Claude,
        display_name: "Claude Code".to_string(),
        plan: claude_plan_label(auth),
        lines: vec![UsageMetricLine::Text {
            label: "Status".to_string(),
            value: message,
        }],
        fetched_at: now_iso(),
    }
}

fn claude_plan_label(auth: &ClaudeAuthState) -> Option<String> {
    let oauth = auth.credentials.claude_ai_oauth.as_ref()?;
    let base = oauth.subscription_type.as_deref().map(format_plan_label)?;
    let Some(tier) = oauth.rate_limit_tier.as_deref() else {
        return Some(base);
    };
    let Some(multiplier) = first_rate_limit_multiplier(tier) else {
        return Some(base);
    };
    Some(format!("{base} {multiplier}"))
}

fn first_rate_limit_multiplier(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    for start in 0..bytes.len() {
        if !bytes[start].is_ascii_digit() {
            continue;
        }
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end < bytes.len() && bytes[end].eq_ignore_ascii_case(&b'x') {
            return Some(value[start..=end].to_string());
        }
    }
    None
}

fn read_cursor_state_value(key: &str) -> Option<String> {
    let db = home_path(CURSOR_STATE_DB)?;
    if !db.exists() {
        return None;
    }
    let sql = format!(
        "SELECT value FROM ItemTable WHERE key = '{}' LIMIT 1;",
        key.replace('\'', "''")
    );
    let output = Command::new("sqlite3").arg(db).arg(sql).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn write_cursor_state_value(key: &str, value: &str) -> Result<(), String> {
    let db = home_path(CURSOR_STATE_DB)
        .ok_or_else(|| "Cursor state database path unavailable.".to_string())?;
    if !db.exists() {
        return Err("Cursor state database is unavailable.".to_string());
    }
    let escaped_key = key.replace('\'', "''");
    let escaped_value = value.replace('\'', "''");
    let sql = format!(
        "INSERT OR REPLACE INTO ItemTable(key, value) VALUES ('{escaped_key}', '{escaped_value}');"
    );
    let mut child = Command::new("sqlite3")
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Failed to open Cursor state database: {error}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "Failed to open Cursor state database input.".to_string())?
        .write_all(sql.as_bytes())
        .map_err(|error| format!("Failed to write Cursor state database update: {error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("Failed to save Cursor state database: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if detail.is_empty() {
            "Cursor state database update failed.".to_string()
        } else {
            format!("Cursor state database update failed: {detail}")
        })
    }
}

fn load_cursor_auth() -> Option<CursorAuthState> {
    let sqlite_access = read_cursor_state_value("cursorAuth/accessToken");
    let sqlite_refresh = read_cursor_state_value("cursorAuth/refreshToken");
    if sqlite_access.is_some() || sqlite_refresh.is_some() {
        return Some(CursorAuthState {
            access_token: sqlite_access,
            refresh_token: sqlite_refresh,
            source: CursorAuthSource::Sqlite,
        });
    }

    let access_token = read_keychain_password(CURSOR_ACCESS_KEYCHAIN_SERVICE, None);
    let refresh_token = read_keychain_password(CURSOR_REFRESH_KEYCHAIN_SERVICE, None);
    if access_token.is_some() || refresh_token.is_some() {
        return Some(CursorAuthState {
            access_token,
            refresh_token,
            source: CursorAuthSource::Keychain,
        });
    }
    None
}

fn cursor_access_token(auth: &CursorAuthState) -> Result<String, String> {
    auth.access_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            "Cursor access token missing. Sign in via Cursor app or run `agent login`.".to_string()
        })
}

fn cursor_session_from_access_token(access_token: &str) -> Option<CursorSession> {
    let payload = access_token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| URL_SAFE.decode(payload))
        .ok()?;
    let payload = serde_json::from_slice::<Value>(&decoded).ok()?;
    let subject = payload.get("sub")?.as_str()?.trim();
    let mut parts = subject.split('|');
    let first = parts.next()?.trim();
    let user_id = parts.next().unwrap_or(first).trim();
    if user_id.is_empty() {
        return None;
    }
    Some(CursorSession {
        user_id: user_id.to_string(),
        cookie_value: format!("{user_id}%3A%3A{access_token}"),
    })
}

fn persist_cursor_token(source: &CursorAuthSource, key: &str, token: &str) -> Result<(), String> {
    match source {
        CursorAuthSource::Sqlite => write_cursor_state_value(key, token),
        CursorAuthSource::Keychain => {
            let service = if key == "cursorAuth/refreshToken" {
                CURSOR_REFRESH_KEYCHAIN_SERVICE
            } else {
                CURSOR_ACCESS_KEYCHAIN_SERVICE
            };
            write_keychain_password(service, token)
        }
    }
}

fn fetch_cursor_usage_export(
    client: &reqwest::blocking::Client,
    access_token: &str,
    now: time::OffsetDateTime,
) -> Result<CursorUsageExport, ()> {
    let session = cursor_session_from_access_token(access_token).ok_or(())?;
    let end_date = now.unix_timestamp_nanos() / 1_000_000;
    let start_date = (now - time::Duration::days(30)).unix_timestamp_nanos() / 1_000_000;
    let response = client
        .get(CURSOR_USAGE_EXPORT_URL)
        .query(&[
            ("startDate", start_date.to_string()),
            ("endDate", end_date.to_string()),
            ("strategy", "tokens".to_string()),
        ])
        .header(
            reqwest::header::COOKIE,
            format!("WorkosCursorSessionToken={}", session.cookie_value),
        )
        .header(reqwest::header::ACCEPT, "text/csv")
        .send()
        .map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    let csv = response.text().map_err(|_| ())?;
    parse_cursor_usage_export(&csv, now.offset()).map_err(|_| ())
}

fn parse_cursor_usage_export(
    csv: &str,
    local_offset: time::UtcOffset,
) -> Result<CursorUsageExport, ()> {
    const REQUIRED_COLUMNS: [&str; 6] = [
        "Date",
        "Model",
        "Input (w/ Cache Write)",
        "Input (w/o Cache Write)",
        "Cache Read",
        "Output Tokens",
    ];

    let rows = parse_cursor_csv_rows(csv)?;
    let Some(header) = rows.first() else {
        return Err(());
    };
    let header = header
        .iter()
        .map(|value| value.trim().trim_start_matches('\u{feff}').to_string())
        .collect::<Vec<_>>();
    if header.len() != header.iter().collect::<HashSet<_>>().len() {
        return Err(());
    }
    let mut columns = BTreeMap::new();
    for required in REQUIRED_COLUMNS {
        let Some(index) = header.iter().position(|value| value == required) else {
            return Err(());
        };
        columns.insert(required, index);
    }

    let mut daily: BTreeMap<String, CursorUsageExportDay> = BTreeMap::new();
    for row in rows.iter().skip(1) {
        if row.len() != header.len() {
            continue;
        }
        let Some(date) = cursor_export_day_key(&row[columns["Date"]], local_offset) else {
            continue;
        };
        let model = row[columns["Model"]].trim();
        let Some(tokens) = [
            "Input (w/ Cache Write)",
            "Input (w/o Cache Write)",
            "Cache Read",
            "Output Tokens",
        ]
        .iter()
        .map(|column| parse_cursor_token_value(&row[columns[*column]]))
        .try_fold(0_u64, |total, value| total.checked_add(value?)) else {
            continue;
        };
        if model.is_empty() {
            continue;
        }
        let day = daily
            .entry(date.clone())
            .or_insert_with(|| CursorUsageExportDay {
                date,
                total_tokens: 0,
                models: BTreeMap::new(),
            });
        let Some(total_tokens) = day.total_tokens.checked_add(tokens) else {
            continue;
        };
        let model_tokens = day.models.get(model).copied().unwrap_or(0);
        let Some(model_tokens) = model_tokens.checked_add(tokens) else {
            continue;
        };
        day.total_tokens = total_tokens;
        day.models.insert(model.to_string(), model_tokens);
    }
    Ok(CursorUsageExport {
        daily: daily.into_values().collect(),
    })
}

fn parse_cursor_csv_rows(csv: &str) -> Result<Vec<Vec<String>>, ()> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Start,
        Unquoted,
        Quoted,
        QuoteClosed,
    }

    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut state = State::Start;
    let mut characters = csv.chars().peekable();
    while let Some(character) = characters.next() {
        if state == State::Quoted {
            if character == '"' {
                if characters.peek() == Some(&'"') {
                    field.push('"');
                    characters.next();
                } else {
                    state = State::QuoteClosed;
                }
            } else {
                field.push(character);
            }
            continue;
        }
        match (state, character) {
            (State::Start, '"') => state = State::Quoted,
            (State::Start, ',') => {
                row.push(std::mem::take(&mut field));
            }
            (State::Start, '\r' | '\n') => {
                if character == '\r' && characters.peek() == Some(&'\n') {
                    characters.next();
                }
                row.push(std::mem::take(&mut field));
                if row.iter().any(|value| !value.is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            (State::Start, value) => {
                field.push(value);
                state = State::Unquoted;
            }
            (State::Unquoted, ',') => {
                row.push(std::mem::take(&mut field));
                state = State::Start;
            }
            (State::Unquoted, '\r' | '\n') => {
                if character == '\r' && characters.peek() == Some(&'\n') {
                    characters.next();
                }
                row.push(std::mem::take(&mut field));
                if row.iter().any(|value| !value.is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
                state = State::Start;
            }
            (State::Unquoted, '"') => return Err(()),
            (State::Unquoted, value) => field.push(value),
            (State::QuoteClosed, ',') => {
                row.push(std::mem::take(&mut field));
                state = State::Start;
            }
            (State::QuoteClosed, '\r' | '\n') => {
                if character == '\r' && characters.peek() == Some(&'\n') {
                    characters.next();
                }
                row.push(std::mem::take(&mut field));
                if row.iter().any(|value| !value.is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
                state = State::Start;
            }
            (State::QuoteClosed, _) => return Err(()),
            (State::Quoted, _) => unreachable!(),
        }
    }
    if state == State::Quoted {
        return Err(());
    }
    if !field.is_empty() || !row.is_empty() || state == State::QuoteClosed {
        row.push(field);
        if row.iter().any(|value| !value.is_empty()) {
            rows.push(row);
        }
    }
    Ok(rows)
}

fn parse_cursor_token_value(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() {
        return Some(0);
    }
    let groups = value.split(',').collect::<Vec<_>>();
    if groups.len() > 1
        && (groups[0].is_empty()
            || groups[0].len() > 3
            || !groups[0].bytes().all(|byte| byte.is_ascii_digit())
            || groups[1..]
                .iter()
                .any(|group| group.len() != 3 || !group.bytes().all(|byte| byte.is_ascii_digit())))
    {
        return None;
    }
    let digits = groups.concat();
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn cursor_export_day_key(value: &str, local_offset: time::UtcOffset) -> Option<String> {
    let value = value.trim();
    if let Ok(timestamp) =
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
    {
        return Some(local_day_key(timestamp.to_offset(local_offset)));
    }
    let date = value.get(..10)?;
    let year = date.get(..4)?.parse::<i32>().ok()?;
    let month = date.get(5..7)?.parse::<u8>().ok()?;
    let day = date.get(8..10)?.parse::<u8>().ok()?;
    let month = time::Month::try_from(month).ok()?;
    time::Date::from_calendar_date(year, month, day).ok()?;
    Some(date.to_string())
}

fn append_cursor_usage_export(
    snapshot: &mut UsageSnapshot,
    export: &CursorUsageExport,
    now: time::OffsetDateTime,
) {
    let (today_key, yesterday_key) = codex_history_day_keys(now);
    let today = export.daily.iter().find(|day| day.date == today_key);
    let yesterday = export.daily.iter().find(|day| day.date == yesterday_key);
    snapshot.lines.push(UsageMetricLine::Text {
        label: "Today".to_string(),
        value: format_cursor_tokens(today.map(|day| day.total_tokens).unwrap_or(0)),
    });
    snapshot.lines.push(UsageMetricLine::Text {
        label: "Yesterday".to_string(),
        value: format_cursor_tokens(yesterday.map(|day| day.total_tokens).unwrap_or(0)),
    });
    let total_tokens = export
        .daily
        .iter()
        .fold(0_u64, |total, day| total.saturating_add(day.total_tokens));
    snapshot.lines.push(UsageMetricLine::Text {
        label: "Last 30 Days".to_string(),
        value: format_cursor_tokens(total_tokens),
    });

    let mut points = export
        .daily
        .iter()
        .map(|day| UsageBarChartPoint {
            label: cursor_day_display_label(&day.date),
            value: day.total_tokens as f64,
            value_label: format_cursor_tokens(day.total_tokens),
        })
        .collect::<Vec<_>>();
    if points.len() > 31 {
        points = points.split_off(points.len() - 31);
    }
    if !points.is_empty() {
        snapshot.lines.push(UsageMetricLine::BarChart {
            label: "Usage Trend".to_string(),
            points,
            note: Some("From your Cursor usage export.".to_string()),
            color: Some("#74AA9C".to_string()),
        });
    }

    let mut models = BTreeMap::<String, u64>::new();
    for day in &export.daily {
        for (model, tokens) in &day.models {
            *models.entry(model.clone()).or_default() += tokens;
        }
    }
    let model_total = models
        .values()
        .fold(0_u64, |total, tokens| total.saturating_add(*tokens));
    let mut shares = models.into_iter().collect::<Vec<_>>();
    shares.sort_by(|(left_model, left_tokens), (right_model, right_tokens)| {
        right_tokens
            .cmp(left_tokens)
            .then_with(|| left_model.cmp(right_model))
    });
    for (model, tokens) in shares.into_iter().take(5) {
        if model_total == 0 || tokens == 0 {
            continue;
        }
        snapshot.lines.push(UsageMetricLine::Text {
            label: model,
            value: format_percent_label((tokens as f64 / model_total as f64) * 100.0),
        });
    }
}

fn format_cursor_tokens(tokens: u64) -> String {
    format!("{} tokens", format_compact_number(tokens as f64))
}

fn cursor_day_display_label(date: &str) -> String {
    format!(
        "{}/{}",
        date[5..7].trim_start_matches('0'),
        date[8..10].trim_start_matches('0')
    )
}

fn fetch_cursor_json(
    client: &reqwest::blocking::Client,
    url: &str,
    auth: &CursorAuthState,
) -> Result<Value, CodexUsageFetchError> {
    let response = client
        .post(url)
        .bearer_auth(cursor_access_token(auth).map_err(CodexUsageFetchError::Other)?)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("Connect-Protocol-Version", "1")
        .body("{}")
        .send()
        .map_err(|error| {
            CodexUsageFetchError::Other(format_http_send_error("Cursor usage", &error))
        })?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED
        || response.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Err(CodexUsageFetchError::Auth);
    }
    if !response.status().is_success() {
        return Err(CodexUsageFetchError::Other(format!(
            "Cursor usage request failed (HTTP {})",
            response.status().as_u16()
        )));
    }
    response.json::<Value>().map_err(|error| {
        CodexUsageFetchError::Other(format!("Cursor usage response invalid: {error}"))
    })
}

fn refresh_cursor_token(
    client: &reqwest::blocking::Client,
    auth: &mut CursorAuthState,
) -> Result<(), String> {
    let refresh_token = auth
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            "Cursor refresh token missing. Sign in via Cursor app or run `agent login`.".to_string()
        })?;
    let response = client
        .post(CURSOR_REFRESH_URL)
        .json(&serde_json::json!({
            "grant_type": "refresh_token",
            "client_id": CURSOR_CLIENT_ID,
            "refresh_token": refresh_token,
        }))
        .send()
        .map_err(|error| format_http_send_error("Cursor token refresh", &error))?;
    if !response.status().is_success() {
        return Err(format!(
            "Cursor token refresh failed (HTTP {})",
            response.status().as_u16()
        ));
    }
    let body = response
        .json::<Value>()
        .map_err(|error| format!("Cursor token refresh response invalid: {error}"))?;
    if body.get("shouldLogout").and_then(Value::as_bool) == Some(true) {
        return Err(
            "Cursor session expired. Sign in via Cursor app or run `agent login`.".to_string(),
        );
    }
    if let Some(access_token) = maybe_string(body.get("access_token")) {
        persist_cursor_token(&auth.source, "cursorAuth/accessToken", &access_token)?;
        auth.access_token = Some(access_token);
    }
    if let Some(refresh_token) = maybe_string(body.get("refresh_token")) {
        persist_cursor_token(&auth.source, "cursorAuth/refreshToken", &refresh_token)?;
        auth.refresh_token = Some(refresh_token);
    }
    Ok(())
}

fn build_cursor_usage_snapshot(
    usage: Value,
    plan: Option<String>,
) -> Result<UsageSnapshot, String> {
    let plan_usage = usage
        .get("planUsage")
        .ok_or_else(|| "Cursor usage data unavailable.".to_string())?;
    let mut lines = Vec::new();
    let reset = value_to_i64(usage.get("billingCycleEnd")).and_then(unix_millis_to_iso);
    let duration = cursor_billing_duration_ms(&usage);

    if let Some(percent) = value_to_f64(plan_usage.get("totalPercentUsed")) {
        lines.push(progress_metric(
            "Plan usage",
            percent,
            reset.clone(),
            duration,
        ));
    } else if let (Some(total), Some(limit)) = (
        value_to_f64(plan_usage.get("totalSpend")),
        value_to_f64(plan_usage.get("limit")),
    ) {
        if limit > 0.0 {
            lines.push(progress_metric(
                "Plan usage",
                (total / limit) * 100.0,
                reset.clone(),
                duration,
            ));
        }
    }
    if let Some(percent) = value_to_f64(plan_usage.get("autoPercentUsed")) {
        lines.push(progress_metric(
            "Auto usage",
            percent,
            reset.clone(),
            duration,
        ));
    }
    if let Some(percent) = value_to_f64(plan_usage.get("apiPercentUsed")) {
        lines.push(progress_metric("API usage", percent, reset, duration));
    }
    if let Some(remaining) = value_to_f64(plan_usage.get("remaining")) {
        lines.push(UsageMetricLine::Text {
            label: "Credits".to_string(),
            value: format!("{} left", dollars_from_cents(remaining)),
        });
    }
    if lines.is_empty() {
        return Err("Cursor usage data unavailable.".to_string());
    }
    Ok(UsageSnapshot {
        provider_id: UsageProvider::Cursor,
        display_name: "Cursor".to_string(),
        plan,
        lines,
        fetched_at: now_iso(),
    })
}

fn cursor_billing_duration_ms(usage: &Value) -> Option<u64> {
    let start = value_to_i64(usage.get("billingCycleStart"))?;
    let end = value_to_i64(usage.get("billingCycleEnd"))?;
    if end > start {
        Some((end - start) as u64)
    } else {
        None
    }
}

fn unix_millis_to_iso(ms: i64) -> Option<String> {
    let seconds = ms.div_euclid(1000);
    let nanos = (ms.rem_euclid(1000) * 1_000_000) as u32;
    time::OffsetDateTime::from_unix_timestamp(seconds)
        .ok()
        .and_then(|value| value.replace_nanosecond(nanos).ok())
        .and_then(|value| {
            value
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
}

#[derive(Debug, Clone)]
struct AntigravityLsDiscovery {
    pid: String,
    csrf: String,
    extension_port: Option<u16>,
}

#[derive(Debug, Clone, Default)]
struct AntigravityAuth {
    access_token: Option<String>,
    refresh_token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AntigravityCloudError {
    Auth,
    Unavailable,
}

fn load_antigravity_auth() -> Option<AntigravityAuth> {
    let raw = read_keychain_password(AGY_KEYCHAIN_SERVICE, Some(AGY_KEYCHAIN_ACCOUNT))?;
    let text = unwrap_go_keyring(&raw)?;
    let value = serde_json::from_str::<Value>(&text).ok();
    let access_token = value
        .as_ref()
        .and_then(|value| {
            find_antigravity_auth_string(
                value,
                &[
                    "access_token",
                    "accessToken",
                    "token",
                    "id_token",
                    "idToken",
                    "bearerToken",
                    "auth_token",
                    "authToken",
                ],
            )
        })
        .or_else(|| {
            let text = text.strip_prefix("Bearer ").unwrap_or(&text).trim();
            (!text.is_empty()).then(|| text.to_string())
        });
    let refresh_token = value
        .as_ref()
        .and_then(|value| find_antigravity_auth_string(value, &["refresh_token", "refreshToken"]));
    if access_token.is_none() && refresh_token.is_none() {
        return None;
    }
    Some(AntigravityAuth {
        access_token,
        refresh_token,
    })
}

fn unwrap_go_keyring(raw: &str) -> Option<String> {
    let text = raw.trim();
    let text = if let Some(encoded) = text.strip_prefix("go-keyring-base64:") {
        let decoded = STANDARD.decode(encoded.trim()).ok()?;
        String::from_utf8(decoded).ok()?
    } else {
        text.to_string()
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn find_antigravity_auth_string(value: &Value, keys: &[&str]) -> Option<String> {
    if let Some(object) = value.as_object() {
        let source = object
            .get("token")
            .and_then(Value::as_object)
            .unwrap_or(object);
        for key in keys {
            if let Some(value) = source
                .get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                return Some(value.to_string());
            }
        }
        for key in ["tokens", "oauth", "oauth2", "credentials", "auth"] {
            if let Some(nested) = object.get(key) {
                if let Some(value) = find_antigravity_auth_string(nested, keys) {
                    return Some(value);
                }
            }
        }
    }
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn fetch_antigravity_cloud_json(
    client: &reqwest::blocking::Client,
    path: &str,
    token: &str,
    user_agent: &str,
    body: &Value,
) -> Result<Value, AntigravityCloudError> {
    for base_url in AGY_CLOUD_CODE_BASE_URLS {
        let response = client
            .post(format!("{base_url}{path}"))
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .header(reqwest::header::USER_AGENT, user_agent)
            .json(body)
            .send();
        let Ok(response) = response else {
            continue;
        };
        if response.status() == reqwest::StatusCode::UNAUTHORIZED
            || response.status() == reqwest::StatusCode::FORBIDDEN
        {
            return Err(AntigravityCloudError::Auth);
        }
        if !response.status().is_success() {
            continue;
        }
        return response
            .json::<Value>()
            .map_err(|_| AntigravityCloudError::Unavailable);
    }
    Err(AntigravityCloudError::Unavailable)
}

// At most two blocking requests, each bounded independently. A complete preferred
// summary needs no fallback: later hosts cannot change a first-usable bucket.
fn fetch_antigravity_cloud_quota_lines(
    client: &reqwest::blocking::Client,
    token: &str,
    base_urls: &[&str],
) -> Result<Option<Vec<UsageMetricLine>>, AntigravityCloudError> {
    let mut summaries = Vec::new();
    let mut auth_failed = false;
    for base_url in base_urls.iter().take(2) {
        let response = client
            .post(format!("{base_url}{AGY_CLOUD_QUOTA_SUMMARY_PATH}"))
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::USER_AGENT, "antigravity")
            .timeout(Duration::from_secs(12))
            .json(&serde_json::json!({}))
            .send();
        let Ok(response) = response else { continue };
        if response.status() == reqwest::StatusCode::UNAUTHORIZED
            || response.status() == reqwest::StatusCode::FORBIDDEN
        {
            auth_failed = true;
            continue;
        }
        if !response.status().is_success() {
            continue;
        }
        if let Ok(value) = response.json::<Value>() {
            summaries.push(value);
            if let Some(lines) = build_antigravity_quota_summaries_lines(&summaries) {
                if lines.len() == 4 {
                    return Ok(Some(lines));
                }
            }
        }
    }
    let lines = build_antigravity_quota_summaries_lines(&summaries);
    if lines.is_some() {
        Ok(lines)
    } else if auth_failed {
        Err(AntigravityCloudError::Auth)
    } else if !summaries.is_empty() {
        Ok(None)
    } else {
        Err(AntigravityCloudError::Unavailable)
    }
}

fn antigravity_client_user_agent() -> String {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    format!("antigravity/2.24.0 (aidev_client; os_type=darwin; arch={arch})")
}

fn antigravity_load_code_assist_body() -> Value {
    serde_json::json!({
        "metadata": {
            "ideType": "ANTIGRAVITY",
            "platform": "PLATFORM_UNSPECIFIED",
            "pluginType": "GEMINI"
        }
    })
}

fn fetch_antigravity_cloud_snapshot(
    client: &reqwest::blocking::Client,
    auth: &AntigravityAuth,
) -> Result<Option<UsageSnapshot>, AntigravityCloudError> {
    let token = auth
        .access_token
        .as_deref()
        .filter(|token| !token.trim().is_empty())
        .ok_or(AntigravityCloudError::Auth)?;
    let Some(lines) =
        fetch_antigravity_cloud_quota_lines(client, token, &AGY_CLOUD_CODE_BASE_URLS)?
    else {
        return Ok(None);
    };
    let plan = fetch_antigravity_cloud_json(
        client,
        AGY_CLOUD_LOAD_CODE_ASSIST_PATH,
        token,
        &antigravity_client_user_agent(),
        &antigravity_load_code_assist_body(),
    )
    .ok()
    .and_then(|value| read_antigravity_cloud_plan(&value));
    Ok(Some(UsageSnapshot {
        provider_id: UsageProvider::Agy,
        display_name: "Antigravity".to_string(),
        plan,
        lines,
        fetched_at: now_iso(),
    }))
}

fn read_antigravity_cloud_plan(value: &Value) -> Option<String> {
    match value.pointer("/paidTier/id").and_then(Value::as_str) {
        Some("g1-pro-tier") => return Some("Pro".to_string()),
        Some("g1-ultra-tier") => return Some("Ultra".to_string()),
        Some("g1-ultra-lite-tier") => return Some("Ultra Lite".to_string()),
        _ => {}
    }
    value
        .get("paidTier")
        .and_then(|tier| tier.get("name"))
        .and_then(Value::as_str)
        .map(format_plan_label)
        .or_else(|| {
            value
                .get("currentTier")
                .and_then(|tier| tier.get("name"))
                .and_then(Value::as_str)
                .map(format_plan_label)
        })
}

fn refresh_antigravity_auth(
    client: &reqwest::blocking::Client,
    auth: &mut AntigravityAuth,
) -> Result<(), AntigravityCloudError> {
    let refresh_token = auth
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or(AntigravityCloudError::Auth)?;
    let (client_id, client_secret) =
        load_antigravity_oauth_client().ok_or(AntigravityCloudError::Unavailable)?;
    let response = client
        .post(AGY_GOOGLE_OAUTH_URL)
        .form(&[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .map_err(|_| AntigravityCloudError::Unavailable)?;
    if response.status().is_success() {
        let body = response
            .json::<Value>()
            .map_err(|_| AntigravityCloudError::Unavailable)?;
        auth.access_token = body
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(ToOwned::to_owned);
        return auth
            .access_token
            .as_ref()
            .map(|_| ())
            .ok_or(AntigravityCloudError::Unavailable);
    }
    if response.status().is_client_error() {
        Err(AntigravityCloudError::Auth)
    } else {
        Err(AntigravityCloudError::Unavailable)
    }
}

fn load_antigravity_oauth_client() -> Option<(String, String)> {
    let client_id = env_text(AGY_GOOGLE_CLIENT_ID_ENV);
    let client_secret = env_text(AGY_GOOGLE_CLIENT_SECRET_ENV);
    if let (Some(client_id), Some(client_secret)) = (client_id, client_secret) {
        return Some((client_id, client_secret));
    }

    let path = home_path(AGY_GOOGLE_OAUTH_CONFIG_PATH)?;
    let text = fs::read_to_string(path).ok()?;
    let value = serde_json::from_str::<Value>(&text).ok()?;
    parse_antigravity_oauth_client(&value)
}

fn parse_antigravity_oauth_client(value: &Value) -> Option<(String, String)> {
    let client_id = maybe_string(value.get("client_id"))?;
    let client_secret = maybe_string(value.get("client_secret"))?;
    Some((client_id, client_secret))
}

// The installed CLI owns its current quota route and auth. `usage --json` (and the
// legacy `/usage` print command fallback) are read-only commands, not agent prompts.
// Never parse human responses or forward command envelopes (which can contain
// account/session metadata).
const AGY_CLI_STDOUT_LIMIT: usize = 256 * 1024;
const AGY_CLI_STDERR_LIMIT: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AntigravityCliError {
    NotInstalled,
    NotSignedIn,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AntigravityCliOutput {
    success: bool,
    stdout: Option<Vec<u8>>,
    stderr: Vec<u8>,
}

const AGY_CLI_STRIPPED_ENV_VARS: [&str; 13] = [
    "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
    "AGY_ACP_FORCE_FILE_STORAGE",
    "GEMINI_HOME",
    "ANTIGRAVITY_APP_DATA_DIR",
    "ANTIGRAVITY_AGENT",
    "ANTIGRAVITY_AGENTAPI_EXE",
    "ANTIGRAVITY_CSRF_TOKEN",
    "ANTIGRAVITY_LS_ADDRESS",
    "ANTIGRAVITY_LS_VERSION",
    "ANTIGRAVITY_CONVERSATION_ID",
    "ANTIGRAVITY_ROOT_CONVERSATION_ID",
    "ANTIGRAVITY_TRAJECTORY_ID",
    "ANTIGRAVITY_SOURCE_METADATA",
];

fn build_antigravity_cli_command(args: &[&str], path: &str, home: &Path) -> Command {
    let mut command = Command::new("agy");
    command.args(args).env("PATH", path).current_dir(home);
    for key in AGY_CLI_STRIPPED_ENV_VARS {
        command.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if let Some(name) = key.to_str() {
            if name.starts_with("AGY_")
                || name.starts_with("ANTIGRAVITY_")
                || name.starts_with("T3_")
                || name.starts_with("T3CODE_")
            {
                command.env_remove(&key);
            }
        }
    }
    command
}

fn is_antigravity_cli_not_signed_in(stdout: &[u8], stderr: &[u8]) -> bool {
    let stdout_text = String::from_utf8_lossy(stdout).to_ascii_lowercase();
    let stderr_text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    const PATTERNS: [&str; 4] = [
        "sign in",
        "not signed in",
        "authentication required",
        "please visit the url to log in",
    ];
    PATTERNS
        .iter()
        .any(|pattern| stdout_text.contains(pattern) || stderr_text.contains(pattern))
}

fn is_antigravity_cli_unknown_command(stdout: &[u8], stderr: &[u8]) -> bool {
    let stdout_text = String::from_utf8_lossy(stdout).to_ascii_lowercase();
    let stderr_text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    const PATTERNS: [&str; 4] = [
        "unknown command",
        "unknown flag",
        "flag provided but not defined",
        "unrecognized",
    ];
    PATTERNS
        .iter()
        .any(|pattern| stdout_text.contains(pattern) || stderr_text.contains(pattern))
}

fn interpret_antigravity_cli_output(
    output: &AntigravityCliOutput,
) -> Result<UsageSnapshot, AntigravityCliError> {
    let stdout = output.stdout.as_deref().unwrap_or_default();
    if !output.success {
        return if is_antigravity_cli_not_signed_in(stdout, &output.stderr) {
            Err(AntigravityCliError::NotSignedIn)
        } else {
            Err(AntigravityCliError::Unavailable)
        };
    }
    let Some(bytes) = output.stdout.as_deref() else {
        return Err(if is_antigravity_cli_not_signed_in(&[], &output.stderr) {
            AntigravityCliError::NotSignedIn
        } else {
            AntigravityCliError::Unavailable
        });
    };
    match parse_antigravity_cli_output(bytes) {
        Ok(snapshot) => Ok(snapshot),
        Err(_) if is_antigravity_cli_not_signed_in(bytes, &output.stderr) => {
            Err(AntigravityCliError::NotSignedIn)
        }
        Err(error) => Err(error),
    }
}

fn read_antigravity_cli_usage() -> Result<UsageSnapshot, AntigravityCliError> {
    let path = enriched_cli_path();
    let home = home_dir().ok_or(AntigravityCliError::Unavailable)?;
    let primary = run_antigravity_cli_command(
        build_antigravity_cli_command(&["usage", "--json"], &path, &home),
        Duration::from_secs(6),
    )?;
    if !primary.success {
        let stdout = primary.stdout.as_deref().unwrap_or_default();
        if is_antigravity_cli_not_signed_in(stdout, &primary.stderr) {
            return Err(AntigravityCliError::NotSignedIn);
        }
        if !is_antigravity_cli_unknown_command(stdout, &primary.stderr) {
            return Err(AntigravityCliError::Unavailable);
        }
        let legacy = run_antigravity_cli_command(
            build_antigravity_cli_command(
                &["--output-format", "json", "-p", "/usage"],
                &path,
                &home,
            ),
            Duration::from_secs(8),
        )?;
        return interpret_antigravity_cli_output(&legacy);
    }
    interpret_antigravity_cli_output(&primary)
}

fn parse_antigravity_cli_output(bytes: &[u8]) -> Result<UsageSnapshot, AntigravityCliError> {
    let value =
        serde_json::from_slice::<Value>(bytes).map_err(|_| AntigravityCliError::Unavailable)?;
    parse_antigravity_cli_usage(&value).ok_or(AntigravityCliError::Unavailable)
}

fn run_antigravity_cli_command(
    mut command: Command,
    timeout: Duration,
) -> Result<AntigravityCliOutput, AntigravityCliError> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                AntigravityCliError::NotInstalled
            } else {
                AntigravityCliError::Unavailable
            }
        })?;
    let stdout = child
        .stdout
        .take()
        .ok_or(AntigravityCliError::Unavailable)?;
    let stderr = child
        .stderr
        .take()
        .ok_or(AntigravityCliError::Unavailable)?;
    let (stdout_tx, stdout_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(AGY_CLI_STDOUT_LIMIT as u64 + 1)
            .read_to_end(&mut bytes);
        let _ = stdout_tx
            .send((result.is_ok() && bytes.len() <= AGY_CLI_STDOUT_LIMIT).then_some(bytes));
    });
    let (stderr_tx, stderr_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr
            .take(AGY_CLI_STDERR_LIMIT as u64)
            .read_to_end(&mut bytes);
        let _ = stderr_tx.send(bytes);
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Err(_) => break None,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Ok(None) => break None,
        }
    };
    // Terminate this read's entire process group, including any helper retaining
    // stdout/stderr, before waiting for bounded readers. Never leave a CLI turn alive.
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    let Some(status) = status else {
        return Err(AntigravityCliError::Unavailable);
    };
    let drain_timeout = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(100));
    let stdout = stdout_rx.recv_timeout(drain_timeout).ok().flatten();
    let stderr = stderr_rx
        .recv_timeout(drain_timeout)
        .ok()
        .unwrap_or_default();
    Ok(AntigravityCliOutput {
        success: status.success(),
        stdout,
        stderr,
    })
}

fn parse_antigravity_cli_usage(value: &Value) -> Option<UsageSnapshot> {
    let groups = if let Some(num_turns) = value.get("num_turns") {
        if num_turns.as_u64() != Some(0)
            || value
                .pointer("/command/name")
                .and_then(Value::as_str)?
                .trim_start_matches('/')
                != "usage"
        {
            return None;
        }
        value.pointer("/command/data/groups")?.as_array()?
    } else if value.get("command").is_some() {
        return None;
    } else if let Some(groups) = value.get("groups") {
        groups.as_array()?
    } else {
        value.pointer("/data/groups")?.as_array()?
    };
    for group in groups {
        group.get("name")?.as_str()?;
        for bucket in group.get("buckets")?.as_array()? {
            let bucket = bucket.as_object()?;
            let id = bucket.get("id")?.as_str()?;
            if id.trim().is_empty() || id != id.trim() {
                return None;
            }
            let shared_bucket = matches!(id, "gemini-5h" | "gemini-weekly" | "3p-5h" | "3p-weekly");
            match bucket.get("remaining_fraction") {
                Some(fraction) if fraction.as_f64().is_some_and(f64::is_finite) => {}
                None if !shared_bucket => {}
                _ => return None,
            }
            match bucket.get("reset_time") {
                None | Some(Value::Null) => {}
                Some(Value::String(reset)) => {
                    time::OffsetDateTime::parse(
                        reset,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .ok()?;
                }
                _ => return None,
            }
        }
    }
    let normalized_groups = groups
        .iter()
        .map(|group| {
            let buckets = group
                .get("buckets")
                .and_then(Value::as_array)
                .map(|buckets| {
                    buckets
                        .iter()
                        .map(|bucket| {
                            serde_json::json!({
                                "bucketId": bucket.get("id"),
                                "remainingFraction": bucket.get("remaining_fraction"),
                                "resetTime": bucket.get("reset_time"),
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            serde_json::json!({"displayName": group.get("name"), "buckets": buckets})
        })
        .collect::<Vec<_>>();
    Some(UsageSnapshot {
        provider_id: UsageProvider::Agy,
        display_name: "Antigravity".to_string(),
        plan: None,
        lines: build_antigravity_quota_summary_lines(
            &serde_json::json!({"groups": normalized_groups}),
        )?,
        fetched_at: now_iso(),
    })
}

fn probe_antigravity_ls_usage() -> Option<UsageSnapshot> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .user_agent("Agent Halo")
        .danger_accept_invalid_certs(true)
        .build()
        .ok()?;

    for discovery in discover_antigravity_ls_processes() {
        let ports = discover_listening_ports(&discovery);
        for port in ports {
            for scheme in ["https", "http"] {
                if probe_antigravity_ls_port(&client, scheme, port, &discovery.csrf).is_none() {
                    continue;
                }
                if let Some(snapshot) =
                    fetch_antigravity_ls_snapshot(&client, scheme, port, &discovery.csrf)
                {
                    return Some(snapshot);
                }
            }
        }
    }

    None
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
}

fn discover_antigravity_ls_processes() -> Vec<AntigravityLsDiscovery> {
    let output = Command::new("ps")
        .args(["-ax", "-o", "pid=,command="])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    let Ok(text) = String::from_utf8(output.stdout) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let (pid, command) = trimmed.split_once(' ')?;
            let lower = command.to_lowercase();
            let is_antigravity_ls = lower.contains("language_server")
                && (lower.contains("antigravity") || lower.contains("antigravity-ide"));
            let is_agy_ls =
                lower.contains("/agy") || lower.starts_with("agy ") || lower.ends_with("/agy");
            if !is_antigravity_ls && !is_agy_ls {
                return None;
            }
            Some(AntigravityLsDiscovery {
                pid: pid.to_string(),
                csrf: extract_flag_value(command, "--csrf_token").unwrap_or_default(),
                extension_port: extract_flag_value(command, "--extension_server_port")
                    .and_then(|value| value.parse::<u16>().ok()),
            })
        })
        .collect()
}

fn extract_flag_value(command: &str, flag: &str) -> Option<String> {
    let parts = command.split_whitespace().collect::<Vec<_>>();
    for (index, part) in parts.iter().enumerate() {
        if *part == flag {
            return parts
                .get(index + 1)
                .map(|value| value.trim_matches('"').to_string());
        }
        if let Some(value) = part.strip_prefix(&format!("{flag}=")) {
            return Some(value.trim_matches('"').to_string());
        }
    }
    None
}

fn discover_listening_ports(discovery: &AntigravityLsDiscovery) -> Vec<u16> {
    let mut ports = Vec::new();
    if let Some(port) = discovery.extension_port {
        ports.push(port);
    }

    let output = Command::new("lsof")
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-a", "-p", &discovery.pid])
        .output();
    if let Ok(output) = output {
        if let Ok(text) = String::from_utf8(output.stdout) {
            for line in text.lines().skip(1) {
                for token in line.split_whitespace() {
                    if let Some(port_text) = token.rsplit(':').next() {
                        if let Ok(port) = port_text.parse::<u16>() {
                            if !ports.contains(&port) {
                                ports.push(port);
                            }
                        }
                    }
                }
            }
        }
    }

    ports
}

fn antigravity_ls_url(scheme: &str, port: u16, method: &str) -> String {
    format!("{scheme}://127.0.0.1:{port}/{AGY_LS_SERVICE}/{method}")
}

fn antigravity_ls_headers(
    request: reqwest::blocking::RequestBuilder,
    csrf: &str,
) -> reqwest::blocking::RequestBuilder {
    request
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-codeium-csrf-token", csrf)
}

fn probe_antigravity_ls_port(
    client: &reqwest::blocking::Client,
    scheme: &str,
    port: u16,
    csrf: &str,
) -> Option<()> {
    let response = antigravity_ls_headers(
        client.post(antigravity_ls_url(scheme, port, "GetUnleashData")),
        csrf,
    )
    .json(&serde_json::json!({
        "context": { "properties": { "devMode": "false", "extensionVersion": "unknown", "ide": "antigravity", "ideVersion": "unknown", "os": "macos" } }
    }))
    .send()
    .ok()?;
    if response.status().is_success() || response.status().is_client_error() {
        Some(())
    } else {
        None
    }
}

fn call_antigravity_ls(
    client: &reqwest::blocking::Client,
    scheme: &str,
    port: u16,
    csrf: &str,
    method: &str,
) -> Option<Value> {
    let response = antigravity_ls_headers(
        client.post(antigravity_ls_url(scheme, port, method)),
        csrf,
    )
    .json(&serde_json::json!({
        "metadata": { "ideName": "antigravity", "extensionName": "antigravity", "ideVersion": "unknown", "locale": "en" }
    }))
    .send()
    .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<Value>().ok()
}

fn fetch_antigravity_ls_snapshot(
    client: &reqwest::blocking::Client,
    scheme: &str,
    port: u16,
    csrf: &str,
) -> Option<UsageSnapshot> {
    if let Some(snapshot) = fetch_antigravity_quota_summary_snapshot(client, scheme, port, csrf) {
        return Some(snapshot);
    }

    let user_status = call_antigravity_ls(client, scheme, port, csrf, "GetUserStatus");
    let (configs, plan) = if let Some(data) = user_status {
        let plan = data
            .get("userStatus")
            .and_then(|status| status.get("userTier"))
            .and_then(|tier| tier.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                data.get("userStatus")
                    .and_then(|status| status.get("planStatus"))
                    .and_then(|plan_status| plan_status.get("planInfo"))
                    .and_then(|info| info.get("planName"))
                    .and_then(Value::as_str)
                    .map(format_plan_label)
            });
        let configs = data
            .get("userStatus")
            .and_then(|status| status.get("cascadeModelConfigData"))
            .and_then(|data| data.get("clientModelConfigs"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        (configs, plan)
    } else {
        let data = call_antigravity_ls(client, scheme, port, csrf, "GetCommandModelConfigs")?;
        let configs = data.get("clientModelConfigs")?.as_array()?.clone();
        (configs, None)
    };

    let lines = build_antigravity_config_lines(&configs);
    if lines.is_empty() {
        return None;
    }
    Some(UsageSnapshot {
        provider_id: UsageProvider::Agy,
        display_name: "Antigravity".to_string(),
        plan,
        lines,
        fetched_at: now_iso(),
    })
}

fn fetch_antigravity_quota_summary_snapshot(
    client: &reqwest::blocking::Client,
    scheme: &str,
    port: u16,
    csrf: &str,
) -> Option<UsageSnapshot> {
    let data = call_antigravity_ls(client, scheme, port, csrf, "RetrieveUserQuotaSummary")?;
    let response = data.get("response")?;
    let lines = build_antigravity_quota_summary_lines(response)?;
    let plan = call_antigravity_ls(client, scheme, port, csrf, "GetUserStatus")
        .and_then(|status| read_antigravity_user_status_plan(&status));

    Some(UsageSnapshot {
        provider_id: UsageProvider::Agy,
        display_name: "Antigravity".to_string(),
        plan,
        lines,
        fetched_at: now_iso(),
    })
}

fn read_antigravity_user_status_plan(data: &Value) -> Option<String> {
    data.get("userStatus")
        .and_then(|status| status.get("userTier"))
        .and_then(|tier| tier.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            data.get("userStatus")
                .and_then(|status| status.get("planStatus"))
                .and_then(|plan_status| plan_status.get("planInfo"))
                .and_then(|info| info.get("planName"))
                .and_then(Value::as_str)
                .map(format_plan_label)
        })
}

fn build_antigravity_quota_summary_lines(response: &Value) -> Option<Vec<UsageMetricLine>> {
    build_antigravity_quota_summaries_lines(std::slice::from_ref(response))
}

fn build_antigravity_quota_summaries_lines(responses: &[Value]) -> Option<Vec<UsageMetricLine>> {
    let group_lists = responses
        .iter()
        .filter_map(|response| {
            response
                .get("response")
                .unwrap_or(response)
                .get("groups")
                .and_then(Value::as_array)
        })
        .collect::<Vec<_>>();
    if group_lists.is_empty() {
        return None;
    }

    const BUCKETS: [(&str, &str, u64); 4] = [
        ("gemini-5h", "Gemini 5h", 5 * 60 * 60 * 1000),
        ("gemini-weekly", "Gemini Weekly", 7 * 24 * 60 * 60 * 1000),
        ("3p-5h", "Claude and GPT 5h", 5 * 60 * 60 * 1000),
        (
            "3p-weekly",
            "Claude and GPT Weekly",
            7 * 24 * 60 * 60 * 1000,
        ),
    ];
    let mut resolved = BTreeMap::new();

    for bucket in group_lists
        .into_iter()
        .flatten()
        .filter(|group| group.get("displayName").and_then(Value::as_str) != Some("Gemini 4 Argon"))
        .filter_map(|group| group.get("buckets").and_then(Value::as_array))
        .flatten()
    {
        let Some(id) = bucket.get("bucketId").and_then(Value::as_str) else {
            continue;
        };
        let Some((_, label, period_duration_ms)) = BUCKETS.iter().find(|(key, _, _)| *key == id)
        else {
            continue;
        };
        if resolved.contains_key(id) {
            continue;
        }
        let Some(remaining) =
            value_to_f64(bucket.get("remainingFraction")).filter(|value| value.is_finite())
        else {
            continue;
        };
        let reset_time = bucket
            .get("resetTime")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        resolved.insert(
            id,
            UsageMetricLine::Progress {
                label: (*label).to_string(),
                used: (1.0 - remaining.clamp(0.0, 1.0)) * 100.0,
                limit: 100.0,
                format: UsageProgressFormat::Percent,
                resets_at: reset_time,
                period_duration_ms: Some(*period_duration_ms),
            },
        );
    }

    Some(
        BUCKETS
            .iter()
            .filter_map(|(id, _, _)| resolved.remove(*id))
            .collect(),
    )
}

fn build_antigravity_config_lines(configs: &[Value]) -> Vec<UsageMetricLine> {
    let mut groups: BTreeMap<&'static str, (f64, Option<String>)> = BTreeMap::new();
    for config in configs {
        let Some(label) = config
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let model_id = config
            .get("modelOrAlias")
            .and_then(|model| model.get("model"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if is_antigravity_blacklisted_model(model_id) {
            continue;
        }
        let quota = config.get("quotaInfo");
        let remaining = value_to_f64(quota.and_then(|value| value.get("remainingFraction")))
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let reset_time = quota
            .and_then(|value| value.get("resetTime"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        add_antigravity_quota_group(
            &mut groups,
            antigravity_quota_group_label(label),
            remaining,
            reset_time,
        );
    }
    build_antigravity_group_lines(groups)
}

fn antigravity_quota_group_label(label: &str) -> &'static str {
    let lower = label.to_lowercase();
    if lower.contains("gemini") {
        "Gemini models"
    } else {
        "Claude and GPT models"
    }
}

fn add_antigravity_quota_group(
    groups: &mut BTreeMap<&'static str, (f64, Option<String>)>,
    label: &'static str,
    remaining: f64,
    reset_time: Option<String>,
) {
    match groups.get(label) {
        Some((current_remaining, _)) if *current_remaining <= remaining => {}
        _ => {
            groups.insert(label, (remaining, reset_time));
        }
    }
}

fn build_antigravity_group_lines(
    groups: BTreeMap<&'static str, (f64, Option<String>)>,
) -> Vec<UsageMetricLine> {
    ["Gemini models", "Claude and GPT models"]
        .into_iter()
        .filter_map(|label| {
            groups
                .get(label)
                .map(|(remaining, reset_time)| (label, *remaining, reset_time.clone()))
        })
        .map(|(label, remaining, reset_time)| UsageMetricLine::Progress {
            label: label.to_string(),
            used: ((1.0 - remaining) * 100.0).round().clamp(0.0, 100.0),
            limit: 100.0,
            format: UsageProgressFormat::Percent,
            resets_at: reset_time,
            period_duration_ms: Some(5 * 60 * 60 * 1000),
        })
        .collect()
}

fn is_antigravity_blacklisted_model(model_id: &str) -> bool {
    matches!(
        model_id,
        "MODEL_CHAT_20706"
            | "MODEL_CHAT_23310"
            | "MODEL_GOOGLE_GEMINI_2_5_FLASH"
            | "MODEL_GOOGLE_GEMINI_2_5_FLASH_THINKING"
            | "MODEL_GOOGLE_GEMINI_2_5_FLASH_LITE"
            | "MODEL_GOOGLE_GEMINI_2_5_PRO"
            | "MODEL_PLACEHOLDER_M19"
            | "MODEL_PLACEHOLDER_M9"
            | "MODEL_PLACEHOLDER_M12"
    )
}

fn read_percent_header(headers: &reqwest::header::HeaderMap, name: &str) -> Option<f64> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
}

fn format_codex_plan(plan: String) -> Option<String> {
    let trimmed = plan.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("prolite") {
        return Some("Pro 5x".to_string());
    }
    if trimmed.eq_ignore_ascii_case("pro") {
        return Some("Pro 20x".to_string());
    }

    Some(
        trimmed
            .split(['_', '-'])
            .filter(|part| !part.is_empty())
            .map(|part| {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn now_iso() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

fn unix_seconds_to_iso(seconds: i64) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp(seconds)
        .ok()
        .and_then(|time| {
            time.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
}

/// The provider whose usage card is being refreshed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UsageProvider {
    Codex,
    Agy,
    Claude,
    Cursor,
}

/// Reads a single provider's usage. The error is the provider's unavailable
/// message. A provider can also return a status metric with last good usage.
pub fn fetch_usage(provider: UsageProvider) -> Result<UsageSnapshot, String> {
    match provider {
        UsageProvider::Codex => codex_usage_blocking(),
        UsageProvider::Agy => agy_usage_blocking(),
        UsageProvider::Claude => claude_usage_blocking(),
        UsageProvider::Cursor => cursor_usage_blocking(),
    }
}

#[cfg(test)]
mod tests;
