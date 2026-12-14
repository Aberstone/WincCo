//! 官方智能体 Harness 实时订阅、账号、配额用量与可用模型遥测探测。
//!
//! - **`OpenAI` Codex**（`codex app-server --stdio`）：启动短命无窗口 RPC 会话，依次发送
//!   `initialize` → `initialized` → `account/read` → `account/rateLimits/read` → `model/list`，
//!   解析订阅方案、账号邮箱、5h / 周剩余配额、重置倒计时、Credits 余额与可用模型/推理强度列表；
//! - **Google Antigravity**（`agy`）：运行无窗口 `agy usage --json` 与 `agy models`，解析
//!   Gemini 与 Claude/GPT 剩余配额分桶、重置时间与可用模型清单。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use winc_config::Json;

use crate::agy::resolve_agy_launch;
use crate::codex::{probe_codex_version_cached, resolve_codex_binary};
use crate::rpc::{RpcConnection, RpcMode};
use crate::transport::{ManagedProcess, effective_env, run_command_capture_streams};
use crate::types::AgentKind;

/// Codex 短命 RPC 遥测查询的单次调用超时。
const CODEX_TELEMETRY_TIMEOUT: Duration = Duration::from_secs(8);

/// Agy CLI 遥测命令（`usage --json` / `models`）的单次超时。
const AGY_TELEMETRY_TIMEOUT: Duration = Duration::from_secs(10);

/// 单个配额时间窗口的实时剩余额度与重置倒计时。
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    /// 面向界面展示的简明窗口标签（如 `"5h 配额"`、`"周配额"`、`"Gemini · 5h"`）。
    pub label: String,
    /// 剩余配额百分比（`0.0..=100.0`）。
    pub remaining_percent: f32,
    /// 距离下次重置的可读倒计时（如 `"4h 51m 后重置"`、`"5d 15h 后重置"`）。
    pub reset_in: Option<String>,
    /// 下次重置的 Unix 秒时间戳（UTC），供界面按本地时区（如北京时间）格式化展示。
    pub reset_epoch_secs: Option<u64>,
}

/// 模型支持的服务加速档位选项（如 Codex 的 `priority` / `Fast`、`ultrafast` / `Ultrafast`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceTierOption {
    /// 传给 `thread/start` 与 `turn/start` `serviceTier` 字段的原生档位 ID（如 `"priority"`、`"fast"`）。
    pub id: String,
    /// 面向界面展示的档位名称（如 `"Fast"`、`"Ultrafast"`）。
    pub name: String,
    /// 可选的档位说明（如 `"2x speed, increased usage"`）。
    pub description: Option<String>,
}

/// 从官方 CLI 实时发现的一条可用模型及其支持的推理强度与服务加速档位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredModel {
    /// 传给后端的原始模型 ID（如 `"gpt-6.3-astra"`、`"gemini-4-neon"`）。
    pub id: String,
    /// 面向界面展示的模型名称（如 `"GPT-6.3-Astra"`、`"Gemini 4 Neon"`）。
    pub display_name: String,
    /// 是否为后端标记的默认推荐模型（Codex 解析 `isDefault`，Agy 首个发现模型为 `true`）。
    pub is_default: bool,
    /// 后端建议的默认推理强度（如 `"medium"`）。
    pub default_effort: Option<String>,
    /// 该模型支持的推理强度选项列表（如 `["low", "medium", "high", "xhigh"]`）。
    pub supported_efforts: Vec<String>,
    /// 该模型支持的服务加速档位列表（如 Codex 的 `Fast` / `Ultrafast`）。
    pub service_tiers: Vec<ServiceTierOption>,
    /// 后端声明的默认服务档位 ID（若有）。
    pub default_service_tier: Option<String>,
}

impl DiscoveredModel {
    /// 查找该模型支持的 `Fast` 加速档位（`name` 忽略大小写为 `"fast"`，或 `id` 为 `"priority"` / `"fast"`）。
    #[must_use]
    pub fn fast_tier(&self) -> Option<&ServiceTierOption> {
        self.service_tiers.iter().find(|tier| {
            tier.name.eq_ignore_ascii_case("fast")
                || tier.id.eq_ignore_ascii_case("priority")
                || tier.id.eq_ignore_ascii_case("fast")
        })
    }
}

/// 单个官方 Harness（Codex 或 Antigravity）的实时订阅、配额与模型快照。
#[derive(Debug, Clone, PartialEq)]
pub struct HarnessTelemetry {
    /// 对应的智能体后端类型。
    pub kind: AgentKind,
    /// 本机是否检测到可执行文件。
    pub installed: bool,
    /// 当前是否已检测到有效登录态。
    pub signed_in: bool,
    /// 探测到的 CLI 版本号文本（若有）。
    pub version: Option<String>,
    /// 订阅方案或认证方式标签（如 `"ChatGPT Pro"`、`"Google Antigravity"`）。
    pub plan_label: Option<String>,
    /// 账号邮箱（若有且为非敏感元数据）。
    pub account_email: Option<String>,
    /// Credits 余额或无限标识（如 `"62,500 Credits"`、`"Unlimited Credits"`）。
    pub credits_label: Option<String>,
    /// 实时配额窗口列表。
    pub quotas: Vec<QuotaWindow>,
    /// 实时发现的可用模型清单。
    pub models: Vec<DiscoveredModel>,
    /// 探测失败或未就绪时的诊断说明。
    pub error: Option<String>,
}

impl HarnessTelemetry {
    /// 构造默认尚未探测或出错时的空快照。
    #[must_use]
    pub fn unavailable(kind: AgentKind, installed: bool, error: impl Into<String>) -> Self {
        Self {
            kind,
            installed,
            signed_in: false,
            version: None,
            plan_label: None,
            account_email: None,
            credits_label: None,
            quotas: Vec::new(),
            models: Vec::new(),
            error: Some(error.into()),
        }
    }
}

/// 并行探测 `OpenAI Codex` 与 `Google Antigravity` 的实时订阅、配额与可用模型。
#[must_use]
pub fn query_all_telemetry(env: &[(String, String)]) -> (HarnessTelemetry, HarnessTelemetry) {
    let env_a = env.to_vec();
    let env_b = env.to_vec();
    let codex_handle = std::thread::Builder::new()
        .name("wincco-telemetry-codex".into())
        .spawn(move || query_codex_telemetry(None, &env_a));
    let agy_handle = std::thread::Builder::new()
        .name("wincco-telemetry-agy".into())
        .spawn(move || query_agy_telemetry(None, &env_b));

    let codex = codex_handle
        .ok()
        .and_then(|h| h.join().ok())
        .unwrap_or_else(|| HarnessTelemetry::unavailable(AgentKind::Codex, false, "探测线程异常"));
    let agy = agy_handle
        .ok()
        .and_then(|h| h.join().ok())
        .unwrap_or_else(|| HarnessTelemetry::unavailable(AgentKind::Agy, false, "探测线程异常"));
    (codex, agy)
}

/// 探测 `OpenAI Codex` 的实时账号、订阅方案、5h/周配额、Credits 与可用模型列表。
#[must_use]
pub fn query_codex_telemetry(
    program_override: Option<&Path>,
    env: &[(String, String)],
) -> HarnessTelemetry {
    query_codex_telemetry_inner(program_override, &[], env)
}

/// 按需刷新 `OpenAI Codex` 的实时账号与配额用量。
///
/// 当 `cached_models` 非空时直接复用已有模型列表，仅发送 `account/read` 与
/// `account/rateLimits/read`，省去 `model/list` 大包往返；当 `cached_models` 为空时仍会查询 `model/list`。
#[must_use]
pub fn query_codex_usage_only(
    program_override: Option<&Path>,
    cached_models: &[DiscoveredModel],
    env: &[(String, String)],
) -> HarnessTelemetry {
    query_codex_telemetry_inner(program_override, cached_models, env)
}

fn query_codex_telemetry_inner(
    program_override: Option<&Path>,
    cached_models: &[DiscoveredModel],
    env: &[(String, String)],
) -> HarnessTelemetry {
    let binary = match resolve_codex_binary(program_override, env) {
        Ok(path) => path,
        Err(err) => return HarnessTelemetry::unavailable(AgentKind::Codex, false, err.to_string()),
    };

    let version = probe_codex_version_cached(&binary, env)
        .ok()
        .map(|(_, line)| line)
        .filter(|s| !s.is_empty());

    let cwd = std::env::temp_dir();
    let args = vec!["app-server".to_owned(), "--stdio".to_owned()];
    let mut process = match ManagedProcess::spawn_agent(&binary, &args, &cwd, env) {
        Ok(p) => p,
        Err(err) => {
            let mut t = HarnessTelemetry::unavailable(
                AgentKind::Codex,
                true,
                format!("启动 codex app-server 失败：{err}"),
            );
            t.version = version;
            return t;
        }
    };

    let (Some(stdin), Some(stdout)) = (process.take_stdin(), process.take_stdout()) else {
        process.kill();
        let mut t =
            HarnessTelemetry::unavailable(AgentKind::Codex, true, "无法打开标准输入输出管道");
        t.version = version;
        return t;
    };
    if let Some(mut stderr) = process.take_stderr() {
        let _ = std::thread::Builder::new()
            .name("wincco-codex-telemetry-err".into())
            .spawn(move || {
                let mut sink = Vec::new();
                let _ = std::io::Read::read_to_end(&mut stderr, &mut sink);
            });
    }

    let (rpc, _notif_rx) = RpcConnection::start(
        RpcMode::Frameless,
        Box::new(stdin),
        Box::new(stdout),
        Arc::new(|_| Err((-32601, "unsupported during telemetry probe".into()))),
        None,
    );

    let mut client_info = BTreeMap::new();
    client_info.insert("name".into(), Json::String("winc".into()));
    client_info.insert("title".into(), Json::String("Winc".into()));
    client_info.insert("version".into(), Json::String("0.2.991".into()));
    let mut init_params = BTreeMap::new();
    init_params.insert("clientInfo".into(), Json::Object(client_info));

    if let Err(err) = rpc.request(
        "initialize",
        Some(Json::Object(init_params)),
        Some(CODEX_TELEMETRY_TIMEOUT),
    ) {
        rpc.close_write();
        process.kill();
        let mut t = HarnessTelemetry::unavailable(AgentKind::Codex, true, err.to_string());
        t.version = version;
        return t;
    }
    let _ = rpc.notify("initialized", Some(Json::Object(BTreeMap::new())));

    let now_secs = now_unix_secs();
    let mut signed_in = false;
    let mut plan_label = None;
    let mut account_email = None;
    let mut credits_label = None;
    let mut quotas = Vec::new();
    let mut models = cached_models.to_vec();
    let mut first_error = None;

    match rpc.request(
        "account/read",
        Some(Json::Object(BTreeMap::new())),
        Some(CODEX_TELEMETRY_TIMEOUT),
    ) {
        Ok(res) => {
            let (authed, plan, email) = parse_codex_account(&res);
            signed_in = authed;
            plan_label = plan;
            account_email = email;
        }
        Err(err) => {
            first_error = Some(err.to_string());
        }
    }

    if let Ok(res) = rpc.request(
        "account/rateLimits/read",
        Some(Json::Object(BTreeMap::new())),
        Some(CODEX_TELEMETRY_TIMEOUT),
    ) {
        let (parsed_quotas, credits) = parse_codex_rate_limits(&res, now_secs);
        quotas = parsed_quotas;
        credits_label = credits;
    }

    if models.is_empty()
        && let Ok(res) = rpc.request(
            "model/list",
            Some(Json::Object(BTreeMap::new())),
            Some(CODEX_TELEMETRY_TIMEOUT),
        )
    {
        models = parse_codex_models(&res);
    }

    rpc.close_write();
    process.kill_and_wait(Duration::from_secs(1));

    HarnessTelemetry {
        kind: AgentKind::Codex,
        installed: true,
        signed_in,
        version,
        plan_label,
        account_email,
        credits_label,
        quotas,
        models,
        error: first_error,
    }
}

/// 探测 `Google Antigravity`（`agy`）的实时用量分桶、登录态、版本与可用模型列表。
///
/// 内部并行执行 `agy usage --json` 与 `agy models`，并复用进程内二进制路径与版本缓存。
#[must_use]
pub fn query_agy_telemetry(
    program_override: Option<&Path>,
    env: &[(String, String)],
) -> HarnessTelemetry {
    query_agy_telemetry_inner(program_override, &[], env)
}

/// 按需刷新 `Google Antigravity`（`agy`）的实时用量分桶与登录态。
///
/// 当 `cached_models` 非空时仅运行 `agy usage --json` 单个命令并复用已有模型列表；
/// 当 `cached_models` 为空时并行运行 `agy usage --json` 与 `agy models`。
#[must_use]
pub fn query_agy_usage_only(
    program_override: Option<&Path>,
    cached_models: &[DiscoveredModel],
    env: &[(String, String)],
) -> HarnessTelemetry {
    query_agy_telemetry_inner(program_override, cached_models, env)
}

fn query_agy_telemetry_inner(
    program_override: Option<&Path>,
    cached_models: &[DiscoveredModel],
    env: &[(String, String)],
) -> HarnessTelemetry {
    let target = match resolve_agy_launch(program_override, env) {
        Ok(t) => t,
        Err(err) => return HarnessTelemetry::unavailable(AgentKind::Agy, false, err.to_string()),
    };

    let version = target.version.map(|v| format!("v{v}"));
    let mut signed_in = true;
    let mut quotas = Vec::new();
    let mut models = cached_models.to_vec();
    let mut first_error = None;
    let now_secs = now_unix_secs();

    if target.is_cli_server {
        let need_models = models.is_empty();
        let (usage_res, models_res) = if need_models {
            let usage_args = ["usage".to_owned(), "--json".to_owned()];
            let models_args = ["models".to_owned()];
            std::thread::scope(|scope| {
                let usage_handle = scope.spawn(|| {
                    run_command_capture_streams(
                        &target.program,
                        &usage_args,
                        None,
                        &target.env,
                        AGY_TELEMETRY_TIMEOUT,
                    )
                });
                let models_handle = scope.spawn(|| {
                    run_command_capture_streams(
                        &target.program,
                        &models_args,
                        None,
                        &target.env,
                        AGY_TELEMETRY_TIMEOUT,
                    )
                });
                let usage = usage_handle.join().unwrap_or_else(|_| {
                    Err(crate::types::AgentError::Closed(
                        "agy usage 采集线程异常".into(),
                    ))
                });
                let models_out = models_handle.join().unwrap_or_else(|_| {
                    Err(crate::types::AgentError::Closed(
                        "agy models 采集线程异常".into(),
                    ))
                });
                (usage, Some(models_out))
            })
        } else {
            let usage = run_command_capture_streams(
                &target.program,
                &["usage".to_owned(), "--json".to_owned()],
                None,
                &target.env,
                AGY_TELEMETRY_TIMEOUT,
            );
            (usage, None)
        };

        match usage_res {
            Ok((status, stdout, stderr)) => {
                let lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
                if lower.contains("please sign in") || lower.contains("not signed in") {
                    signed_in = false;
                }
                if let Some(json) = parse_json_payload(&stdout) {
                    quotas = parse_agy_usage(&json, now_secs);
                } else if !status.success() {
                    let msg = stderr.trim();
                    first_error = Some(if msg.is_empty() {
                        format!("agy usage 失败（{status}）")
                    } else {
                        msg.to_owned()
                    });
                }
            }
            Err(err) => first_error = Some(err.to_string()),
        }

        if let Some(models_res) = models_res {
            match models_res {
                Ok((status, stdout, stderr)) => {
                    let lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
                    if lower.contains("please sign in") || lower.contains("not signed in") {
                        signed_in = false;
                    }
                    models = parse_agy_models_tsv(&stdout);
                    if !status.success() && models.is_empty() && first_error.is_none() {
                        let msg = stderr.trim();
                        first_error = Some(if msg.is_empty() {
                            format!("agy models 失败（{status}）")
                        } else {
                            msg.to_owned()
                        });
                    }
                }
                Err(err) => {
                    if first_error.is_none() {
                        first_error = Some(err.to_string());
                    }
                }
            }
        }
    }

    let account_email = read_gemini_account_email(env);
    let plan_label = Some(match (&version, signed_in) {
        (Some(ver), true) => format!("Google Antigravity · {ver}"),
        (Some(ver), false) => format!("未登录 · {ver}"),
        (None, true) => "Google Antigravity".to_owned(),
        (None, false) => "未登录".to_owned(),
    });

    HarnessTelemetry {
        kind: AgentKind::Agy,
        installed: true,
        signed_in,
        version,
        plan_label,
        account_email,
        credits_label: None,
        quotas,
        models,
        error: first_error,
    }
}

/// 解析 `codex app-server` 的 `account/read` 响应体，返回 `(signed_in, plan_label, account_email)`。
#[must_use]
pub fn parse_codex_account(value: &Json) -> (bool, Option<String>, Option<String>) {
    let Some(account) = value.get("account") else {
        return (false, None, None);
    };
    if matches!(account, Json::Null) {
        return (false, None, None);
    }

    let acct_type = account.get("type").and_then(Json::as_str).unwrap_or("");
    let email = account
        .get("email")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let plan_type = account.get("planType").and_then(Json::as_str);

    let plan_label = match acct_type {
        "chatgpt" => Some(map_codex_plan_type(plan_type)),
        "apiKey" => Some("OpenAI API Key".to_owned()),
        "amazonBedrock" => Some("Amazon Bedrock".to_owned()),
        "gcp" => Some("Google Cloud".to_owned()),
        other if !other.is_empty() => Some(other.to_owned()),
        _ => plan_type.map(|p| map_codex_plan_type(Some(p))),
    };

    let signed_in = !acct_type.is_empty() || email.is_some() || plan_label.is_some();
    (signed_in, plan_label, email)
}

/// 将 Codex `planType` 映射为规范的官方展示名称。
#[must_use]
pub fn map_codex_plan_type(plan_type: Option<&str>) -> String {
    match plan_type.unwrap_or("").to_ascii_lowercase().as_str() {
        "pro" => "ChatGPT Pro".to_owned(),
        "plus" => "ChatGPT Plus".to_owned(),
        "team" => "ChatGPT Team".to_owned(),
        "enterprise" | "ent26" => "ChatGPT Enterprise".to_owned(),
        "business" => "ChatGPT Business".to_owned(),
        "free" => "ChatGPT Free".to_owned(),
        "edu" | "edu_plus" | "edu_pro" => "ChatGPT Edu".to_owned(),
        "" => "ChatGPT".to_owned(),
        other => format!("ChatGPT {other}"),
    }
}

/// 解析 `codex app-server` 的 `account/rateLimits/read` 响应体，返回 `(quotas, credits_label)`。
#[must_use]
pub fn parse_codex_rate_limits(value: &Json, now_secs: u64) -> (Vec<QuotaWindow>, Option<String>) {
    let Some(limits) = value.get("rateLimits") else {
        return (Vec::new(), None);
    };

    let mut quotas = Vec::new();
    // 优先展示较短窗口（如 5h）再展示较长窗口（如周配额），便于一眼判断短期余量与周总量。
    let mut raw_windows: Vec<(u64, QuotaWindow)> = Vec::new();
    for key in ["secondary", "primary"] {
        if let Some(bucket) = limits.get(key)
            && !matches!(bucket, Json::Null)
            && let Some(used) = bucket.get("usedPercent").and_then(json_as_f64)
        {
            let duration_mins = bucket.get("windowDurationMins").and_then(json_as_u64);
            let resets_at = bucket.get("resetsAt").and_then(json_as_u64);
            let remaining = (100.0 - used as f32).clamp(0.0, 100.0);
            let label = codex_window_label(duration_mins);
            let reset_in = resets_at.and_then(|ts| format_reset_countdown(ts, now_secs));
            raw_windows.push((
                duration_mins.unwrap_or(u64::MAX),
                QuotaWindow {
                    label,
                    remaining_percent: remaining,
                    reset_in,
                    reset_epoch_secs: resets_at,
                },
            ));
        }
    }
    raw_windows.sort_by_key(|(mins, _)| *mins);
    quotas.extend(raw_windows.into_iter().map(|(_, q)| q));

    let credits_label = limits.get("credits").and_then(|credits| {
        if credits.get("unlimited").and_then(Json::as_bool) == Some(true) {
            return Some("Unlimited Credits".to_owned());
        }
        if credits.get("hasCredits").and_then(Json::as_bool) == Some(true)
            && let Some(balance) = credits.get("balance").and_then(Json::as_str)
        {
            return Some(format_credits_balance(balance));
        }
        None
    });

    (quotas, credits_label)
}

/// 根据 Codex 的 `windowDurationMins` 推导简洁的窗口标签。
fn codex_window_label(mins: Option<u64>) -> String {
    match mins {
        Some(300) => "5h 配额".to_owned(),
        Some(10080) => "周配额".to_owned(),
        Some(m) if m > 0 && m.is_multiple_of(1440) => format!("{}d 配额", m / 1440),
        Some(m) if m > 0 && m.is_multiple_of(60) => format!("{}h 配额", m / 60),
        _ => "配额".to_owned(),
    }
}

/// 将 Codex Credits 字符串（如 `"62500.0000000000"`）格式化为千分位可读文本（如 `"62,500 Credits"`）。
#[must_use]
pub fn format_credits_balance(raw: &str) -> String {
    let trimmed = raw.trim();
    let int_part = trimmed.split('.').next().unwrap_or(trimmed);
    if let Ok(n) = int_part.parse::<u64>() {
        format!("{} Credits", format_with_commas(n))
    } else {
        format!("{trimmed} Credits")
    }
}

/// 为无符号整数插入千分位逗号。
fn format_with_commas(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// 解析 `codex app-server` 的 `model/list` 响应体，过滤 `hidden == true` 的模型，并将 `isDefault == true` 的模型置顶。
#[must_use]
pub fn parse_codex_models(value: &Json) -> Vec<DiscoveredModel> {
    let Some(Json::Array(items)) = value.get("data") else {
        return Vec::new();
    };
    let mut default_models = Vec::new();
    let mut other_models = Vec::new();
    for item in items {
        if item.get("hidden").and_then(Json::as_bool) == Some(true) {
            continue;
        }
        let Some(id) = item
            .get("id")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display_name = item
            .get("displayName")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let default_effort = item
            .get("defaultReasoningEffort")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut supported_efforts = Vec::new();
        if let Some(Json::Array(efforts)) = item.get("supportedReasoningEfforts") {
            for e in efforts {
                if let Some(level) = e
                    .get("reasoningEffort")
                    .and_then(Json::as_str)
                    .or_else(|| e.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && !supported_efforts.iter().any(|s| s == level)
                {
                    supported_efforts.push(level.to_owned());
                }
            }
        }
        let is_default = item.get("isDefault").and_then(Json::as_bool) == Some(true);
        let default_service_tier = item
            .get("defaultServiceTier")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let service_tiers = parse_codex_service_tiers(item);
        let model = DiscoveredModel {
            id: id.to_owned(),
            display_name,
            is_default,
            default_effort,
            supported_efforts,
            service_tiers,
            default_service_tier,
        };
        if is_default {
            default_models.push(model);
        } else {
            other_models.push(model);
        }
    }
    default_models.extend(other_models);
    default_models
}

/// 解析 Codex 模型条目中的 `serviceTiers`；若为空则从兼容旧版的 `additionalSpeedTiers` 回退生成。
fn parse_codex_service_tiers(item: &Json) -> Vec<ServiceTierOption> {
    let mut tiers: Vec<ServiceTierOption> = Vec::new();
    if let Some(Json::Array(entries)) = item.get("serviceTiers") {
        for entry in entries {
            let Some(id) = entry
                .get("id")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if tiers.iter().any(|t| t.id == id) {
                continue;
            }
            let name = entry
                .get("name")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| capitalize_tier_label(id), str::to_owned);
            let description = entry
                .get("description")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            tiers.push(ServiceTierOption {
                id: id.to_owned(),
                name,
                description,
            });
        }
    }

    if tiers.is_empty()
        && let Some(Json::Array(speed_tiers)) = item.get("additionalSpeedTiers")
    {
        for entry in speed_tiers {
            let Some(id) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if tiers.iter().any(|t| t.id == id) {
                continue;
            }
            tiers.push(ServiceTierOption {
                id: id.to_owned(),
                name: capitalize_tier_label(id),
                description: None,
            });
        }
    }

    tiers
}

/// 将旧版 `additionalSpeedTiers` 中的小写标识（如 `"fast"`、`"ultrafast"`）转为首字母大写的展示标签。
fn capitalize_tier_label(raw: &str) -> String {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(raw.len());
    out.push(first.to_ascii_uppercase());
    out.push_str(chars.as_str());
    out
}

/// 解析 `agy usage --json` 输出中的配额分组与剩余比例。
#[must_use]
pub fn parse_agy_usage(value: &Json, now_secs: u64) -> Vec<QuotaWindow> {
    let groups = value
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .or_else(|| value.get("groups"));
    let Some(Json::Array(groups)) = groups else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for group in groups {
        let group_name = group.get("name").and_then(Json::as_str).unwrap_or("");
        let prefix = agy_group_prefix(group_name);
        let Some(Json::Array(buckets)) = group.get("buckets") else {
            continue;
        };
        // 按 `5h` 在前、`weekly` 在后排序展示，视觉顺序与 Codex 保持一致。
        let mut group_items: Vec<(u8, QuotaWindow)> = Vec::new();
        for bucket in buckets {
            let Some(frac) = bucket.get("remaining_fraction").and_then(json_as_f64) else {
                continue;
            };
            let window = bucket.get("window").and_then(Json::as_str).unwrap_or("");
            let window_lower = window.to_ascii_lowercase();
            let (order, win_label) = match window_lower.as_str() {
                "5h" | "five_hour" => (0u8, "5h"),
                "weekly" | "week" => (1u8, "周"),
                other if !other.is_empty() => (2u8, other),
                _ => (3u8, "配额"),
            };
            let label = format!("{prefix} · {win_label}");
            let remaining_percent = (frac as f32 * 100.0).clamp(0.0, 100.0);
            let reset_epoch_secs = bucket
                .get("reset_time")
                .and_then(Json::as_str)
                .and_then(parse_iso8601_utc_to_epoch);
            let reset_in = reset_epoch_secs.and_then(|ts| format_reset_countdown(ts, now_secs));
            group_items.push((
                order,
                QuotaWindow {
                    label,
                    remaining_percent,
                    reset_in,
                    reset_epoch_secs,
                },
            ));
        }
        group_items.sort_by_key(|(order, _)| *order);
        out.extend(group_items.into_iter().map(|(_, q)| q));
    }
    out
}

/// 将 Agy 分组名缩略为紧凑前缀（如 `"Gemini Models"` → `"Gemini"`）。
fn agy_group_prefix(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.contains("gemini") {
        "Gemini".to_owned()
    } else if lower.contains("claude") || lower.contains("gpt") || lower.contains("3p") {
        "Claude/GPT".to_owned()
    } else if name.trim().is_empty() {
        "Agy".to_owned()
    } else {
        name.trim().to_owned()
    }
}

/// 解析 `agy models` 标准输出中的 `<model_id>\t<display_name>` 行列表，并按基础模型聚合强度变体。
///
/// - 例如 `gemini-4-carbon-{medium,high,low}` 合并为唯一条目 `id = "gemini-4-carbon"`、
///   `display_name = "Gemini 4 Carbon"`、`default_effort = Some("medium")`（首条出现）、
///   `supported_efforts = ["low", "medium", "high"]`（按自然强度顺序排列）；
/// - 无独立强度后缀的模型（如 `gemini-pro-orchestrator-neon\tOrchestrator (Neon)`）保持原样，
///   `default_effort = None` 且 `supported_efforts = []`。
#[must_use]
pub fn parse_agy_models_tsv(stdout: &str) -> Vec<DiscoveredModel> {
    let mut models: Vec<DiscoveredModel> = Vec::new();
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((id, display)) = line.split_once('\t') else {
            continue;
        };
        let id = id.trim();
        let display = display.trim();
        if id.is_empty() || id.contains(' ') {
            continue;
        }

        if let Some((base_id, level)) = crate::agy::split_model_variant(id) {
            let clean_display = if display.is_empty() {
                base_id.to_owned()
            } else {
                strip_effort_paren_suffix(display, level).to_owned()
            };
            if let Some(existing) = models.iter_mut().find(|m| m.id == base_id) {
                if !existing.supported_efforts.iter().any(|e| e == level) {
                    existing.supported_efforts.push(level.to_owned());
                }
            } else {
                let is_default = models.is_empty();
                models.push(DiscoveredModel {
                    id: base_id.to_owned(),
                    display_name: clean_display,
                    is_default,
                    default_effort: Some(level.to_owned()),
                    supported_efforts: vec![level.to_owned()],
                    service_tiers: Vec::new(),
                    default_service_tier: None,
                });
            }
        } else if !models.iter().any(|m| m.id == id) {
            let is_default = models.is_empty();
            models.push(DiscoveredModel {
                id: id.to_owned(),
                display_name: if display.is_empty() {
                    id.to_owned()
                } else {
                    display.to_owned()
                },
                is_default,
                default_effort: None,
                supported_efforts: Vec::new(),
                service_tiers: Vec::new(),
                default_service_tier: None,
            });
        }
    }

    for model in &mut models {
        sort_efforts_naturally(&mut model.supported_efforts);
    }
    models
}

/// 剥离展示名末尾与当前强度变体匹配的括号后缀（如 `"Gemini 4 Carbon (Medium)"` → `"Gemini 4 Carbon"`）。
fn strip_effort_paren_suffix<'a>(display: &'a str, level: &str) -> &'a str {
    let trimmed = display.trim();
    let Some(without_close) = trimmed.strip_suffix(')') else {
        return trimmed;
    };
    let Some((prefix, inner)) = without_close.rsplit_once(" (") else {
        return trimmed;
    };
    let inner_trimmed = inner.trim();
    let compact: String = inner_trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let matches_level = inner_trimmed.eq_ignore_ascii_case(level)
        || compact == level
        || inner_trimmed.eq_ignore_ascii_case("extra")
        || (level == "xhigh" && compact == "extrahigh");
    if matches_level && !prefix.trim().is_empty() {
        prefix.trim()
    } else {
        trimmed
    }
}

/// 按自然推理强度权重稳定排序；未知新词保持发现顺序排在末尾。
fn sort_efforts_naturally(efforts: &mut [String]) {
    efforts.sort_by_key(|level| {
        crate::agy::KNOWN_EFFORT_SUFFIXES
            .iter()
            .position(|known| known.eq_ignore_ascii_case(level))
            .unwrap_or(usize::MAX)
    });
}

/// 将目标 Unix 秒时间戳格式化为相对 `now_secs` 的简短中文倒计时（如 `"5d 15h 后重置"`）。
#[must_use]
pub fn format_reset_countdown(target_epoch_secs: u64, now_epoch_secs: u64) -> Option<String> {
    if target_epoch_secs <= now_epoch_secs {
        return Some("即将重置".to_owned());
    }
    let delta = target_epoch_secs - now_epoch_secs;
    let days = delta / 86_400;
    let hours = (delta % 86_400) / 3_600;
    let mins = (delta % 3_600) / 60;
    if days > 0 {
        Some(format!("{days}d {hours}h 后重置"))
    } else if hours > 0 {
        Some(format!("{hours}h {mins}m 后重置"))
    } else {
        Some(format!("{}m 后重置", mins.max(1)))
    }
}

/// 将目标 Unix 秒时间戳按指定 UTC 偏移量（如北京时间 `+8 * 3600`）格式化为本地重置时刻
/// （例如 `"今天 16:40"`、`"周五 09:00"` 或 `"12-14 12:18"`）。
#[must_use]
pub fn format_reset_clock(
    target_epoch_secs: u64,
    now_epoch_secs: u64,
    utc_offset_secs: i64,
    zh: bool,
) -> String {
    let target_local = target_epoch_secs as i64 + utc_offset_secs;
    let now_local = now_epoch_secs as i64 + utc_offset_secs;
    let target_day = target_local.div_euclid(86_400);
    let now_day = now_local.div_euclid(86_400);
    let sec_of_day = target_local.rem_euclid(86_400);
    let hour = sec_of_day / 3_600;
    let min = (sec_of_day % 3_600) / 60;
    let day_diff = target_day - now_day;

    if day_diff == 0 {
        if zh {
            format!("今天 {hour:02}:{min:02}")
        } else {
            format!("Today {hour:02}:{min:02}")
        }
    } else if (1..=6).contains(&day_diff) {
        // 1970-01-01 为星期四（下标 4，周日为 0）。
        let weekday = (target_day + 4).rem_euclid(7) as usize;
        let wd = if zh {
            ["周日", "周一", "周二", "周三", "周四", "周五", "周六"][weekday]
        } else {
            ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][weekday]
        };
        format!("{wd} {hour:02}:{min:02}")
    } else {
        let (_, month, day) = civil_from_days(target_day);
        format!("{month:02}-{day:02} {hour:02}:{min:02}")
    }
}

/// Howard Hinnant Unix 纪元天数转公历 `(year, month, day)`。
const fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// 解析 ISO-8601 UTC 时间戳（`YYYY-MM-DDTHH:MM:SSZ`，容忍小数秒）为 Unix 秒时间戳。
#[must_use]
pub fn parse_iso8601_utc_to_epoch(raw: &str) -> Option<u64> {
    let trimmed = raw.trim().strip_suffix('Z')?;
    let (date_part, time_part) = trimmed.split_once('T')?;
    let mut d = date_part.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let time_whole = time_part.split('.').next()?;
    let mut t = time_whole.split(':');
    let hour: u64 = t.next()?.parse().ok()?;
    let minute: u64 = t.next()?.parse().ok()?;
    let second: u64 = t.next()?.parse().ok()?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Howard Hinnant 公历日期转 Unix 纪元天数（1970-01-01 为 0）。
const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// 从可能附带前后日志行的标准输出中提取 JSON 对象并解析。
fn parse_json_payload(stdout: &str) -> Option<Json> {
    let trimmed = stdout.trim();
    if let Some(json) = Json::parse(trimmed) {
        return Some(json);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end > start {
        Json::parse(&trimmed[start..=end])
    } else {
        None
    }
}

/// 尽力从 `~/.gemini` 中的非敏感账号元数据文件读取邮箱（不读取任何令牌或密钥）。
fn read_gemini_account_email(env: &[(String, String)]) -> Option<String> {
    #[cfg(windows)]
    let home = effective_env(env, "USERPROFILE")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| effective_env(env, "HOME").filter(|s| !s.trim().is_empty()))
        .map(std::path::PathBuf::from)?;
    #[cfg(not(windows))]
    let home = effective_env(env, "HOME")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| effective_env(env, "USERPROFILE").filter(|s| !s.trim().is_empty()))
        .map(std::path::PathBuf::from)?;
    let gemini_dir = effective_env(env, "GEMINI_HOME")
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".gemini"));
    let accounts_path = gemini_dir.join("google_accounts.json");
    let raw = std::fs::read_to_string(accounts_path).ok()?;
    let json = Json::parse(&raw)?;
    json.get("active")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| s.contains('@'))
        .map(str::to_owned)
}

fn json_as_f64(value: &Json) -> Option<f64> {
    match value {
        Json::Number(n) if n.is_finite() => Some(*n),
        _ => None,
    }
}

fn json_as_u64(value: &Json) -> Option<u64> {
    match value {
        Json::Number(n) if n.is_finite() && *n >= 0.0 => Some(*n as u64),
        _ => None,
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_codex_account_rate_limits_and_models_payloads() {
        let account_json = Json::parse(
            r#"{
                "account": {
                    "type": "chatgpt",
                    "email": "user@example.com",
                    "planType": "pro",
                    "workspaceName": null
                },
                "requiresOpenaiAuth": true
            }"#,
        )
        .unwrap();
        let (signed_in, plan, email) = parse_codex_account(&account_json);
        assert!(signed_in);
        assert_eq!(plan.as_deref(), Some("ChatGPT Pro"));
        assert_eq!(email.as_deref(), Some("user@example.com"));

        let signed_out_json = Json::parse(r#"{"account": null}"#).unwrap();
        assert_eq!(parse_codex_account(&signed_out_json), (false, None, None));

        let now = 1_797_117_000u64;
        let limits_json = Json::parse(
            r#"{
                "ordinaryUsageAllowed": true,
                "rateLimits": {
                    "limitId": "codex",
                    "planType": "pro",
                    "primary": { "usedPercent": 1, "windowDurationMins": 10080, "resetsAt": 1797698775 },
                    "secondary": { "usedPercent": 5, "windowDurationMins": 300, "resetsAt": 1797135000 },
                    "credits": { "hasCredits": true, "unlimited": false, "balance": "62500.0000000000" }
                }
            }"#,
        )
        .unwrap();
        let (quotas, credits) = parse_codex_rate_limits(&limits_json, now);
        assert_eq!(quotas.len(), 2);
        assert_eq!(quotas[0].label, "5h 配额");
        assert!((quotas[0].remaining_percent - 95.0).abs() < 0.01);
        assert_eq!(quotas[0].reset_in.as_deref(), Some("5h 0m 后重置"));
        assert_eq!(quotas[1].label, "周配额");
        assert!((quotas[1].remaining_percent - 99.0).abs() < 0.01);
        assert!(quotas[1].reset_in.as_deref().unwrap().contains("后重置"));
        assert_eq!(credits.as_deref(), Some("62,500 Credits"));

        let models_json = Json::parse(
            r#"{
                "data": [
                    {
                        "id": "gpt-5.4",
                        "displayName": "GPT-5.4",
                        "hidden": false,
                        "isDefault": false,
                        "defaultReasoningEffort": "high",
                        "supportedReasoningEfforts": [
                            { "reasoningEffort": "low" },
                            { "reasoningEffort": "medium" },
                            { "reasoningEffort": "high" }
                        ]
                    },
                    {
                        "id": "gpt-6.3-astra",
                        "displayName": "GPT-6.3-Astra",
                        "hidden": false,
                        "isDefault": true,
                        "defaultReasoningEffort": "medium",
                        "supportedReasoningEfforts": [
                            { "reasoningEffort": "low" },
                            { "reasoningEffort": "medium" },
                            { "reasoningEffort": "high" },
                            { "reasoningEffort": "xhigh" },
                            { "reasoningEffort": "max" },
                            { "reasoningEffort": "ultra" },
                            { "reasoningEffort": "persistent" }
                        ]
                    },
                    {
                        "id": "hidden-internal",
                        "displayName": "Hidden",
                        "hidden": true
                    }
                ]
            }"#,
        )
        .unwrap();
        let models = parse_codex_models(&models_json);
        assert_eq!(models.len(), 2);
        // `isDefault: true` 模型排在最前，且完整保留全部原生推理强度原词。
        assert_eq!(models[0].id, "gpt-6.3-astra");
        assert_eq!(models[0].display_name, "GPT-6.3-Astra");
        assert_eq!(models[0].default_effort.as_deref(), Some("medium"));
        assert_eq!(
            models[0].supported_efforts,
            vec![
                "low",
                "medium",
                "high",
                "xhigh",
                "max",
                "ultra",
                "persistent"
            ]
        );
        assert_eq!(models[1].id, "gpt-5.4");
    }

    #[test]
    fn parses_real_agy_usage_json_and_models_tsv() {
        let usage_json = Json::parse(
            r#"{
                "status": "SUCCESS",
                "command": {
                    "name": "usage",
                    "data": {
                        "groups": [
                            {
                                "name": "Gemini Models",
                                "buckets": [
                                    {
                                        "id": "gemini-weekly",
                                        "name": "Weekly Limit Remaining",
                                        "window": "weekly",
                                        "remaining_fraction": 0.5839071869850159,
                                        "reset_time": "2026-12-14T04:18:40Z"
                                    },
                                    {
                                        "id": "gemini-5h",
                                        "name": "Five Hour Limit Remaining",
                                        "window": "5h",
                                        "remaining_fraction": 0.990821123123169,
                                        "reset_time": "2026-12-13T06:14:49Z"
                                    }
                                ]
                            },
                            {
                                "name": "Claude and GPT models",
                                "buckets": [
                                    { "id": "3p-weekly", "window": "weekly", "remaining_fraction": 1 },
                                    { "id": "3p-5h", "window": "5h", "remaining_fraction": 1 }
                                ]
                            }
                        ]
                    }
                }
            }"#,
        )
        .unwrap();
        let now = parse_iso8601_utc_to_epoch("2026-12-13T01:23:49Z").unwrap();
        let quotas = parse_agy_usage(&usage_json, now);
        assert_eq!(quotas.len(), 4);
        assert_eq!(quotas[0].label, "Gemini · 5h");
        assert!((quotas[0].remaining_percent - 99.082).abs() < 0.1);
        assert_eq!(quotas[0].reset_in.as_deref(), Some("4h 51m 后重置"));
        assert_eq!(quotas[1].label, "Gemini · 周");
        assert!((quotas[1].remaining_percent - 58.39).abs() < 0.1);
        assert_eq!(quotas[1].reset_in.as_deref(), Some("1d 2h 后重置"));
        assert_eq!(quotas[2].label, "Claude/GPT · 5h");
        assert!((quotas[2].remaining_percent - 100.0).abs() < 0.01);
        assert_eq!(quotas[3].label, "Claude/GPT · 周");

        let tsv = concat!(
            "gemini-4-neon-high\tGemini 4 Neon (High)\n",
            "gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)\n",
            "gemini-4-neon-medium\tGemini 4 Neon (Medium)\n",
            "gemini-4-neon-low\tGemini 4 Neon (Low)\n",
            "gemini-4-carbon-medium\tGemini 4 Carbon (Medium)\n",
            "gemini-4-carbon-high\tGemini 4 Carbon (High)\n",
            "gemini-4-carbon-low\tGemini 4 Carbon (Low)\n",
            "claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n",
            "claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n",
            "claude-opus-5-5-high\tClaude Opus 5.5 (High)\n",
            "gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n",
            "gpt-6.3-astra-ultra\tGPT-6.3-Astra (Ultra)\n",
            "gpt-6.3-astra-fast\tGPT-6.3-Astra (Fast)\n",
            "gpt-6.3-astra-max\tGPT-6.3-Astra (Max)\n",
            "gpt-6.3-astra-persistent\tGPT-6.3-Astra (Persistent)\n",
        );
        let models = parse_agy_models_tsv(tsv);
        assert_eq!(models.len(), 5);

        assert_eq!(models[0].id, "gemini-4-neon");
        assert!(models[0].is_default);
        assert_eq!(models[0].display_name, "Gemini 4 Neon");
        assert_eq!(models[0].default_effort.as_deref(), Some("high"));
        assert_eq!(
            models[0].supported_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );

        assert_eq!(models[1].id, "gemini-4-carbon");
        assert!(!models[1].is_default);
        assert_eq!(models[1].display_name, "Gemini 4 Carbon");
        assert_eq!(models[1].default_effort.as_deref(), Some("medium"));
        assert_eq!(models[1].supported_efforts, vec!["low", "medium", "high"]);

        assert_eq!(models[2].id, "claude-opus-5-5");
        assert_eq!(models[2].display_name, "Claude Opus 5.5");
        assert_eq!(models[2].default_effort.as_deref(), Some("low"));
        assert_eq!(models[2].supported_efforts, vec!["low", "medium", "high"]);

        assert_eq!(models[3].id, "gemini-pro-orchestrator-neon");
        assert_eq!(models[3].display_name, "Orchestrator (Neon)");
        assert_eq!(models[3].default_effort, None);
        assert!(models[3].supported_efforts.is_empty());

        assert_eq!(models[4].id, "gpt-6.3-astra");
        assert_eq!(models[4].display_name, "GPT-6.3-Astra");
        assert_eq!(models[4].default_effort.as_deref(), Some("ultra"));
        assert_eq!(
            models[4].supported_efforts,
            vec!["fast", "max", "ultra", "persistent"]
        );

        // 验证大小写不敏感变体拆分与非强度后缀保护。
        assert_eq!(
            crate::split_model_variant("gemini-4-neon-XHigh"),
            Some(("gemini-4-neon", "xhigh"))
        );
        assert_eq!(
            crate::split_model_variant("model-Ultra"),
            Some(("model", "ultra"))
        );
        assert_eq!(
            crate::split_model_variant("model-Persistent"),
            Some(("model", "persistent"))
        );
        assert_eq!(
            crate::split_model_variant("gemini-pro-orchestrator-neon"),
            None
        );
        assert_eq!(
            crate::split_model_variant("gemini-pro-orchestrator-argon"),
            None
        );
    }

    #[test]
    fn parses_codex_service_tiers_additional_speed_tiers_fallback_and_fast_tier() {
        let payload = Json::parse(
            r#"{
                "data": [
                    {
                        "id": "gpt-5.4-legacy",
                        "displayName": "GPT-5.4 Legacy",
                        "hidden": false,
                        "isDefault": false,
                        "serviceTiers": [],
                        "additionalSpeedTiers": ["fast", "ultrafast"]
                    },
                    {
                        "id": "gpt-6.2-sol",
                        "displayName": "GPT-6.2-Sol",
                        "hidden": false,
                        "isDefault": true,
                        "defaultServiceTier": "priority",
                        "serviceTiers": [
                            {
                                "id": "priority",
                                "name": "Fast",
                                "description": "2x speed, increased usage"
                            },
                            {
                                "id": "ultrafast",
                                "name": "Ultrafast",
                                "description": "Maximum throughput"
                            }
                        ]
                    },
                    {
                        "id": "gpt-standard",
                        "displayName": "GPT Standard",
                        "hidden": false,
                        "isDefault": false
                    }
                ]
            }"#,
        )
        .unwrap();

        let models = parse_codex_models(&payload);
        assert_eq!(models.len(), 3);

        // isDefault 模型置顶，完整解析 serviceTiers 与 defaultServiceTier。
        let sol = &models[0];
        assert_eq!(sol.id, "gpt-6.2-sol");
        assert!(sol.is_default);
        assert_eq!(sol.default_service_tier.as_deref(), Some("priority"));
        assert_eq!(sol.service_tiers.len(), 2);
        assert_eq!(sol.service_tiers[0].id, "priority");
        assert_eq!(sol.service_tiers[0].name, "Fast");
        assert_eq!(
            sol.service_tiers[0].description.as_deref(),
            Some("2x speed, increased usage")
        );
        assert_eq!(sol.service_tiers[1].id, "ultrafast");
        assert_eq!(sol.service_tiers[1].name, "Ultrafast");
        assert_eq!(sol.fast_tier().map(|t| t.id.as_str()), Some("priority"));

        // serviceTiers 为空时从 additionalSpeedTiers 回退生成。
        let legacy = &models[1];
        assert_eq!(legacy.id, "gpt-5.4-legacy");
        assert!(!legacy.is_default);
        assert_eq!(legacy.service_tiers.len(), 2);
        assert_eq!(
            legacy.service_tiers[0],
            ServiceTierOption {
                id: "fast".into(),
                name: "Fast".into(),
                description: None,
            }
        );
        assert_eq!(
            legacy.service_tiers[1],
            ServiceTierOption {
                id: "ultrafast".into(),
                name: "Ultrafast".into(),
                description: None,
            }
        );
        assert_eq!(legacy.fast_tier().map(|t| t.id.as_str()), Some("fast"));

        // 无加速档位时 fast_tier() 返回 None。
        let standard = &models[2];
        assert_eq!(standard.id, "gpt-standard");
        assert!(!standard.is_default);
        assert!(standard.service_tiers.is_empty());
        assert_eq!(standard.fast_tier(), None);
    }

    #[test]
    fn reads_gemini_account_email_from_home_and_gemini_home() {
        let base = std::env::temp_dir().join(format!(
            "wincco-telemetry-gemini-email-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let default_gemini = base.join("home").join(".gemini");
        let custom_gemini = base.join("custom-gemini");
        std::fs::create_dir_all(&default_gemini).unwrap();
        std::fs::create_dir_all(&custom_gemini).unwrap();
        std::fs::write(
            default_gemini.join("google_accounts.json"),
            r#"{"active": "home-user@example.com"}"#,
        )
        .unwrap();
        std::fs::write(
            custom_gemini.join("google_accounts.json"),
            r#"{"active": "custom-user@example.com"}"#,
        )
        .unwrap();

        let home_str = base.join("home").to_string_lossy().into_owned();
        let custom_str = custom_gemini.to_string_lossy().into_owned();

        let from_home = read_gemini_account_email(&[
            ("HOME".into(), home_str.clone()),
            ("USERPROFILE".into(), home_str.clone()),
            ("GEMINI_HOME".into(), String::new()),
        ]);
        assert_eq!(from_home.as_deref(), Some("home-user@example.com"));

        let from_custom = read_gemini_account_email(&[
            ("HOME".into(), home_str.clone()),
            ("USERPROFILE".into(), home_str),
            ("GEMINI_HOME".into(), custom_str),
        ]);
        assert_eq!(from_custom.as_deref(), Some("custom-user@example.com"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
