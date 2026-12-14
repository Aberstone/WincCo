//! Codex `app-server` 后端驱动。
//!
//! 参照 `OrchestratorInc/agent-orchestrator` 的 `codexappserver` 生产设计实现：
//! - 二进制解析顺序：`program_override`（不存在直接报错，绝不静默回退）→ `PATH`（Windows 优先
//!   `codex.exe` / `codex.cmd`，Unix / Linux / macOS 查找 `codex`）→ 平台常见安装路径（Windows 的
//!   `%LOCALAPPDATA%\pnpm\bin\codex.cmd`、`%APPDATA%\npm\codex.cmd`；Linux / macOS 的 XDG pnpm、
//!   `$HOME/.local/bin`、Volta、fnm、NVM、npm-global、Bun、Cargo、Homebrew/Linuxbrew 与系统目录）。
//! - 版本校验：`codex --version` 至少为 `0.146.0`。
//! - 传输协议：启动 `<codex> app-server --stdio`，采用无 `"jsonrpc"` 字段的 `NDJSON` 帧。
//! - 工作区隔离：始终以 `sandbox = "workspace-write"`、`approvalPolicy = "never"` 启动线程，
//!   任何服务端反向审批请求均校验目标路径不越出 `cwd`，越界一律拒绝。
//! - 原生实时引导：回合进行中在 [`SteerMode::Auto`] 下直接调用 `turn/steer`（保留当前 `turnId` 与上下文），
//!   若回合恰好结束则平滑回退到 `turn/start` 或排队等待 `turn/completed` 后发送。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use winc_config::Json;

use crate::rpc::{RpcConnection, RpcMode, RpcNotification, RpcServerRequest, ServerRequestResult};
use crate::transport::{
    BinaryFingerprint, ManagedProcess, SemVer, StderrTail, effective_env, find_in_path,
    is_executable_file, resolve_confined_path, run_command_capture_streams,
    validate_program_override,
};
#[cfg(not(windows))]
use crate::transport::{push_fnm_bin_dirs, sorted_semver_subdirs};
use crate::types::{
    AgentError, AgentEvent, AgentKind, PlanEntry, PlanEntryStatus, ReadinessReport, SessionConfig,
    SteerMode, ToolLocation, ToolStatus,
};
use crate::{AgentDriver, AgentSession, EventBus, SessionBackend};

/// `codex app-server` 协议要求的最低 CLI 版本。
pub const MINIMUM_CODEX_VERSION: SemVer = SemVer::new(0, 146, 0);

/// 握手与单次控制类 RPC 的默认超时。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// 版本探测命令的超时。
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// 发送给 `initialize` 的客户端标识。
const CLIENT_NAME: &str = "winc";
const CLIENT_TITLE: &str = "Winc";
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Codex `app-server` 驱动，实现统一的 [`AgentDriver`] 契约。
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexDriver;

impl AgentDriver for CodexDriver {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn probe(
        &self,
        program_override: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<ReadinessReport, AgentError> {
        probe_codex(program_override, env)
    }

    fn start(&self, config: SessionConfig) -> Result<AgentSession, AgentError> {
        start_codex_session(config)
    }
}

/// 默认 `codex` 可执行路径缓存键，覆盖 Windows 与 Linux / macOS 的搜索环境变量。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CodexBinaryKey {
    path: String,
    #[cfg(windows)]
    local_app_data: String,
    #[cfg(windows)]
    app_data: String,
    #[cfg(not(windows))]
    home: String,
    #[cfg(not(windows))]
    xdg_data_home: String,
    #[cfg(not(windows))]
    pnpm_home: String,
    #[cfg(not(windows))]
    volta_home: String,
    #[cfg(not(windows))]
    fnm_dir: String,
    #[cfg(not(windows))]
    cargo_home: String,
    #[cfg(not(windows))]
    nvm_bin: String,
    #[cfg(not(windows))]
    nvm_dir: String,
}

impl CodexBinaryKey {
    fn from_env(env: &[(String, String)]) -> Self {
        Self {
            path: effective_env(env, "PATH").unwrap_or_default(),
            #[cfg(windows)]
            local_app_data: effective_env(env, "LOCALAPPDATA").unwrap_or_default(),
            #[cfg(windows)]
            app_data: effective_env(env, "APPDATA").unwrap_or_default(),
            #[cfg(not(windows))]
            home: effective_env(env, "HOME").unwrap_or_default(),
            #[cfg(not(windows))]
            xdg_data_home: effective_env(env, "XDG_DATA_HOME").unwrap_or_default(),
            #[cfg(not(windows))]
            pnpm_home: effective_env(env, "PNPM_HOME").unwrap_or_default(),
            #[cfg(not(windows))]
            volta_home: effective_env(env, "VOLTA_HOME").unwrap_or_default(),
            #[cfg(not(windows))]
            fnm_dir: effective_env(env, "FNM_DIR").unwrap_or_default(),
            #[cfg(not(windows))]
            cargo_home: effective_env(env, "CARGO_HOME").unwrap_or_default(),
            #[cfg(not(windows))]
            nvm_bin: effective_env(env, "NVM_BIN").unwrap_or_default(),
            #[cfg(not(windows))]
            nvm_dir: effective_env(env, "NVM_DIR").unwrap_or_default(),
        }
    }
}

type CodexVersionEntry = (Option<SemVer>, String);

/// 默认 `codex` 可执行路径缓存，按当前搜索环境变量索引，命中前重新校验文件仍可执行。
fn codex_binary_cache() -> &'static Mutex<HashMap<CodexBinaryKey, PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<CodexBinaryKey, PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `codex --version` 探测缓存，键为可执行文件指纹，文件更新后自动失效。
fn codex_version_cache() -> &'static Mutex<HashMap<BinaryFingerprint, CodexVersionEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<BinaryFingerprint, CodexVersionEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 解析 Codex 可执行文件路径。
///
/// 顺序为：`program_override`（显式存在性检查，不回退）→ 进程内缓存 → `PATH`（Windows 上优先
/// `codex.exe` / `codex.cmd`，Unix / macOS 上查找 `codex`）→ 平台默认安装目录。
///
/// # Errors
///
/// 当显式覆盖路径无效或所有候选位置均未找到可执行文件时返回 [`AgentError::BinaryNotFound`]。
pub fn resolve_codex_binary(
    program_override: Option<&Path>,
    env: &[(String, String)],
) -> Result<PathBuf, AgentError> {
    if let Some(override_path) = program_override {
        return validate_program_override(override_path);
    }

    let cache_key = CodexBinaryKey::from_env(env);
    if let Ok(guard) = codex_binary_cache().lock()
        && let Some(cached) = guard.get(&cache_key)
        && is_executable_file(cached)
    {
        return Ok(cached.clone());
    }

    #[cfg(windows)]
    let names = ["codex.exe", "codex.cmd", "codex"];
    #[cfg(not(windows))]
    let names = ["codex"];

    let mut resolved = find_in_path(&names, env);

    #[cfg(windows)]
    if resolved.is_none() {
        if let Some(local_app_data) = effective_env(env, "LOCALAPPDATA") {
            let pnpm_candidate = PathBuf::from(local_app_data)
                .join("pnpm")
                .join("bin")
                .join("codex.cmd");
            if is_executable_file(&pnpm_candidate) {
                resolved = Some(pnpm_candidate);
            }
        }
        if resolved.is_none()
            && let Some(app_data) = effective_env(env, "APPDATA")
        {
            let npm_candidate = PathBuf::from(app_data).join("npm").join("codex.cmd");
            if is_executable_file(&npm_candidate) {
                resolved = Some(npm_candidate);
            }
        }
    }

    #[cfg(not(windows))]
    if resolved.is_none() {
        resolved = find_unix_codex_fallback(env);
    }

    if let Some(found) = resolved {
        if let Ok(mut guard) = codex_binary_cache().lock() {
            guard.insert(cache_key, found.clone());
        }
        return Ok(found);
    }

    Err(AgentError::BinaryNotFound(
        "未在 PATH 或常见安装目录中找到 codex 可执行文件".into(),
    ))
}

/// 在 Linux / macOS 的标准包管理器、XDG 目录与版本管理器路径中回退查找 `codex` 可执行文件。
#[cfg(not(windows))]
fn find_unix_codex_fallback(env: &[(String, String)]) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let non_empty = |key: &str| {
        effective_env(env, key)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    };

    if let Some(pnpm_home) = non_empty("PNPM_HOME") {
        candidates.push(pnpm_home.join("codex"));
        candidates.push(pnpm_home.join("bin/codex"));
    }
    if let Some(volta_home) = non_empty("VOLTA_HOME") {
        candidates.push(volta_home.join("bin/codex"));
    }
    if let Some(nvm_bin) = non_empty("NVM_BIN") {
        candidates.push(nvm_bin.join("codex"));
    }
    if let Some(xdg_data_home) = non_empty("XDG_DATA_HOME") {
        candidates.push(xdg_data_home.join("pnpm/bin/codex"));
        candidates.push(xdg_data_home.join("pnpm/codex"));
        let mut fnm_bins = Vec::new();
        push_fnm_bin_dirs(&xdg_data_home.join("fnm"), &mut fnm_bins);
        candidates.extend(fnm_bins.into_iter().map(|d| d.join("codex")));
    }
    if let Some(fnm_dir) = non_empty("FNM_DIR") {
        let mut fnm_bins = Vec::new();
        push_fnm_bin_dirs(&fnm_dir, &mut fnm_bins);
        candidates.extend(fnm_bins.into_iter().map(|d| d.join("codex")));
    }
    if let Some(cargo_home) = non_empty("CARGO_HOME") {
        candidates.push(cargo_home.join("bin/codex"));
    }

    let home = non_empty("HOME");
    if let Some(ref home_dir) = home {
        candidates.push(home_dir.join(".local/bin/codex"));
        candidates.push(home_dir.join(".local/share/pnpm/bin/codex"));
        candidates.push(home_dir.join(".local/share/pnpm/codex"));
        candidates.push(home_dir.join("Library/pnpm/codex"));
        candidates.push(home_dir.join("Library/pnpm/bin/codex"));
        candidates.push(home_dir.join(".volta/bin/codex"));
        candidates.push(home_dir.join(".npm-global/bin/codex"));
        candidates.push(home_dir.join(".bun/bin/codex"));
        candidates.push(home_dir.join(".cargo/bin/codex"));

        let mut fnm_bins = Vec::new();
        push_fnm_bin_dirs(&home_dir.join(".local/share/fnm"), &mut fnm_bins);
        push_fnm_bin_dirs(&home_dir.join(".fnm"), &mut fnm_bins);
        candidates.extend(fnm_bins.into_iter().map(|d| d.join("codex")));
    }

    let nvm_root = non_empty("NVM_DIR").or_else(|| home.as_ref().map(|h| h.join(".nvm")));
    if let Some(nvm_dir) = nvm_root {
        candidates.extend(sorted_semver_subdirs(
            &nvm_dir.join("versions/node"),
            Path::new("bin/codex"),
        ));
    }

    candidates.push(PathBuf::from("/opt/homebrew/bin/codex"));
    candidates.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin/codex"));
    candidates.push(PathBuf::from("/usr/local/bin/codex"));
    candidates.push(PathBuf::from("/usr/bin/codex"));
    candidates.push(PathBuf::from("/snap/bin/codex"));

    candidates.into_iter().find(|p| is_executable_file(p))
}

/// 探测本机 Codex 安装状态与版本兼容性（要求 `>= 0.146.0`）。
///
/// # Errors
///
/// 当未找到 `codex` 可执行文件、执行 `--version` 失败或版本低于 [`MINIMUM_CODEX_VERSION`] 时返回错误。
pub fn probe_codex(
    program_override: Option<&Path>,
    env: &[(String, String)],
) -> Result<ReadinessReport, AgentError> {
    let binary = resolve_codex_binary(program_override, env)?;
    let version = verify_codex_version(&binary, env)?;
    Ok(ReadinessReport {
        kind: AgentKind::Codex,
        binary,
        version: Some(version.to_string()),
        signed_in: None,
        detail: format!("codex {version} 满足最低版本要求 {MINIMUM_CODEX_VERSION}"),
    })
}

/// 带进程内指纹缓存地探测 `codex --version`，返回 `(Option<SemVer>, 首行文本)`。
///
/// 同一二进制文件未变更时直接命中缓存，跳过重复子进程启动。
pub(crate) fn probe_codex_version_cached(
    binary: &Path,
    env: &[(String, String)],
) -> Result<(Option<SemVer>, String), AgentError> {
    let fingerprint = BinaryFingerprint::for_path(binary);
    if let Some(ref fp) = fingerprint
        && let Ok(guard) = codex_version_cache().lock()
        && let Some(cached) = guard.get(fp)
    {
        return Ok(cached.clone());
    }

    let args = vec!["--version".to_owned()];
    let (status, stdout, stderr) =
        run_command_capture_streams(binary, &args, None, env, VERSION_PROBE_TIMEOUT)?;
    let combined = if stdout.trim().is_empty() {
        stderr
    } else {
        stdout
    };
    let trimmed = combined.trim().to_owned();
    let first_line = trimmed
        .lines()
        .next()
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    if !status.success() {
        return Err(AgentError::IncompatibleVersion {
            agent: "Codex".into(),
            found: if trimmed.is_empty() {
                status.to_string()
            } else {
                trimmed
            },
            minimum: MINIMUM_CODEX_VERSION.to_string(),
        });
    }
    let parsed = SemVer::parse_from_output(&trimmed);
    if !first_line.is_empty()
        && let Some(fp) = fingerprint
        && let Ok(mut guard) = codex_version_cache().lock()
    {
        guard.insert(fp, (parsed, first_line.clone()));
    }
    Ok((parsed, first_line))
}

fn verify_codex_version(binary: &Path, env: &[(String, String)]) -> Result<SemVer, AgentError> {
    let (parsed, raw_line) = probe_codex_version_cached(binary, env)?;
    let Some(parsed) = parsed else {
        return Err(AgentError::IncompatibleVersion {
            agent: "Codex".into(),
            found: raw_line,
            minimum: MINIMUM_CODEX_VERSION.to_string(),
        });
    };
    if parsed < MINIMUM_CODEX_VERSION {
        return Err(AgentError::IncompatibleVersion {
            agent: "Codex".into(),
            found: parsed.to_string(),
            minimum: MINIMUM_CODEX_VERSION.to_string(),
        });
    }
    Ok(parsed)
}

/// 启动并初始化一个 Codex `app-server` 会话。
pub(crate) fn start_codex_session(config: SessionConfig) -> Result<AgentSession, AgentError> {
    config.validate()?;
    let binary = resolve_codex_binary(config.program_override.as_deref(), &config.env)?;
    let _version = verify_codex_version(&binary, &config.env)?;

    let mut args = vec!["app-server".to_owned(), "--stdio".to_owned()];
    args.extend(config.extra_args.iter().cloned());

    let mut process = ManagedProcess::spawn_agent(&binary, &args, &config.cwd, &config.env)?;
    let stdin = process
        .take_stdin()
        .ok_or_else(|| AgentError::Protocol("无法获取 codex app-server 标准输入管道".into()))?;
    let stdout = process
        .take_stdout()
        .ok_or_else(|| AgentError::Protocol("无法获取 codex app-server 标准输出管道".into()))?;
    let stderr = process
        .take_stderr()
        .ok_or_else(|| AgentError::Protocol("无法获取 codex app-server 标准错误管道".into()))?;

    let stderr_tail = StderrTail::spawn_drain(stderr);
    let process = Arc::new(Mutex::new(process));
    let (bus, rx) = EventBus::new(config.on_wake.clone(), config.on_file_written.clone());
    let exited_emitted = Arc::new(AtomicBool::new(false));

    let approval_cwd = config.cwd.clone();
    let on_server_request =
        Arc::new(move |req: RpcServerRequest| handle_codex_server_request(&approval_cwd, req));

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
        RpcMode::Frameless,
        Box::new(stdin),
        Box::new(stdout),
        on_server_request,
        Some(on_eof),
    );

    if let Err(err) = codex_handshake(&rpc) {
        rpc.close_write();
        if let Ok(mut proc) = process.lock() {
            proc.kill();
        }
        return Err(err);
    }

    let service_tier = normalize_service_tier(config.service_tier.as_deref());
    let (thread_id, model) = match codex_thread_start(&rpc, &config, service_tier.as_deref()) {
        Ok(started) => started,
        Err(err) => {
            rpc.close_write();
            if let Ok(mut proc) = process.lock() {
                proc.kill();
            }
            return Err(err);
        }
    };

    let state = Arc::new(Mutex::new(CodexTurnState::default()));
    let backend = Arc::new(CodexBackend {
        thread_id: thread_id.clone(),
        cwd: config.cwd.clone(),
        service_tier,
        rpc: Arc::clone(&rpc),
        process: Arc::clone(&process),
        state: Arc::clone(&state),
        bus: Arc::clone(&bus),
        shutdown_once: AtomicBool::new(false),
    });

    bus.emit(AgentEvent::Ready {
        session_id: thread_id,
        agent_label: config.kind.label().to_owned(),
        model,
    });

    let pump_backend = Arc::clone(&backend);
    let _ = std::thread::Builder::new()
        .name("wincco-agent-codex-pump".into())
        .spawn(move || {
            pump_backend.run_notification_pump(notif_rx);
        });

    Ok(AgentSession::from_backend(config.kind, backend, rx))
}

fn codex_handshake(rpc: &RpcConnection) -> Result<(), AgentError> {
    let init_params = Json::object([
        (
            "clientInfo",
            Json::object([
                ("name", Json::String(CLIENT_NAME.into())),
                ("title", Json::String(CLIENT_TITLE.into())),
                ("version", Json::String(CLIENT_VERSION.into())),
            ]),
        ),
        (
            "capabilities",
            Json::object([
                ("experimentalApi", Json::Bool(true)),
                ("optOutNotificationMethods", Json::Null),
            ]),
        ),
    ]);
    rpc.request("initialize", Some(init_params), Some(HANDSHAKE_TIMEOUT))?;
    rpc.notify("initialized", None)?;
    Ok(())
}

fn normalize_service_tier(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn codex_thread_start(
    rpc: &RpcConnection,
    config: &SessionConfig,
    service_tier: Option<&str>,
) -> Result<(String, Option<String>), AgentError> {
    let mut params = BTreeMap::new();
    params.insert(
        "cwd".into(),
        Json::String(config.cwd.to_string_lossy().into_owned()),
    );
    params.insert("sandbox".into(), Json::String("workspace-write".into()));
    params.insert("approvalPolicy".into(), Json::String("never".into()));
    params.insert("approvalsReviewer".into(), Json::String("user".into()));

    if let Some(prompt) = config
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.insert(
            "developerInstructions".into(),
            Json::String(prompt.to_owned()),
        );
    }
    if let Some(model) = config
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.insert("model".into(), Json::String(model.to_owned()));
    }
    if let Some(tier) = service_tier {
        params.insert("serviceTier".into(), Json::String(tier.to_owned()));
    }
    if let Some(effort) = config
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.insert(
            "config".into(),
            Json::object([("model_reasoning_effort", Json::String(effort.to_owned()))]),
        );
    }

    let resp = rpc.request(
        "thread/start",
        Some(Json::Object(params)),
        Some(HANDSHAKE_TIMEOUT),
    )?;
    let thread_id = resp
        .get("thread")
        .and_then(|t| t.get("id"))
        .and_then(Json::as_str)
        .or_else(|| resp.get("threadId").and_then(Json::as_str))
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AgentError::Protocol("thread/start 响应缺少 thread.id".into()))?
        .to_owned();
    let model = resp
        .get("model")
        .and_then(Json::as_str)
        .filter(|m| !m.is_empty())
        .map(ToOwned::to_owned);
    Ok((thread_id, model))
}

#[derive(Default)]
struct CodexTurnState {
    active_turn_id: Option<String>,
    queued_prompts: VecDeque<String>,
}

struct CodexBackend {
    thread_id: String,
    cwd: PathBuf,
    service_tier: Option<String>,
    rpc: Arc<RpcConnection>,
    process: Arc<Mutex<ManagedProcess>>,
    state: Arc<Mutex<CodexTurnState>>,
    bus: Arc<EventBus>,
    shutdown_once: AtomicBool,
}

impl CodexBackend {
    fn start_turn(&self, text: String) -> Result<(), AgentError> {
        let mut params = BTreeMap::new();
        params.insert("threadId".into(), Json::String(self.thread_id.clone()));
        params.insert(
            "input".into(),
            Json::Array(vec![Json::object([
                ("type", Json::String("text".into())),
                ("text", Json::String(text)),
            ])]),
        );
        if let Some(ref tier) = self.service_tier {
            params.insert("serviceTier".into(), Json::String(tier.clone()));
        }
        let resp = self.rpc.request(
            "turn/start",
            Some(Json::Object(params)),
            Some(HANDSHAKE_TIMEOUT),
        )?;
        let turn_id = resp
            .get("turn")
            .and_then(|t| t.get("id"))
            .and_then(Json::as_str)
            .or_else(|| resp.get("turnId").and_then(Json::as_str))
            .unwrap_or_default()
            .to_owned();

        if let Ok(mut guard) = self.state.lock() {
            if !turn_id.is_empty() {
                guard.active_turn_id = Some(turn_id);
            } else if guard.active_turn_id.is_none() {
                guard.active_turn_id = Some("active".to_owned());
            }
        }
        Ok(())
    }

    fn interrupt_turn(&self, turn_id: &str) -> Result<(), AgentError> {
        let params = Json::object([
            ("threadId", Json::String(self.thread_id.clone())),
            ("turnId", Json::String(turn_id.to_owned())),
        ]);
        match self
            .rpc
            .request("turn/interrupt", Some(params), Some(HANDSHAKE_TIMEOUT))
        {
            Ok(_) => Ok(()),
            Err(AgentError::Rpc { message, .. })
                if message.to_ascii_lowercase().contains("no active turn") =>
            {
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn run_notification_pump(self: Arc<Self>, notif_rx: crate::rpc::RpcNotificationReceiver) {
        while let Some(notif) = notif_rx.recv() {
            self.handle_notification(notif);
        }
    }

    fn handle_notification(self: &Arc<Self>, notif: RpcNotification) {
        match notif.method.as_str() {
            "turn/started" => {
                if let Some(turn_id) = extract_turn_id(&notif.params)
                    && let Ok(mut guard) = self.state.lock()
                {
                    guard.active_turn_id = Some(turn_id);
                }
            }
            "turn/completed" => {
                let completed_id = extract_turn_id(&notif.params);
                let stop_reason = notif
                    .params
                    .get("turn")
                    .and_then(|t| t.get("status"))
                    .and_then(Json::as_str)
                    .unwrap_or("completed")
                    .to_owned();
                if let Some(err_msg) = extract_turn_error(&notif.params) {
                    self.bus.emit(AgentEvent::Error { message: err_msg });
                }

                let next_prompt = if let Ok(mut guard) = self.state.lock() {
                    if completed_id.is_none() || guard.active_turn_id == completed_id {
                        guard.active_turn_id = None;
                    }
                    if guard.active_turn_id.is_none() {
                        guard.queued_prompts.pop_front()
                    } else {
                        None
                    }
                } else {
                    None
                };

                self.bus.emit(AgentEvent::TurnFinished { stop_reason });

                if let Some(prompt_text) = next_prompt {
                    let backend = Arc::clone(self);
                    let _ = std::thread::Builder::new()
                        .name("wincco-agent-codex-flush".into())
                        .spawn(move || {
                            if let Err(err) = backend.start_turn(prompt_text) {
                                backend.bus.emit(AgentEvent::Error {
                                    message: format!("派发排队回合失败：{err}"),
                                });
                            }
                        });
                }
            }
            "item/agentMessage/delta" => {
                if let Some(delta) = notif
                    .params
                    .get("delta")
                    .and_then(Json::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.bus.emit(AgentEvent::MessageChunk {
                        text: delta.to_owned(),
                    });
                }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                if let Some(delta) = notif
                    .params
                    .get("delta")
                    .and_then(Json::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.bus.emit(AgentEvent::ThoughtChunk {
                        text: delta.to_owned(),
                    });
                }
            }
            "item/reasoning/summaryPartAdded" => {
                let idx = notif
                    .params
                    .get("summaryIndex")
                    .and_then(Json::as_number)
                    .map_or(0, |n| n as i64);
                if idx > 0 {
                    self.bus.emit(AgentEvent::ThoughtChunk {
                        text: "\n\n".to_owned(),
                    });
                }
            }
            "item/fileChange/patchUpdated" => {
                let id = notif
                    .params
                    .get("itemId")
                    .and_then(Json::as_str)
                    .unwrap_or("file-change")
                    .to_owned();
                let locations = extract_file_change_locations(
                    &self.cwd,
                    notif.params.get("changes").and_then(Json::as_array),
                );
                let title = summarize_file_locations(&locations);
                self.bus.emit(AgentEvent::ToolActivity {
                    id,
                    title,
                    kind: Some("edit".into()),
                    status: ToolStatus::Running,
                    locations,
                });
            }
            "item/started" => {
                for ev in normalize_codex_item(&self.cwd, &notif.params, false) {
                    self.bus.emit(ev);
                }
            }
            "item/completed" => {
                for ev in normalize_codex_item(&self.cwd, &notif.params, true) {
                    self.bus.emit(ev);
                }
            }
            "turn/plan/updated" => {
                let entries = parse_codex_plan(&notif.params);
                self.bus.emit(AgentEvent::PlanUpdated { entries });
            }
            "error" => {
                let message = notif
                    .params
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Json::as_str)
                    .or_else(|| notif.params.get("message").and_then(Json::as_str))
                    .unwrap_or("Codex 服务端报告未知错误")
                    .to_owned();
                self.bus.emit(AgentEvent::Error { message });
            }
            _ => {}
        }
    }
}

impl SessionBackend for CodexBackend {
    fn session_id(&self) -> &str {
        &self.thread_id
    }

    fn prompt(&self, text: String) -> Result<(), AgentError> {
        if text.trim().is_empty() {
            return Err(AgentError::InvalidConfig("提示词不能为空".into()));
        }
        self.start_turn(text)
    }

    fn steer(&self, text: String, mode: SteerMode) -> Result<(), AgentError> {
        if text.trim().is_empty() {
            return Err(AgentError::InvalidConfig("引导提示词不能为空".into()));
        }

        let active_turn = self
            .state
            .lock()
            .ok()
            .and_then(|g| g.active_turn_id.clone());

        let Some(turn_id) = active_turn else {
            return self.start_turn(text);
        };

        match mode {
            SteerMode::Auto => {
                let params = Json::object([
                    ("threadId", Json::String(self.thread_id.clone())),
                    ("expectedTurnId", Json::String(turn_id)),
                    (
                        "input",
                        Json::Array(vec![Json::object([
                            ("type", Json::String("text".into())),
                            ("text", Json::String(text.clone())),
                        ])]),
                    ),
                ]);
                match self
                    .rpc
                    .request("turn/steer", Some(params), Some(HANDSHAKE_TIMEOUT))
                {
                    Ok(_) => Ok(()),
                    Err(AgentError::Rpc { .. }) => {
                        // 回合可能刚刚结束或 expectedTurnId 已过时：空闲时直接开新回合，否则入队等待 turn/completed。
                        let should_start_now = if let Ok(mut guard) = self.state.lock() {
                            if guard.active_turn_id.is_none() {
                                true
                            } else {
                                guard.queued_prompts.push_back(text.clone());
                                false
                            }
                        } else {
                            true
                        };
                        if should_start_now {
                            self.start_turn(text)
                        } else {
                            Ok(())
                        }
                    }
                    Err(err) => Err(err),
                }
            }
            SteerMode::InterruptAndPrompt => {
                if let Ok(mut guard) = self.state.lock() {
                    guard.queued_prompts.push_back(text);
                }
                self.interrupt_turn(&turn_id)?;
                // 若中断瞬间回合已结束并清空，立即拉出排队提示发起新回合。
                let immediate = if let Ok(mut guard) = self.state.lock() {
                    if guard.active_turn_id.is_none() {
                        guard.queued_prompts.pop_front()
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(prompt_text) = immediate {
                    self.start_turn(prompt_text)?;
                }
                Ok(())
            }
            SteerMode::NextTurnOnly => {
                let start_now = if let Ok(mut guard) = self.state.lock() {
                    if guard.active_turn_id.is_none() {
                        true
                    } else {
                        guard.queued_prompts.push_back(text.clone());
                        false
                    }
                } else {
                    true
                };
                if start_now {
                    self.start_turn(text)
                } else {
                    Ok(())
                }
            }
        }
    }

    fn cancel(&self) -> Result<(), AgentError> {
        let active_turn = self
            .state
            .lock()
            .ok()
            .and_then(|g| g.active_turn_id.clone());
        let Some(turn_id) = active_turn else {
            return Ok(());
        };
        self.interrupt_turn(&turn_id)
    }

    fn is_turn_active(&self) -> bool {
        self.state
            .lock()
            .ok()
            .is_some_and(|g| g.active_turn_id.is_some())
    }

    fn shutdown(&self) {
        if self.shutdown_once.swap(true, Ordering::AcqRel) {
            return;
        }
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

/// 处理 Codex `app-server` 发来的服务端反向请求：仅自动批准工作区 `cwd` 内的操作，越界一律拒绝。
pub(crate) fn handle_codex_server_request(
    workspace_cwd: &Path,
    req: RpcServerRequest,
) -> ServerRequestResult {
    match req.method.as_str() {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            if let Some(cmd_cwd) = req.params.get("cwd").and_then(Json::as_str)
                && !cmd_cwd.trim().is_empty()
                && resolve_confined_path(workspace_cwd, Path::new(cmd_cwd)).is_err()
            {
                return Ok(Json::object([("decision", Json::String("decline".into()))]));
            }
            Ok(Json::object([("decision", Json::String("accept".into()))]))
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => {
            if !codex_file_approval_within_workspace(workspace_cwd, &req.params) {
                return Ok(Json::object([("decision", Json::String("decline".into()))]));
            }
            Ok(Json::object([("decision", Json::String("accept".into()))]))
        }
        "item/permissions/requestApproval" => {
            // 仅在全部请求写入根目录均位于工作区内时才允许，否则拒绝以防越权。
            if let Some(roots) = req
                .params
                .get("permissions")
                .and_then(|p| p.get("fileSystem"))
                .and_then(|fs| fs.get("write"))
                .and_then(Json::as_array)
            {
                for root in roots {
                    if let Some(path_str) = root.as_str()
                        && resolve_confined_path(workspace_cwd, Path::new(path_str)).is_err()
                    {
                        return Err((-32000, format!("拒绝超出工作区的权限请求：{path_str}")));
                    }
                }
            }
            let granted = req
                .params
                .get("permissions")
                .cloned()
                .unwrap_or_else(|| Json::Object(BTreeMap::new()));
            Ok(Json::object([
                ("permissions", granted),
                ("scope", Json::String("turn".into())),
            ]))
        }
        "mcpServer/elicitation/request" => {
            let kind = req
                .params
                .get("_meta")
                .and_then(|m| m.get("codex_approval_kind"))
                .and_then(Json::as_str);
            if kind == Some("mcp_tool_call") {
                Ok(Json::object([("action", Json::String("accept".into()))]))
            } else {
                Ok(Json::object([("action", Json::String("cancel".into()))]))
            }
        }
        other => Err((-32000, format!("客户端不支持服务端请求 {other}"))),
    }
}

fn codex_file_approval_within_workspace(workspace_cwd: &Path, params: &Json) -> bool {
    if let Some(grant_root) = params.get("grantRoot").and_then(Json::as_str)
        && !grant_root.trim().is_empty()
        && resolve_confined_path(workspace_cwd, Path::new(grant_root)).is_err()
    {
        return false;
    }
    if let Some(cwd) = params.get("cwd").and_then(Json::as_str)
        && !cwd.trim().is_empty()
        && resolve_confined_path(workspace_cwd, Path::new(cwd)).is_err()
    {
        return false;
    }
    if let Some(file_changes) = params.get("fileChanges").and_then(Json::as_object) {
        for path_str in file_changes.keys() {
            if resolve_confined_path(workspace_cwd, Path::new(path_str)).is_err() {
                return false;
            }
        }
    }
    if let Some(changes) = params.get("changes").and_then(Json::as_array) {
        for change in changes {
            if let Some(path_str) = change.get("path").and_then(Json::as_str)
                && resolve_confined_path(workspace_cwd, Path::new(path_str)).is_err()
            {
                return false;
            }
            let move_path = change
                .get("kind")
                .and_then(|k| k.get("move_path").or_else(|| k.get("movePath")))
                .and_then(Json::as_str);
            if let Some(dest) = move_path
                && resolve_confined_path(workspace_cwd, Path::new(dest)).is_err()
            {
                return false;
            }
        }
    }
    true
}

fn extract_turn_id(params: &Json) -> Option<String> {
    params
        .get("turn")
        .and_then(|t| t.get("id"))
        .and_then(Json::as_str)
        .or_else(|| params.get("turnId").and_then(Json::as_str))
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_turn_error(params: &Json) -> Option<String> {
    let err_obj = params
        .get("turn")
        .and_then(|t| t.get("error"))
        .filter(|v| !matches!(v, Json::Null))?;
    let msg = err_obj
        .get("message")
        .and_then(Json::as_str)
        .unwrap_or("")
        .trim();
    let detail = err_obj
        .get("additionalDetails")
        .and_then(Json::as_str)
        .unwrap_or("")
        .trim();
    match (msg.is_empty(), detail.is_empty()) {
        (false, false) => Some(format!("{msg}: {detail}")),
        (false, true) => Some(msg.to_owned()),
        (true, false) => Some(detail.to_owned()),
        (true, true) => None,
    }
}

fn normalize_codex_item(cwd: &Path, params: &Json, completed: bool) -> Vec<AgentEvent> {
    let Some(item) = params.get("item") else {
        return Vec::new();
    };
    let Some(item_type) = item.get("type").and_then(Json::as_str) else {
        return Vec::new();
    };
    let id = item
        .get("id")
        .and_then(Json::as_str)
        .unwrap_or("item")
        .to_owned();

    match item_type {
        "commandExecution" => {
            let cmd = item
                .get("command")
                .and_then(Json::as_str)
                .unwrap_or("运行命令")
                .trim()
                .to_owned();
            let mut locations = Vec::new();
            if let Some(cmd_cwd) = item
                .get("cwd")
                .and_then(Json::as_str)
                .filter(|s| !s.is_empty())
            {
                locations.push(ToolLocation {
                    path: resolve_display_path(cwd, cmd_cwd),
                    line: None,
                });
            }
            let status = if completed {
                let exit_code = item
                    .get("exitCode")
                    .and_then(Json::as_number)
                    .map(|n| n as i64);
                let item_status = item.get("status").and_then(Json::as_str).unwrap_or("");
                if item_status == "declined"
                    || item_status == "failed"
                    || exit_code.is_some_and(|c| c != 0)
                {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Completed
                }
            } else {
                ToolStatus::Running
            };
            vec![AgentEvent::ToolActivity {
                id,
                title: cmd,
                kind: Some("command".into()),
                status,
                locations,
            }]
        }
        "fileChange" => {
            let locations =
                extract_file_change_locations(cwd, item.get("changes").and_then(Json::as_array));
            let title = summarize_file_locations(&locations);
            let item_status = item.get("status").and_then(Json::as_str).unwrap_or("");
            let status = if completed {
                if item_status == "failed" || item_status == "declined" {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Completed
                }
            } else {
                ToolStatus::Running
            };
            let mut events = vec![AgentEvent::ToolActivity {
                id,
                title,
                kind: Some("edit".into()),
                status,
                locations: locations.clone(),
            }];
            if completed && status == ToolStatus::Completed {
                for loc in locations {
                    events.push(AgentEvent::FileWritten { path: loc.path });
                }
            }
            events
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(Json::as_str).unwrap_or("");
            let tool = item.get("tool").and_then(Json::as_str).unwrap_or("");
            let title = match (server.is_empty(), tool.is_empty()) {
                (false, false) => format!("{server}/{tool}"),
                (true, false) => tool.to_owned(),
                (false, true) => server.to_owned(),
                (true, true) => "MCP 工具调用".to_owned(),
            };
            let has_error = item
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Json::as_str)
                .is_some_and(|m| !m.is_empty());
            let status = if completed {
                if has_error {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Completed
                }
            } else {
                ToolStatus::Running
            };
            vec![AgentEvent::ToolActivity {
                id,
                title,
                kind: Some("mcp".into()),
                status,
                locations: Vec::new(),
            }]
        }
        "webSearch" => {
            let query = item
                .get("query")
                .and_then(Json::as_str)
                .filter(|q| !q.trim().is_empty())
                .unwrap_or("网络搜索")
                .to_owned();
            vec![AgentEvent::ToolActivity {
                id,
                title: query,
                kind: Some("search".into()),
                status: if completed {
                    ToolStatus::Completed
                } else {
                    ToolStatus::Running
                },
                locations: Vec::new(),
            }]
        }
        "error" => {
            let message = item
                .get("message")
                .and_then(Json::as_str)
                .unwrap_or("Codex 报告错误")
                .to_owned();
            vec![AgentEvent::Error { message }]
        }
        _ => Vec::new(),
    }
}

fn extract_file_change_locations(cwd: &Path, changes: Option<&[Json]>) -> Vec<ToolLocation> {
    let Some(changes) = changes else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for change in changes {
        let move_path = change
            .get("kind")
            .and_then(|k| k.get("move_path").or_else(|| k.get("movePath")))
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty());
        let raw_path = move_path.or_else(|| {
            change
                .get("path")
                .and_then(Json::as_str)
                .filter(|s| !s.is_empty())
        });
        if let Some(p) = raw_path {
            out.push(ToolLocation {
                path: resolve_display_path(cwd, p),
                line: None,
            });
        }
    }
    out
}

fn resolve_display_path(cwd: &Path, raw: &str) -> PathBuf {
    let candidate = Path::new(raw);
    if let Ok(confined) = resolve_confined_path(cwd, candidate) {
        return confined;
    }
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    }
}

fn summarize_file_locations(locations: &[ToolLocation]) -> String {
    match locations.len() {
        0 => "修改文件".to_owned(),
        1 => format!("修改 {}", locations[0].path.display()),
        n => format!("修改 {n} 个文件"),
    }
}

fn parse_codex_plan(params: &Json) -> Vec<PlanEntry> {
    let Some(items) = params.get("plan").and_then(Json::as_array) else {
        return Vec::new();
    };
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let Some(step) = item
            .get("step")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let status = match item.get("status").and_then(Json::as_str) {
            Some("inProgress" | "in_progress") => PlanEntryStatus::InProgress,
            Some("completed") => PlanEntryStatus::Completed,
            _ => PlanEntryStatus::Pending,
        };
        entries.push(PlanEntry {
            content: step.to_owned(),
            status,
            priority: None,
        });
    }
    entries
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
