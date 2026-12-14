//! Agy ACP 与自定义 ACP 后端驱动。
//!
//! 参照 `OrchestratorInc/agent-orchestrator` 的 `agyacp` 与 `chatdriver/acp` 生产设计实现：
//! - 二进制解析顺序：`program_override`（不存在直接报错，绝不静默回退）→ `agy.exe`/`agy`
//!   （`PATH` 或平台常见安装路径，如 Windows 的 `%LOCALAPPDATA%\agy\bin\agy.exe`、macOS / Unix 的
//!   `$HOME/.local/bin/agy`、`$HOME/.antigravity/bin/agy`、`/Applications/Antigravity.app/...`、
//!   `/opt/homebrew/bin/agy`、`/usr/local/bin/agy`）：当 `agy --version >= 1.5.4` 时直接启动
//!   `agy acp --app-data-dir antigravity-acp`（若设置了 `GEMINI_HOME`，追加 `--gemini-dir`）；
//!   更旧版本或无 `agy` 时回退到同目录、`PATH` 或平台常见安装目录下的 `agy_acp_server`，并自动设置
//!   `ANTIGRAVITY_HARNESS_PATH`（若真实二进制同目录存在 `localharness_external`）。
//! - 始终设置 `AGY_ACP_DISABLE_WORKSPACE_TRUST=1`（除非调用方显式覆写），避免自动化会话卡在工作区信任提示。
//! - 绝不对 `agy acp` 调用 ACP `authenticate`（复用了本机 CLI 登录态，调用会触发浏览器登录流）。
//! - `session/set_mode`：在 `agy acp` 上使用 `"accept-edits"`，在独立 `agy_acp_server` 上使用 `"yolo"`。
//! - 模型变体拆分：自动识别 `^(.+)-(minimal|low|medium|high|xhigh)$`，并通过 `session/set_config_option`
//!   尽力应用基础模型与 `thinking_level`/`thought_level`（不支持时安静保持默认值）。
//! - 常驻指令前置：首次 `session/prompt` 以纯文本 `ContentBlock` 前置 `system_prompt`（绝不用资源 URI）。
//! - 权限策略：`session/request_permission` 校验路径不越出 `cwd`，仅选择 `allow_once`（绝不选 `allow_always`），
//!   越界路径一律选择 `reject_once`。
//! - 实时引导：`agy acp >= 1.5.4` 在 [`SteerMode::Auto`] 下通过并发 `session/prompt` 原生引导，
//!   在交接期间保持回合活跃直至全部在途提示返回；若被拒绝或在独立服务器上则自动排队等待下一回合。
//! - 客户端受限处理器：`fs/read_text_file`、`fs/write_text_file` 与 `terminal/*` 严格限制在 `cwd` 内。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use winc_config::Json;

use crate::rpc::{RpcConnection, RpcMode, RpcServerRequest, ServerRequestResult};
use crate::transport::{
    BinaryFingerprint, ManagedProcess, SemVer, StderrTail, effective_env, find_in_path,
    is_executable_file, merge_env_with_default, resolve_confined_path, run_command_with_timeout,
    validate_program_override,
};
use crate::types::{
    AgentError, AgentEvent, AgentKind, PlanEntry, PlanEntryStatus, ReadinessReport, SessionConfig,
    SteerMode, ToolLocation, ToolStatus,
};
use crate::{AgentDriver, AgentSession, EventBus, SessionBackend};

/// `agy acp` 内置服务器要求的最低 CLI 版本（1.5.4 起支持并发 steer 且修复二次审批挂起）。
pub const MINIMUM_AGY_CLI_ACP_VERSION: SemVer = SemVer::new(1, 5, 4);

/// 禁用工作区信任交互弹窗的环境变量名。
pub const DISABLE_WORKSPACE_TRUST_ENV: &str = "AGY_ACP_DISABLE_WORKSPACE_TRUST";

/// 独立 `agy_acp_server` 查找外部 harness 辅助程序的环境变量名。
pub const ANTIGRAVITY_HARNESS_PATH_ENV: &str = "ANTIGRAVITY_HARNESS_PATH";

/// Agy CLI 与 ACP 服务器共享的会话存储目录名。
const ACP_STORAGE_DIR: &str = "antigravity-acp";

/// ACP 协议版本号。
const ACP_PROTOCOL_VERSION: i64 = 1;

/// 握手与控制请求默认超时。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// `agy --version` 超时。
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// `agy models` 登录态预检超时。
const SIGN_IN_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// 终端默认输出缓冲上限（256 KiB）。
const DEFAULT_TERMINAL_OUTPUT_LIMIT: usize = 256 << 10;

const CLIENT_NAME: &str = "winc";
const CLIENT_TITLE: &str = "Winc";
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Agy ACP 驱动，实现统一的 [`AgentDriver`] 契约。
#[derive(Debug, Default, Clone, Copy)]
pub struct AgyDriver;

impl AgentDriver for AgyDriver {
    fn kind(&self) -> AgentKind {
        AgentKind::Agy
    }

    fn probe(
        &self,
        program_override: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<ReadinessReport, AgentError> {
        probe_agy(program_override, env)
    }

    fn start(&self, config: SessionConfig) -> Result<AgentSession, AgentError> {
        start_acp_session(config)
    }
}

/// 已知客户端推理强度 / 速度后缀的标准自然顺序（小写规范原词）。
pub(crate) const KNOWN_EFFORT_SUFFIXES: [&str; 11] = [
    "minimal",
    "ultrafast",
    "fast",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
    "thinking",
];

/// 拆分模型变体名称（如 `"gemini-4-carbon-medium"` → `Some(("gemini-4-carbon", "medium"))`）。
///
/// 大小写不敏感匹配结尾为已知推理强度/速度后缀（`-minimal`、`-ultrafast`、`-fast`、`-low`、
/// `-medium`、`-high`、`-xhigh`、`-max`、`-ultra`、`-persistent`、`-thinking`）且前缀非空的模型名，
/// 返回 `(base_id, lowercase_canonical_effort)`；不会误切 `-neon` / `-argon` / `-carbon` 等基础模型后缀。
#[must_use]
pub fn split_model_variant(model: &str) -> Option<(&str, &str)> {
    let trimmed = model.trim();
    let (base, tail) = trimmed.rsplit_once('-')?;
    if base.is_empty() {
        return None;
    }
    for level in KNOWN_EFFORT_SUFFIXES {
        if tail.eq_ignore_ascii_case(level) {
            return Some((base, level));
        }
    }
    None
}

/// 解析到的 Agy 启动目标（内置 `agy acp` 或独立 `agy_acp_server`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyLaunchTarget {
    /// 可执行文件路径。
    pub program: PathBuf,
    /// 启动参数。
    pub args: Vec<String>,
    /// 需注入的额外环境变量（如 `AGY_ACP_DISABLE_WORKSPACE_TRUST=1`、`ANTIGRAVITY_HARNESS_PATH`）。
    pub env: Vec<(String, String)>,
    /// 是否是 `agy acp`（>= 1.5.4）内置服务器。
    pub is_cli_server: bool,
    /// 探测到的版本号（若有）。
    pub version: Option<SemVer>,
}

/// 解析 Agy ACP 启动目标（遵循 `agyacp/resolve.go` 与 `agyacp/driver.go` 规则）。
///
/// # Errors
///
/// 当显式 `program_override` 不存在，或本机既无可用 `agy` 也无 `agy_acp_server` 时返回
/// [`AgentError::BinaryNotFound`]。
pub fn resolve_agy_launch(
    program_override: Option<&Path>,
    env: &[(String, String)],
) -> Result<AgyLaunchTarget, AgentError> {
    let mut launch_env = merge_env_with_default(env, DISABLE_WORKSPACE_TRUST_ENV, "1");

    if let Some(override_path) = program_override {
        let binary = validate_program_override(override_path)?;
        let file_name = binary
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let looks_like_standalone = file_name.contains("agy_acp_server");
        if !looks_like_standalone
            && let Some(ver) = probe_agy_version(&binary, &launch_env)
            && ver >= MINIMUM_AGY_CLI_ACP_VERSION
        {
            let args = cli_launch_args(&launch_env);
            return Ok(AgyLaunchTarget {
                program: binary,
                args,
                env: launch_env,
                is_cli_server: true,
                version: Some(ver),
            });
        }
        maybe_inject_harness_path(&binary, &mut launch_env);
        return Ok(AgyLaunchTarget {
            program: binary,
            args: standalone_launch_args(),
            env: launch_env,
            is_cli_server: false,
            version: None,
        });
    }

    let cli_binary = find_agy_cli(&launch_env);
    if let Some(ref cli) = cli_binary
        && let Some(ver) = probe_agy_version(cli, &launch_env)
        && ver >= MINIMUM_AGY_CLI_ACP_VERSION
    {
        let args = cli_launch_args(&launch_env);
        return Ok(AgyLaunchTarget {
            program: cli.clone(),
            args,
            env: launch_env,
            is_cli_server: true,
            version: Some(ver),
        });
    }

    // 回退查找独立 `agy_acp_server`：先找 `agy` 同目录，再查 `PATH`。
    if let Some(ref cli) = cli_binary
        && let Some(sibling) = find_sibling_acp_server(cli)
    {
        maybe_inject_harness_path(&sibling, &mut launch_env);
        return Ok(AgyLaunchTarget {
            program: sibling,
            args: standalone_launch_args(),
            env: launch_env,
            is_cli_server: false,
            version: None,
        });
    }

    #[cfg(windows)]
    let server_names = ["agy_acp_server.exe", "agy_acp_server"];
    #[cfg(not(windows))]
    let server_names = ["agy_acp_server", "agy_acp_server.par"];

    #[cfg(not(windows))]
    let server = find_in_path(&server_names, &launch_env)
        .or_else(|| find_unix_agy_binary_fallback(&server_names, &launch_env));
    #[cfg(windows)]
    let server = find_in_path(&server_names, &launch_env);
    if let Some(server) = server {
        maybe_inject_harness_path(&server, &mut launch_env);
        return Ok(AgyLaunchTarget {
            program: server,
            args: standalone_launch_args(),
            env: launch_env,
            is_cli_server: false,
            version: None,
        });
    }

    Err(AgentError::BinaryNotFound(format!(
        "未找到可用的 agy (>= {MINIMUM_AGY_CLI_ACP_VERSION}) 或 agy_acp_server 可执行文件"
    )))
}

/// 探测本机 Agy 安装状态，并在使用 `agy` CLI 时执行只读的 `agy models` 登录态预检。
///
/// 与 `reviewer/agy/agy.go` 保持一致：仅当 `agy models` 输出包含 `"please sign in"`（不区分大小写）时
/// 判定为未登录（返回 [`AgentError::AuthRequired`]）；其他异常或非零退出均视为未定论而放行。
///
/// # Errors
///
/// 当未找到可执行文件返回 [`AgentError::BinaryNotFound`]；明确未登录时返回 [`AgentError::AuthRequired`]。
pub fn probe_agy(
    program_override: Option<&Path>,
    env: &[(String, String)],
) -> Result<ReadinessReport, AgentError> {
    let target = resolve_agy_launch(program_override, env)?;
    let signed_in = if target.is_cli_server {
        probe_agy_signed_in(&target.program, &target.env)?
    } else {
        None
    };

    let detail = if target.is_cli_server {
        format!(
            "agy acp ({}) 已就绪",
            target
                .version
                .map_or_else(|| "unknown".into(), |v| v.to_string())
        )
    } else {
        "独立 agy_acp_server 已就绪".into()
    };

    Ok(ReadinessReport {
        kind: AgentKind::Agy,
        binary: target.program,
        version: target.version.map(|v| v.to_string()),
        signed_in,
        detail,
    })
}

/// 通过 `agy models` 探测登录态；仅包含 `"please sign in"` 时判为未登录。
///
/// # Errors
///
/// 明确检测到未登录提示时返回 [`AgentError::AuthRequired`]。
pub fn probe_agy_signed_in(
    agy_binary: &Path,
    env: &[(String, String)],
) -> Result<Option<bool>, AgentError> {
    let args = vec!["models".to_owned()];
    match run_command_with_timeout(agy_binary, &args, None, env, SIGN_IN_PROBE_TIMEOUT) {
        Ok((status, output)) => {
            if output.to_ascii_lowercase().contains("please sign in") {
                return Err(AgentError::AuthRequired(
                    "Agy 尚未登录，请先在终端运行 `agy` 完成登录".into(),
                ));
            }
            if status.success() && !output.trim().is_empty() {
                Ok(Some(true))
            } else {
                Ok(None)
            }
        }
        Err(_) => Ok(None),
    }
}

/// 默认 `agy` 可执行路径缓存键，覆盖 Windows 与 Linux / macOS 的搜索环境变量。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AgyBinaryKey {
    path: String,
    #[cfg(windows)]
    local_app_data: String,
    #[cfg(not(windows))]
    home: String,
    #[cfg(not(windows))]
    xdg_data_home: String,
}

impl AgyBinaryKey {
    fn from_env(env: &[(String, String)]) -> Self {
        Self {
            path: effective_env(env, "PATH").unwrap_or_default(),
            #[cfg(windows)]
            local_app_data: effective_env(env, "LOCALAPPDATA").unwrap_or_default(),
            #[cfg(not(windows))]
            home: effective_env(env, "HOME").unwrap_or_default(),
            #[cfg(not(windows))]
            xdg_data_home: effective_env(env, "XDG_DATA_HOME").unwrap_or_default(),
        }
    }
}

/// 默认 `agy` 可执行路径缓存，按当前搜索环境变量索引，命中前校验文件仍可执行。
fn agy_cli_cache() -> &'static Mutex<HashMap<AgyBinaryKey, PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<AgyBinaryKey, PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `agy --version` 探测缓存，键为文件指纹，文件更新后自动失效。
fn agy_version_cache() -> &'static Mutex<HashMap<BinaryFingerprint, SemVer>> {
    static CACHE: OnceLock<Mutex<HashMap<BinaryFingerprint, SemVer>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn find_agy_cli(env: &[(String, String)]) -> Option<PathBuf> {
    let cache_key = AgyBinaryKey::from_env(env);
    if let Ok(guard) = agy_cli_cache().lock()
        && let Some(cached) = guard.get(&cache_key)
        && is_executable_file(cached)
    {
        return Some(cached.clone());
    }

    #[cfg(windows)]
    let names = ["agy.exe", "agy.cmd", "agy"];
    #[cfg(not(windows))]
    let names = ["agy"];

    let mut resolved = find_in_path(&names, env);

    #[cfg(windows)]
    if resolved.is_none()
        && let Some(local_app_data) = effective_env(env, "LOCALAPPDATA")
    {
        let candidate = PathBuf::from(local_app_data)
            .join("agy")
            .join("bin")
            .join("agy.exe");
        if is_executable_file(&candidate) {
            resolved = Some(candidate);
        }
    }

    #[cfg(not(windows))]
    if resolved.is_none() {
        resolved = find_unix_agy_binary_fallback(&names, env);
    }

    if let Some(ref found) = resolved
        && let Ok(mut guard) = agy_cli_cache().lock()
    {
        guard.insert(cache_key, found.clone());
    }

    resolved
}

/// 在 Linux / macOS 的常见安装位置与 XDG 目录中回退查找 `agy` 或 `agy_acp_server` 可执行文件。
#[cfg(not(windows))]
fn find_unix_agy_binary_fallback(names: &[&str], env: &[(String, String)]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let home = effective_env(env, "HOME")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    if let Some(ref home_dir) = home {
        dirs.push(home_dir.join(".local/bin"));
        dirs.push(home_dir.join(".antigravity/bin"));
    }
    if let Some(xdg_data_home) =
        effective_env(env, "XDG_DATA_HOME").filter(|s| !s.trim().is_empty())
    {
        dirs.push(PathBuf::from(xdg_data_home).join("antigravity/bin"));
    }
    if let Some(ref home_dir) = home {
        dirs.push(home_dir.join(".local/share/antigravity/bin"));
        dirs.push(home_dir.join("Applications/Antigravity.app/Contents/Resources/app/bin"));
    }
    dirs.push(PathBuf::from(
        "/Applications/Antigravity.app/Contents/Resources/app/bin",
    ));
    dirs.push(PathBuf::from("/opt/antigravity/bin"));
    dirs.push(PathBuf::from("/opt/Antigravity/resources/app/bin"));
    dirs.push(PathBuf::from("/usr/share/antigravity/resources/app/bin"));
    dirs.push(PathBuf::from("/usr/lib/antigravity/bin"));
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/usr/bin"));
    dirs.push(PathBuf::from("/snap/bin"));

    for dir in dirs {
        for name in names {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_sibling_acp_server(cli_binary: &Path) -> Option<PathBuf> {
    let dir = cli_binary.parent()?;
    #[cfg(windows)]
    let names = ["agy_acp_server.exe", "agy_acp_server"];
    #[cfg(not(windows))]
    let names = ["agy_acp_server", "agy_acp_server.par"];

    for name in names {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn maybe_inject_harness_path(server_binary: &Path, env: &mut Vec<(String, String)>) {
    if effective_env(env, ANTIGRAVITY_HARNESS_PATH_ENV).is_some_and(|v| !v.trim().is_empty()) {
        return;
    }
    let real_path = winc_config::files::canonicalize(server_binary)
        .unwrap_or_else(|_| server_binary.to_path_buf());
    let Some(dir) = real_path.parent() else {
        return;
    };
    #[cfg(windows)]
    let harness_name = "localharness_external.exe";
    #[cfg(not(windows))]
    let harness_name = "localharness_external";

    let candidate = dir.join(harness_name);
    if is_executable_file(&candidate) {
        let clean = crate::transport::strip_verbatim_prefix(&candidate);
        env.push((
            ANTIGRAVITY_HARNESS_PATH_ENV.to_owned(),
            clean.to_string_lossy().into_owned(),
        ));
    }
}

fn probe_agy_version(binary: &Path, env: &[(String, String)]) -> Option<SemVer> {
    let fingerprint = BinaryFingerprint::for_path(binary);
    if let Some(ref fp) = fingerprint
        && let Ok(guard) = agy_version_cache().lock()
        && let Some(cached) = guard.get(fp)
    {
        return Some(*cached);
    }

    let args = vec!["--version".to_owned()];
    let (status, output) =
        run_command_with_timeout(binary, &args, None, env, VERSION_PROBE_TIMEOUT).ok()?;
    if !status.success() {
        return None;
    }
    let parsed = SemVer::parse_from_output(&output)?;
    if let Some(fp) = fingerprint
        && let Ok(mut guard) = agy_version_cache().lock()
    {
        guard.insert(fp, parsed);
    }
    Some(parsed)
}

/// 构造 `agy acp` 启动参数；当设置了 `GEMINI_HOME` 时显式透传 `--gemini-dir`。
pub(crate) fn cli_launch_args(env: &[(String, String)]) -> Vec<String> {
    let mut args = vec![
        "acp".to_owned(),
        "--app-data-dir".to_owned(),
        ACP_STORAGE_DIR.to_owned(),
    ];
    if let Some(gemini_home) = effective_env(env, "GEMINI_HOME") {
        let trimmed = gemini_home.trim();
        if !trimmed.is_empty() {
            args.push("--gemini-dir".to_owned());
            args.push(trimmed.to_owned());
        }
    }
    args
}

fn standalone_launch_args() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        vec!["--uid=".to_owned()]
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// 探测自定义 ACP 后端可执行文件是否就绪。
pub(crate) fn probe_custom_acp(
    kind: &AgentKind,
    program: &Path,
    program_override: Option<&Path>,
    env: &[(String, String)],
) -> Result<ReadinessReport, AgentError> {
    let binary = resolve_custom_acp_binary(program, program_override, env)?;
    Ok(ReadinessReport {
        kind: kind.clone(),
        binary,
        version: None,
        signed_in: None,
        detail: format!("自定义 ACP 服务器 {} 已就绪", kind.label()),
    })
}

fn resolve_custom_acp_binary(
    program: &Path,
    program_override: Option<&Path>,
    env: &[(String, String)],
) -> Result<PathBuf, AgentError> {
    if let Some(override_path) = program_override {
        return validate_program_override(override_path);
    }
    if program.is_absolute() || program.components().count() > 1 {
        return validate_program_override(program);
    }
    let name = program.to_string_lossy();
    #[cfg(windows)]
    {
        let exe_name = if name.ends_with(".exe") || name.ends_with(".cmd") || name.ends_with(".bat")
        {
            vec![name.into_owned()]
        } else {
            vec![
                format!("{name}.exe"),
                format!("{name}.cmd"),
                name.into_owned(),
            ]
        };
        let refs: Vec<&str> = exe_name.iter().map(String::as_str).collect();
        if let Some(found) = find_in_path(&refs, env) {
            return Ok(found);
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(found) = find_in_path(&[name.as_ref()], env) {
            return Ok(found);
        }
    }
    Err(AgentError::BinaryNotFound(format!(
        "未在 PATH 中找到自定义 ACP 可执行文件 {:?}",
        program
    )))
}

/// 启动并初始化 Agy ACP 或自定义 ACP 会话。
pub(crate) fn start_acp_session(config: SessionConfig) -> Result<AgentSession, AgentError> {
    config.validate()?;

    let (program, mut args, env, is_cli_server) = match &config.kind {
        AgentKind::Agy => {
            let target = resolve_agy_launch(config.program_override.as_deref(), &config.env)?;
            (
                target.program,
                target.args,
                target.env,
                target.is_cli_server,
            )
        }
        AgentKind::CustomAcp {
            program,
            args: base_args,
            ..
        } => {
            let binary = resolve_custom_acp_binary(
                program,
                config.program_override.as_deref(),
                &config.env,
            )?;
            let env = merge_env_with_default(&config.env, DISABLE_WORKSPACE_TRUST_ENV, "1");
            (binary, base_args.clone(), env, false)
        }
        AgentKind::Codex => {
            return Err(AgentError::InvalidConfig(
                "Agy ACP 驱动不能用于 Codex 后端".into(),
            ));
        }
    };
    args.extend(config.extra_args.iter().cloned());

    let mut process = ManagedProcess::spawn_agent(&program, &args, &config.cwd, &env)?;
    let stdin = process
        .take_stdin()
        .ok_or_else(|| AgentError::Protocol("无法获取 ACP 服务器标准输入管道".into()))?;
    let stdout = process
        .take_stdout()
        .ok_or_else(|| AgentError::Protocol("无法获取 ACP 服务器标准输出管道".into()))?;
    let stderr = process
        .take_stderr()
        .ok_or_else(|| AgentError::Protocol("无法获取 ACP 服务器标准错误管道".into()))?;

    let stderr_tail = StderrTail::spawn_drain(stderr);
    let process = Arc::new(Mutex::new(process));
    let (bus, rx) = EventBus::new(config.on_wake.clone(), config.on_file_written.clone());
    let terminals = Arc::new(TerminalManager::new(config.cwd.clone()));
    let exited_emitted = Arc::new(AtomicBool::new(false));

    let req_cwd = config.cwd.clone();
    let req_bus = Arc::clone(&bus);
    let req_terminals = Arc::clone(&terminals);
    let on_server_request = Arc::new(move |req: RpcServerRequest| {
        handle_acp_server_request(&req_cwd, &req_bus, &req_terminals, req)
    });

    let eof_process = Arc::clone(&process);
    let eof_bus = Arc::clone(&bus);
    let eof_stderr = stderr_tail.clone();
    let eof_flag = Arc::clone(&exited_emitted);
    let on_eof = Arc::new(move |read_err: Option<String>| {
        if eof_flag.swap(true, Ordering::AcqRel) {
            return;
        }
        let (success, status) = wait_exit_briefly(&eof_process, read_err);
        eof_bus.emit(AgentEvent::Exited {
            success,
            status,
            stderr_tail: eof_stderr.snapshot(),
        });
        eof_bus.close();
    });

    let (rpc, notif_rx) = RpcConnection::start(
        RpcMode::JsonRpc2,
        Box::new(stdin),
        Box::new(stdout),
        on_server_request,
        Some(on_eof),
    );

    let handshake = match acp_initialize_and_new_session(&rpc, &config, is_cli_server) {
        Ok(res) => res,
        Err(err) => {
            rpc.close_write();
            terminals.kill_all();
            if let Ok(mut proc) = process.lock() {
                proc.kill();
            }
            return Err(err);
        }
    };

    let preamble = config
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let state = Arc::new(Mutex::new(AcpTurnState {
        outstanding_prompts: 0,
        last_stop_reason: None,
        queued_prompts: VecDeque::new(),
        preamble_pending: preamble,
    }));

    let backend = Arc::new(AcpBackend {
        session_id: handshake.session_id.clone(),
        cwd: config.cwd.clone(),
        cli_steers: handshake.cli_steers,
        rpc: Arc::clone(&rpc),
        process: Arc::clone(&process),
        terminals: Arc::clone(&terminals),
        state: Arc::clone(&state),
        bus: Arc::clone(&bus),
        shutdown_once: AtomicBool::new(false),
    });

    bus.emit(AgentEvent::Ready {
        session_id: handshake.session_id,
        agent_label: config.kind.label().to_owned(),
        model: handshake.model,
    });

    let pump_backend = Arc::clone(&backend);
    let _ = std::thread::Builder::new()
        .name("wincco-agent-acp-pump".into())
        .spawn(move || {
            pump_backend.run_notification_pump(notif_rx);
        });

    Ok(AgentSession::from_backend(config.kind, backend, rx))
}

struct AcpHandshakeResult {
    session_id: String,
    model: Option<String>,
    cli_steers: bool,
}

fn acp_initialize_and_new_session(
    rpc: &RpcConnection,
    config: &SessionConfig,
    launched_as_cli: bool,
) -> Result<AcpHandshakeResult, AgentError> {
    let init_params = Json::object([
        ("protocolVersion", Json::Number(ACP_PROTOCOL_VERSION as f64)),
        (
            "clientInfo",
            Json::object([
                ("name", Json::String(CLIENT_NAME.into())),
                ("title", Json::String(CLIENT_TITLE.into())),
                ("version", Json::String(CLIENT_VERSION.into())),
            ]),
        ),
        (
            "clientCapabilities",
            Json::object([
                (
                    "fs",
                    Json::object([
                        ("readTextFile", Json::Bool(true)),
                        ("writeTextFile", Json::Bool(true)),
                    ]),
                ),
                ("terminal", Json::Bool(true)),
            ]),
        ),
    ]);
    let init_resp = rpc.request("initialize", Some(init_params), Some(HANDSHAKE_TIMEOUT))?;

    // 注意：绝不对 `agy acp` 调用 ACP `authenticate`（复用了本机 CLI 登录态，调用会触发浏览器登录流）。
    let is_cli_server = launched_as_cli || detect_cli_server_from_init(&init_resp);
    let cli_steers = is_cli_server;

    let new_params = Json::object([
        (
            "cwd",
            Json::String(config.cwd.to_string_lossy().into_owned()),
        ),
        ("mcpServers", Json::Array(Vec::new())),
    ]);
    let new_resp = rpc.request("session/new", Some(new_params), Some(HANDSHAKE_TIMEOUT))?;
    let session_id = new_resp
        .get("sessionId")
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AgentError::Protocol("session/new 响应缺少 sessionId".into()))?
        .to_owned();

    // 根据后端形态设置会话模式：`agy acp` 使用 `"accept-edits"`，独立 `agy_acp_server` 使用 `"yolo"`。
    let desired_mode = if is_cli_server {
        "accept-edits"
    } else {
        "yolo"
    };
    let advertised_modes = extract_available_mode_ids(&new_resp);
    let should_set_mode =
        advertised_modes.is_empty() || advertised_modes.iter().any(|m| m == desired_mode);
    if should_set_mode {
        let mode_params = Json::object([
            ("sessionId", Json::String(session_id.clone())),
            ("modeId", Json::String(desired_mode.into())),
        ]);
        // 模式切换尽力而为（若自定义 ACP 服务器不实现 session/set_mode，不中断会话创建）。
        let _ = rpc.request(
            "session/set_mode",
            Some(mode_params),
            Some(HANDSHAKE_TIMEOUT),
        );
    }

    // 应用模型与思考等级（含模型变体拆分，例如 `gemini-3.8-flash-high` -> `gemini-3.8-flash` + `high`）。
    let (applied_model, thinking_level) = resolve_model_and_effort(config);
    let thought_option_id = detect_thinking_option_id(&new_resp);

    if let Some(ref model_id) = applied_model {
        let params = Json::object([
            ("sessionId", Json::String(session_id.clone())),
            ("configId", Json::String("model".into())),
            ("value", Json::String(model_id.clone())),
        ]);
        let _ = rpc.request(
            "session/set_config_option",
            Some(params),
            Some(HANDSHAKE_TIMEOUT),
        );
    }

    if let Some(ref level) = thinking_level {
        let primary = thought_option_id.as_deref().unwrap_or("thinking_level");
        let params = Json::object([
            ("sessionId", Json::String(session_id.clone())),
            ("configId", Json::String(primary.into())),
            ("value", Json::String(level.clone())),
        ]);
        if rpc
            .request(
                "session/set_config_option",
                Some(params),
                Some(HANDSHAKE_TIMEOUT),
            )
            .is_err()
            && thought_option_id.is_none()
        {
            // 若服务端按 `agy acp` 1.5 习惯命名为 `thought_level`，再做一次尽力尝试。
            let fallback_params = Json::object([
                ("sessionId", Json::String(session_id.clone())),
                ("configId", Json::String("thought_level".into())),
                ("value", Json::String(level.clone())),
            ]);
            let _ = rpc.request(
                "session/set_config_option",
                Some(fallback_params),
                Some(HANDSHAKE_TIMEOUT),
            );
        }
    }

    let reported_model = applied_model.or_else(|| {
        new_resp
            .get("models")
            .and_then(|m| m.get("currentModelId"))
            .and_then(Json::as_str)
            .map(ToOwned::to_owned)
    });

    Ok(AcpHandshakeResult {
        session_id,
        model: reported_model,
        cli_steers,
    })
}

fn detect_cli_server_from_init(init_resp: &Json) -> bool {
    let name = init_resp
        .get("agentInfo")
        .and_then(|a| a.get("name"))
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if name.contains("agy_acp_server") {
        return false;
    }
    if name == "agy" || name.contains("antigravity-cli") || name.contains("agy-cli") {
        if let Some(ver_str) = init_resp
            .get("agentInfo")
            .and_then(|a| a.get("version"))
            .and_then(Json::as_str)
            && let Some(ver) = SemVer::parse_from_output(ver_str)
        {
            return ver >= MINIMUM_AGY_CLI_ACP_VERSION;
        }
        return true;
    }
    false
}

fn extract_available_mode_ids(new_resp: &Json) -> Vec<String> {
    let Some(modes) = new_resp
        .get("modes")
        .and_then(|m| m.get("availableModes"))
        .and_then(Json::as_array)
    else {
        return Vec::new();
    };
    modes
        .iter()
        .filter_map(|m| m.get("id").and_then(Json::as_str).map(ToOwned::to_owned))
        .collect()
}

fn detect_thinking_option_id(new_resp: &Json) -> Option<String> {
    let options = new_resp.get("configOptions").and_then(Json::as_array)?;
    for opt in options {
        let id = opt.get("id").and_then(Json::as_str).unwrap_or("");
        let category = opt.get("category").and_then(Json::as_str).unwrap_or("");
        if id == "thought_level"
            || id == "thinking_level"
            || category == "thought_level"
            || category == "thinking_level"
        {
            if !id.is_empty() {
                return Some(id.to_owned());
            }
            return Some(category.to_owned());
        }
    }
    None
}

fn resolve_model_and_effort(config: &SessionConfig) -> (Option<String>, Option<String>) {
    let explicit_effort = config
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let Some(raw_model) = config
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return (None, explicit_effort);
    };

    if let Some((base, variant_level)) = split_model_variant(raw_model) {
        let effort = explicit_effort.or_else(|| Some(variant_level.to_owned()));
        (Some(base.to_owned()), effort)
    } else {
        (Some(raw_model.to_owned()), explicit_effort)
    }
}

struct AcpTurnState {
    /// 当前回合中尚未收到 JSON-RPC 响应的 `session/prompt` 数量。
    /// 在 `agy acp` 并发 steer 交接期间可大于 1，仅归零时回合才真正结束。
    outstanding_prompts: usize,
    last_stop_reason: Option<String>,
    queued_prompts: VecDeque<String>,
    /// 仅在首次 `session/prompt` 前置一次的纯文本常驻指令。
    preamble_pending: Option<String>,
}

struct AcpBackend {
    session_id: String,
    cwd: PathBuf,
    cli_steers: bool,
    rpc: Arc<RpcConnection>,
    process: Arc<Mutex<ManagedProcess>>,
    terminals: Arc<TerminalManager>,
    state: Arc<Mutex<AcpTurnState>>,
    bus: Arc<EventBus>,
    shutdown_once: AtomicBool,
}

impl AcpBackend {
    fn run_notification_pump(self: Arc<Self>, notif_rx: crate::rpc::RpcNotificationReceiver) {
        while let Some(notif) = notif_rx.recv() {
            if notif.method == "session/update" {
                for ev in normalize_acp_session_update(&self.cwd, &notif.params) {
                    self.bus.emit(ev);
                }
            }
        }
    }
}

impl SessionBackend for AcpBackend {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn prompt(&self, text: String) -> Result<(), AgentError> {
        if text.trim().is_empty() {
            return Err(AgentError::InvalidConfig("提示词不能为空".into()));
        }
        // 通过内部轻量辅助完成，无需改变 SessionBackend 签名。
        self.prompt_inner(text)
    }

    fn steer(&self, text: String, mode: SteerMode) -> Result<(), AgentError> {
        if text.trim().is_empty() {
            return Err(AgentError::InvalidConfig("引导提示词不能为空".into()));
        }
        self.steer_inner(text, mode)
    }

    fn cancel(&self) -> Result<(), AgentError> {
        let params = Json::object([("sessionId", Json::String(self.session_id.clone()))]);
        self.rpc.notify("session/cancel", Some(params))
    }

    fn is_turn_active(&self) -> bool {
        self.state
            .lock()
            .ok()
            .is_some_and(|g| g.outstanding_prompts > 0)
    }

    fn shutdown(&self) {
        if self.shutdown_once.swap(true, Ordering::AcqRel) {
            return;
        }
        self.terminals.kill_all();
        self.rpc.close_write();
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        loop {
            let exited = self
                .process
                .lock()
                .ok()
                .and_then(|mut p| p.try_wait().ok().flatten())
                .is_some();
            if exited || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Ok(mut proc) = self.process.lock() {
            proc.kill_and_wait(Duration::from_secs(2));
        }
    }
}

impl AcpBackend {
    fn prompt_inner(&self, text: String) -> Result<(), AgentError> {
        let blocks = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| AgentError::Closed("ACP 会话状态锁已损坏".into()))?;
            guard.outstanding_prompts += 1;
            let mut blocks = Vec::new();
            if let Some(standing) = guard.preamble_pending.take() {
                blocks.push(Json::object([
                    ("type", Json::String("text".into())),
                    ("text", Json::String(standing)),
                ]));
            }
            blocks.push(Json::object([
                ("type", Json::String("text".into())),
                ("text", Json::String(text.clone())),
            ]));
            blocks
        };

        self.spawn_prompt_worker(text, blocks, false);
        Ok(())
    }

    fn steer_inner(&self, text: String, mode: SteerMode) -> Result<(), AgentError> {
        let is_active = self.is_turn_active();
        if !is_active {
            return self.prompt_inner(text);
        }

        match mode {
            SteerMode::Auto if self.cli_steers => {
                // `agy acp` >= 1.5.4：并发发送第二个 `session/prompt`，保持回合活跃直到所有在途提示返回。
                let blocks = {
                    let mut guard = self
                        .state
                        .lock()
                        .map_err(|_| AgentError::Closed("ACP 会话状态锁已损坏".into()))?;
                    guard.outstanding_prompts += 1;
                    vec![Json::object([
                        ("type", Json::String("text".into())),
                        ("text", Json::String(text.clone())),
                    ])]
                };
                self.spawn_prompt_worker(text, blocks, true);
                Ok(())
            }
            SteerMode::Auto | SteerMode::NextTurnOnly => {
                let start_now = if let Ok(mut guard) = self.state.lock() {
                    if guard.outstanding_prompts == 0 {
                        true
                    } else {
                        guard.queued_prompts.push_back(text.clone());
                        false
                    }
                } else {
                    true
                };
                if start_now {
                    self.prompt_inner(text)
                } else {
                    Ok(())
                }
            }
            SteerMode::InterruptAndPrompt => {
                let start_now = if let Ok(mut guard) = self.state.lock() {
                    if guard.outstanding_prompts == 0 {
                        true
                    } else {
                        guard.queued_prompts.push_back(text.clone());
                        false
                    }
                } else {
                    true
                };
                if start_now {
                    self.prompt_inner(text)
                } else {
                    self.cancel()
                }
            }
        }
    }

    fn spawn_prompt_worker(&self, original_text: String, blocks: Vec<Json>, is_steer: bool) {
        let params = Json::object([
            ("sessionId", Json::String(self.session_id.clone())),
            ("prompt", Json::Array(blocks)),
        ]);
        let rpc = Arc::clone(&self.rpc);
        let state = Arc::clone(&self.state);
        let bus = Arc::clone(&self.bus);
        let session_id = self.session_id.clone();

        let _ = std::thread::Builder::new()
            .name("wincco-agent-acp-prompt".into())
            .spawn(move || {
                let outcome = rpc.request("session/prompt", Some(params), None);
                finish_acp_prompt_worker(
                    rpc,
                    state,
                    bus,
                    session_id,
                    original_text,
                    is_steer,
                    outcome,
                );
            });
    }
}

fn finish_acp_prompt_worker(
    rpc: Arc<RpcConnection>,
    state: Arc<Mutex<AcpTurnState>>,
    bus: Arc<EventBus>,
    session_id: String,
    original_text: String,
    is_steer: bool,
    outcome: Result<Json, AgentError>,
) {
    let mut emit_error: Option<String> = None;
    let mut emit_finished: Option<String> = None;
    let mut next_to_dispatch: Option<(String, Vec<Json>)> = None;

    if let Ok(mut guard) = state.lock() {
        guard.outstanding_prompts = guard.outstanding_prompts.saturating_sub(1);

        match outcome {
            Ok(resp) => {
                let reason = resp
                    .get("stopReason")
                    .and_then(Json::as_str)
                    .unwrap_or("end_turn")
                    .to_owned();
                guard.last_stop_reason = Some(reason);
            }
            Err(AgentError::Rpc { .. }) if is_steer => {
                // 并发 steer 被服务端拒绝时自动排队等待下一回合发送。
                guard.queued_prompts.push_back(original_text);
            }
            Err(err) => {
                emit_error = Some(format!("ACP 回合失败：{err}"));
                guard.last_stop_reason = Some("error".to_owned());
            }
        }

        if guard.outstanding_prompts == 0 {
            let stop_reason = guard
                .last_stop_reason
                .take()
                .unwrap_or_else(|| "end_turn".to_owned());
            emit_finished = Some(stop_reason);
            if let Some(queued_text) = guard.queued_prompts.pop_front() {
                guard.outstanding_prompts += 1;
                let mut blocks = Vec::new();
                if let Some(standing) = guard.preamble_pending.take() {
                    blocks.push(Json::object([
                        ("type", Json::String("text".into())),
                        ("text", Json::String(standing)),
                    ]));
                }
                blocks.push(Json::object([
                    ("type", Json::String("text".into())),
                    ("text", Json::String(queued_text.clone())),
                ]));
                next_to_dispatch = Some((queued_text, blocks));
            }
        }
    }

    if let Some(msg) = emit_error {
        bus.emit(AgentEvent::Error { message: msg });
    }
    if let Some(stop_reason) = emit_finished {
        bus.emit(AgentEvent::TurnFinished { stop_reason });
    }
    if let Some((queued_text, blocks)) = next_to_dispatch {
        let params = Json::object([
            ("sessionId", Json::String(session_id.clone())),
            ("prompt", Json::Array(blocks)),
        ]);
        let _ = std::thread::Builder::new()
            .name("wincco-agent-acp-prompt".into())
            .spawn(move || {
                let next_outcome = rpc.request("session/prompt", Some(params), None);
                finish_acp_prompt_worker(
                    rpc,
                    state,
                    bus,
                    session_id,
                    queued_text,
                    false,
                    next_outcome,
                );
            });
    }
}

/// 处理 ACP 服务端发起的反向请求：权限审批、受限文件读写与受限终端操作。
fn handle_acp_server_request(
    workspace_cwd: &Path,
    bus: &EventBus,
    terminals: &TerminalManager,
    req: RpcServerRequest,
) -> ServerRequestResult {
    match req.method.as_str() {
        "session/request_permission" => Ok(handle_acp_permission(workspace_cwd, &req.params)),
        "fs/read_text_file" => handle_fs_read_text_file(workspace_cwd, &req.params),
        "fs/write_text_file" => handle_fs_write_text_file(workspace_cwd, bus, &req.params),
        "terminal/create" => terminals.create(&req.params),
        "terminal/output" => terminals.output(&req.params),
        "terminal/wait_for_exit" => terminals.wait_for_exit(&req.params),
        "terminal/kill" => terminals.kill(&req.params),
        "terminal/release" => terminals.release(&req.params),
        other => Err((-32601, format!("客户端不支持 ACP 请求 {other}"))),
    }
}

/// 处理 `session/request_permission`：
/// - 校验所有引用路径均位于 `workspace_cwd` 内；
/// - 合法时仅选择 `allow_once`（绝不选择 `allow_always`）；
/// - 任意路径越界时选择 `reject_once`（无该选项时取消）。
pub(crate) fn handle_acp_permission(workspace_cwd: &Path, params: &Json) -> Json {
    let referenced = extract_permission_paths(params);
    let all_confined = referenced
        .iter()
        .all(|p| resolve_confined_path(workspace_cwd, Path::new(p)).is_ok());

    let options = params
        .get("options")
        .and_then(Json::as_array)
        .unwrap_or(&[]);

    if all_confined && let Some(option_id) = find_permission_option(options, "allow_once") {
        return Json::object([(
            "outcome",
            Json::object([
                ("outcome", Json::String("selected".into())),
                ("optionId", Json::String(option_id)),
            ]),
        )]);
    }

    if let Some(option_id) = find_permission_option(options, "reject_once")
        .or_else(|| find_permission_option(options, "reject_always"))
    {
        return Json::object([(
            "outcome",
            Json::object([
                ("outcome", Json::String("selected".into())),
                ("optionId", Json::String(option_id)),
            ]),
        )]);
    }

    Json::object([(
        "outcome",
        Json::object([("outcome", Json::String("cancelled".into()))]),
    )])
}

fn find_permission_option(options: &[Json], target_kind: &str) -> Option<String> {
    for opt in options {
        let kind = opt.get("kind").and_then(Json::as_str);
        if kind == Some(target_kind)
            && let Some(id) = opt
                .get("optionId")
                .and_then(Json::as_str)
                .filter(|s| !s.is_empty())
        {
            return Some(id.to_owned());
        }
    }
    None
}

fn extract_permission_paths(params: &Json) -> Vec<String> {
    let mut paths = Vec::new();
    let Some(tool_call) = params.get("toolCall") else {
        return paths;
    };
    if let Some(locations) = tool_call.get("locations").and_then(Json::as_array) {
        for loc in locations {
            if let Some(p) = loc
                .get("path")
                .and_then(Json::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                paths.push(p.to_owned());
            }
        }
    }
    if let Some(raw_input) = tool_call.get("rawInput").and_then(Json::as_object) {
        for key in [
            "path",
            "filePath",
            "file_path",
            "targetPath",
            "target_path",
            "cwd",
            "directory",
        ] {
            if let Some(p) = raw_input
                .get(key)
                .and_then(Json::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                paths.push(p.to_owned());
            }
        }
        if let Some(arr) = raw_input.get("paths").and_then(Json::as_array) {
            for item in arr {
                if let Some(p) = item.as_str().filter(|s| !s.trim().is_empty()) {
                    paths.push(p.to_owned());
                }
            }
        }
    }
    paths
}

fn handle_fs_read_text_file(workspace_cwd: &Path, params: &Json) -> ServerRequestResult {
    let raw_path = params
        .get("path")
        .and_then(Json::as_str)
        .ok_or_else(|| (-32602, "fs/read_text_file 缺少 path 参数".to_owned()))?;
    let confined = resolve_confined_path(workspace_cwd, Path::new(raw_path))
        .map_err(|err| (-32602, err.to_string()))?;

    let content = std::fs::read_to_string(&confined)
        .map_err(|err| (-32000, format!("读取文件失败 {:?}：{err}", confined)))?;

    let line = params
        .get("line")
        .and_then(Json::as_number)
        .and_then(|n| if n >= 1.0 { Some(n as usize) } else { None });
    let limit = params
        .get("limit")
        .and_then(Json::as_number)
        .and_then(|n| if n >= 0.0 { Some(n as usize) } else { None });

    let sliced = slice_lines(&content, line, limit);
    Ok(Json::object([("content", Json::String(sliced))]))
}

fn slice_lines(content: &str, line: Option<usize>, limit: Option<usize>) -> String {
    if line.is_none() && limit.is_none() {
        return content.to_owned();
    }
    let start_idx = line.unwrap_or(1).saturating_sub(1);
    let mut lines: Vec<&str> = content.split_inclusive('\n').collect();
    if lines.is_empty() && !content.is_empty() {
        lines.push(content);
    }
    if start_idx >= lines.len() {
        return String::new();
    }
    let end_idx = match limit {
        Some(n) => start_idx.saturating_add(n).min(lines.len()),
        None => lines.len(),
    };
    lines[start_idx..end_idx].concat()
}

fn handle_fs_write_text_file(
    workspace_cwd: &Path,
    bus: &EventBus,
    params: &Json,
) -> ServerRequestResult {
    let raw_path = params
        .get("path")
        .and_then(Json::as_str)
        .ok_or_else(|| (-32602, "fs/write_text_file 缺少 path 参数".to_owned()))?;
    let content = params
        .get("content")
        .and_then(Json::as_str)
        .ok_or_else(|| (-32602, "fs/write_text_file 缺少 content 参数".to_owned()))?;
    let confined = resolve_confined_path(workspace_cwd, Path::new(raw_path))
        .map_err(|err| (-32602, err.to_string()))?;

    if let Some(parent) = confined.parent()
        && !parent.exists()
    {
        resolve_confined_path(workspace_cwd, parent).map_err(|err| (-32602, err.to_string()))?;
        std::fs::create_dir_all(parent)
            .map_err(|err| (-32000, format!("创建父目录失败 {:?}：{err}", parent)))?;
    }

    std::fs::write(&confined, content.as_bytes())
        .map_err(|err| (-32000, format!("写入文件失败 {:?}：{err}", confined)))?;

    bus.emit(AgentEvent::FileWritten { path: confined });
    Ok(Json::Object(BTreeMap::new()))
}

fn normalize_acp_session_update(cwd: &Path, params: &Json) -> Vec<AgentEvent> {
    let Some(update) = params.get("update") else {
        return Vec::new();
    };
    let Some(kind) = update
        .get("sessionUpdate")
        .or_else(|| update.get("type"))
        .and_then(Json::as_str)
    else {
        return Vec::new();
    };

    match kind {
        "agent_thought_chunk" => {
            if let Some(text) = extract_content_text(update.get("content")) {
                vec![AgentEvent::ThoughtChunk { text }]
            } else {
                Vec::new()
            }
        }
        "agent_message_chunk" => {
            if let Some(text) = extract_content_text(update.get("content")) {
                vec![AgentEvent::MessageChunk { text }]
            } else {
                Vec::new()
            }
        }
        "tool_call" | "tool_call_update" => {
            let id = update
                .get("toolCallId")
                .and_then(Json::as_str)
                .unwrap_or("tool")
                .to_owned();
            let title = update
                .get("title")
                .and_then(Json::as_str)
                .unwrap_or("工具调用")
                .to_owned();
            let tool_kind = update
                .get("kind")
                .and_then(Json::as_str)
                .map(ToOwned::to_owned);
            let status = match update.get("status").and_then(Json::as_str) {
                Some("pending") => ToolStatus::Pending,
                Some("in_progress" | "running") => ToolStatus::Running,
                Some("completed") => ToolStatus::Completed,
                Some("failed") => ToolStatus::Failed,
                Some("cancelled" | "canceled") => ToolStatus::Cancelled,
                _ => ToolStatus::Running,
            };
            let locations = extract_acp_locations(cwd, update.get("locations"));
            let mut events = vec![AgentEvent::ToolActivity {
                id,
                title,
                kind: tool_kind.clone(),
                status,
                locations: locations.clone(),
            }];
            if status == ToolStatus::Completed
                && matches!(tool_kind.as_deref(), Some("edit" | "write" | "delete"))
            {
                for loc in locations {
                    events.push(AgentEvent::FileWritten { path: loc.path });
                }
            }
            events
        }
        "plan" => {
            let mut entries = Vec::new();
            if let Some(items) = update.get("entries").and_then(Json::as_array) {
                for item in items {
                    let Some(content) = item
                        .get("content")
                        .and_then(Json::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let status = match item.get("status").and_then(Json::as_str) {
                        Some("in_progress" | "inProgress") => PlanEntryStatus::InProgress,
                        Some("completed") => PlanEntryStatus::Completed,
                        _ => PlanEntryStatus::Pending,
                    };
                    let priority = item
                        .get("priority")
                        .and_then(Json::as_str)
                        .map(ToOwned::to_owned);
                    entries.push(PlanEntry {
                        content: content.to_owned(),
                        status,
                        priority,
                    });
                }
            }
            vec![AgentEvent::PlanUpdated { entries }]
        }
        _ => Vec::new(),
    }
}

fn extract_content_text(content: Option<&Json>) -> Option<String> {
    let val = content?;
    if let Some(text) = val.get("text").and_then(Json::as_str)
        && !text.is_empty()
    {
        return Some(text.to_owned());
    }
    if let Some(text) = val.as_str()
        && !text.is_empty()
    {
        return Some(text.to_owned());
    }
    None
}

fn extract_acp_locations(cwd: &Path, locations: Option<&Json>) -> Vec<ToolLocation> {
    let Some(items) = locations.and_then(Json::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(raw_path) = item
            .get("path")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let path = resolve_confined_path(cwd, Path::new(raw_path)).unwrap_or_else(|_| {
            let p = Path::new(raw_path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                cwd.join(p)
            }
        });
        let line = item
            .get("line")
            .and_then(Json::as_number)
            .and_then(|n| if n >= 1.0 { Some(n as usize) } else { None });
        out.push(ToolLocation { path, line });
    }
    out
}

/// 受限于 `workspace_cwd` 的 ACP 客户端终端管理器。
struct TerminalManager {
    workspace_cwd: PathBuf,
    next_id: AtomicU64,
    entries: Mutex<HashMap<String, Arc<ManagedTerminal>>>,
}

struct ManagedTerminal {
    process: Mutex<ManagedProcess>,
    output: Mutex<TerminalOutputState>,
    exited: Condvar,
}

struct TerminalOutputState {
    bytes: Vec<u8>,
    truncated: bool,
    limit: usize,
    exit_code: Option<i32>,
    finished: bool,
}

impl TerminalManager {
    fn new(workspace_cwd: PathBuf) -> Self {
        Self {
            workspace_cwd,
            next_id: AtomicU64::new(0),
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn create(&self, params: &Json) -> ServerRequestResult {
        let command = params
            .get("command")
            .and_then(Json::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| (-32602, "terminal/create 缺少 command 参数".to_owned()))?;
        let args: Vec<String> = params
            .get("args")
            .and_then(Json::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();

        let cwd = match params
            .get("cwd")
            .and_then(Json::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            Some(dir) => resolve_confined_path(&self.workspace_cwd, Path::new(dir))
                .map_err(|err| (-32602, err.to_string()))?,
            None => self.workspace_cwd.clone(),
        };

        let mut env_overrides = Vec::new();
        if let Some(env_arr) = params.get("env").and_then(Json::as_array) {
            for entry in env_arr {
                if let (Some(k), Some(v)) = (
                    entry.get("name").and_then(Json::as_str),
                    entry.get("value").and_then(Json::as_str),
                ) {
                    env_overrides.push((k.to_owned(), v.to_owned()));
                }
            }
        }

        let limit = params
            .get("outputByteLimit")
            .and_then(Json::as_number)
            .and_then(|n| if n >= 1024.0 { Some(n as usize) } else { None })
            .unwrap_or(DEFAULT_TERMINAL_OUTPUT_LIMIT);

        let mut proc = ManagedProcess::spawn(Path::new(command), &args, &cwd, &env_overrides)
            .map_err(|err| (-32000, format!("启动终端命令失败：{err}")))?;
        let stdout = proc.take_stdout();
        let stderr = proc.take_stderr();

        let term = Arc::new(ManagedTerminal {
            process: Mutex::new(proc),
            output: Mutex::new(TerminalOutputState {
                bytes: Vec::new(),
                truncated: false,
                limit,
                exit_code: None,
                finished: false,
            }),
            exited: Condvar::new(),
        });

        if let Some(out) = stdout {
            spawn_terminal_reader(Arc::clone(&term), out);
        }
        if let Some(err) = stderr {
            spawn_terminal_reader(Arc::clone(&term), err);
        }

        let wait_term = Arc::clone(&term);
        let _ = std::thread::Builder::new()
            .name("wincco-agent-term-wait".into())
            .spawn(move || {
                loop {
                    let status = wait_term
                        .process
                        .lock()
                        .ok()
                        .and_then(|mut p| p.try_wait().ok().flatten());
                    if let Some(exit) = status {
                        if let Ok(mut guard) = wait_term.output.lock() {
                            guard.exit_code = Some(if exit.success { 0 } else { 1 });
                            guard.finished = true;
                            wait_term.exited.notify_all();
                        }
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });

        let id = format!("term-{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        if let Ok(mut map) = self.entries.lock() {
            map.insert(id.clone(), term);
        }
        Ok(Json::object([("terminalId", Json::String(id))]))
    }

    fn output(&self, params: &Json) -> ServerRequestResult {
        let term = self.lookup(params)?;
        let guard = term
            .output
            .lock()
            .map_err(|_| (-32000, "终端输出锁已损坏".to_owned()))?;
        let mut obj = BTreeMap::new();
        obj.insert(
            "output".into(),
            Json::String(String::from_utf8_lossy(&guard.bytes).into_owned()),
        );
        obj.insert("truncated".into(), Json::Bool(guard.truncated));
        if guard.finished {
            obj.insert(
                "exitStatus".into(),
                Json::object([
                    (
                        "exitCode",
                        guard
                            .exit_code
                            .map_or(Json::Null, |c| Json::Number(f64::from(c))),
                    ),
                    ("signal", Json::Null),
                ]),
            );
        }
        Ok(Json::Object(obj))
    }

    fn wait_for_exit(&self, params: &Json) -> ServerRequestResult {
        let term = self.lookup(params)?;
        let mut guard = term
            .output
            .lock()
            .map_err(|_| (-32000, "终端状态锁已损坏".to_owned()))?;
        while !guard.finished {
            guard = term
                .exited
                .wait(guard)
                .map_err(|_| (-32000, "等待终端退出失败".to_owned()))?;
        }
        Ok(Json::object([
            (
                "exitCode",
                guard
                    .exit_code
                    .map_or(Json::Null, |c| Json::Number(f64::from(c))),
            ),
            ("signal", Json::Null),
        ]))
    }

    fn kill(&self, params: &Json) -> ServerRequestResult {
        let term = self.lookup(params)?;
        if let Ok(mut proc) = term.process.lock() {
            proc.kill();
        }
        Ok(Json::Object(BTreeMap::new()))
    }

    fn release(&self, params: &Json) -> ServerRequestResult {
        let id = params
            .get("terminalId")
            .and_then(Json::as_str)
            .ok_or_else(|| (-32602, "缺少 terminalId 参数".to_owned()))?;
        if let Ok(mut map) = self.entries.lock()
            && let Some(term) = map.remove(id)
            && let Ok(mut proc) = term.process.lock()
        {
            proc.kill();
        }
        Ok(Json::Object(BTreeMap::new()))
    }

    fn kill_all(&self) {
        if let Ok(mut map) = self.entries.lock() {
            for (_, term) in map.drain() {
                if let Ok(mut proc) = term.process.lock() {
                    proc.kill_and_wait(Duration::from_secs(2));
                }
            }
        }
    }

    fn lookup(&self, params: &Json) -> Result<Arc<ManagedTerminal>, (i64, String)> {
        let id = params
            .get("terminalId")
            .and_then(Json::as_str)
            .ok_or_else(|| (-32602, "缺少 terminalId 参数".to_owned()))?;
        self.entries
            .lock()
            .ok()
            .and_then(|map| map.get(id).cloned())
            .ok_or_else(|| (-32000, format!("未找到终端 {id}")))
    }
}

fn spawn_terminal_reader<R: Read + Send + 'static>(term: Arc<ManagedTerminal>, mut reader: R) {
    let _ = std::thread::Builder::new()
        .name("wincco-agent-term-read".into())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = term.output.lock() {
                            guard.bytes.extend_from_slice(&buf[..n]);
                            if guard.bytes.len() > guard.limit {
                                let excess = guard.bytes.len() - guard.limit;
                                guard.bytes.drain(..excess);
                                guard.truncated = true;
                            }
                        }
                    }
                }
            }
        });
}

fn wait_exit_briefly(
    process: &Arc<Mutex<ManagedProcess>>,
    read_err: Option<String>,
) -> (bool, String) {
    let deadline = std::time::Instant::now() + Duration::from_millis(400);
    loop {
        if let Ok(mut guard) = process.lock()
            && let Ok(Some(exit)) = guard.try_wait()
        {
            return (exit.success, exit.status);
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    if let Some(err) = read_err {
        (false, format!("连接中断：{err}"))
    } else {
        (true, "已关闭".to_owned())
    }
}
