//! `wincco-agent` 的确定性单元测试与跨平台（Windows `.cmd` / Unix POSIX 脚本）模拟服务器端到端测试。

#[cfg(unix)]
mod unix;

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use winc_config::Json;

use crate::AgentSession;
#[cfg(windows)]
use crate::PlanEntryStatus;
#[cfg(windows)]
use crate::agy::probe_agy_signed_in;
use crate::agy::{
    DISABLE_WORKSPACE_TRUST_ENV, cli_launch_args, handle_acp_permission, resolve_agy_launch,
    split_model_variant,
};
use crate::codex::{handle_codex_server_request, resolve_codex_binary};
use crate::rpc::{RpcConnection, RpcMode, RpcServerRequest};
#[cfg(windows)]
use crate::transport::ManagedProcess;
use crate::transport::{SemVer, resolve_confined_path};
use crate::types::{AgentError, AgentEvent, AgentKind, SessionConfig};
#[cfg(windows)]
use crate::types::{SteerMode, ToolStatus};

/// 线程安全的内存字节管道，用于在不启动外部进程的情况下测试 `RpcConnection`。
struct MemoryPipeState {
    buf: VecDeque<u8>,
    closed: bool,
}

#[derive(Clone)]
struct MemoryPipe {
    state: Arc<(Mutex<MemoryPipeState>, Condvar)>,
}

impl MemoryPipe {
    fn pair() -> (MemoryPipeWriter, MemoryPipeReader) {
        let state = Arc::new((
            Mutex::new(MemoryPipeState {
                buf: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        (
            MemoryPipeWriter {
                pipe: Self {
                    state: Arc::clone(&state),
                },
            },
            MemoryPipeReader {
                pipe: Self { state },
            },
        )
    }
}

struct MemoryPipeWriter {
    pipe: MemoryPipe,
}

impl Write for MemoryPipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (lock, cv) = &*self.pipe.state;
        let mut guard = lock.lock().expect("pipe lock");
        if guard.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"));
        }
        guard.buf.extend(buf);
        cv.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for MemoryPipeWriter {
    fn drop(&mut self) {
        let (lock, cv) = &*self.pipe.state;
        if let Ok(mut guard) = lock.lock() {
            guard.closed = true;
            cv.notify_all();
        }
    }
}

struct MemoryPipeReader {
    pipe: MemoryPipe,
}

impl Read for MemoryPipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let (lock, cv) = &*self.pipe.state;
        let mut guard = lock.lock().expect("pipe lock");
        loop {
            if !guard.buf.is_empty() {
                let n = out.len().min(guard.buf.len());
                for byte in out.iter_mut().take(n) {
                    *byte = guard.buf.pop_front().expect("non-empty");
                }
                return Ok(n);
            }
            if guard.closed {
                return Ok(0);
            }
            guard = cv.wait(guard).expect("pipe condvar");
        }
    }
}

/// 临时测试目录，离开作用域后自动清理。
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wincco-agent-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn rpc_frameless_correlation_concurrent_approval_and_notification_burst() {
    let (client_w, server_r) = MemoryPipe::pair();
    let (server_w, client_r) = MemoryPipe::pair();

    let server_req_seen = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&server_req_seen);
    let handler = Arc::new(move |req: RpcServerRequest| {
        seen_clone.fetch_add(1, Ordering::SeqCst);
        assert_eq!(req.method, "item/fileChange/requestApproval");
        // 模拟审批处理存在微小延迟，验证不会阻塞读循环接收后续帧。
        std::thread::sleep(Duration::from_millis(15));
        Ok(Json::object([("decision", Json::String("accept".into()))]))
    });

    let (conn, notif_rx) = RpcConnection::start(
        RpcMode::Frameless,
        Box::new(client_w),
        Box::new(client_r),
        handler,
        None,
    );

    let server_thread = std::thread::spawn(move || {
        let mut br = BufReader::new(server_r);
        let mut sw = server_w;

        // 1. 读取客户端发出的无 jsonrpc 字段请求。
        let mut line = String::new();
        br.read_line(&mut line).expect("read client request");
        let parsed = Json::parse(line.trim()).expect("valid json");
        assert!(
            parsed.get("jsonrpc").is_none(),
            "Frameless 模式不应发送 jsonrpc 字段：{line}"
        );
        let req_id = parsed.get("id").and_then(Json::as_number).expect("id") as i64;
        assert_eq!(
            parsed.get("method").and_then(Json::as_str),
            Some("turn/start")
        );

        // 2. 在回复前注入 200 条通知突发 + 一条服务端审批请求，验证不会死锁。
        for i in 0..100 {
            let notif = format!(
                "{{\"method\":\"item/agentMessage/delta\",\"params\":{{\"delta\":\"chunk-{i}\"}}}}\n"
            );
            sw.write_all(notif.as_bytes()).expect("write notif");
        }
        sw.write_all(
            b"{\"id\":99,\"method\":\"item/fileChange/requestApproval\",\"params\":{\"itemId\":\"fc-1\"}}\n",
        )
        .expect("write server request");
        for i in 100..200 {
            let notif = format!(
                "{{\"method\":\"item/agentMessage/delta\",\"params\":{{\"delta\":\"chunk-{i}\"}}}}\n"
            );
            sw.write_all(notif.as_bytes()).expect("write notif");
        }
        sw.flush().expect("flush burst");

        // 3. 等待客户端异步回传审批结果（也应无 jsonrpc 字段）。
        let mut reply_line = String::new();
        br.read_line(&mut reply_line).expect("read approval reply");
        let reply = Json::parse(reply_line.trim()).expect("valid reply json");
        assert!(reply.get("jsonrpc").is_none());
        assert_eq!(reply.get("id").and_then(Json::as_number), Some(99.0));
        assert_eq!(
            reply
                .get("result")
                .and_then(|r| r.get("decision"))
                .and_then(Json::as_str),
            Some("accept")
        );

        // 4. 回复客户端最初的 turn/start 请求。
        let resp = format!("{{\"id\":{req_id},\"result\":{{\"turn\":{{\"id\":\"t-1\"}}}}}}\n");
        sw.write_all(resp.as_bytes()).expect("write response");
        sw.flush().expect("flush response");
    });

    let result = conn
        .request(
            "turn/start",
            Some(Json::object([("threadId", Json::String("th-1".into()))])),
            Some(Duration::from_secs(5)),
        )
        .expect("turn/start should correlate");
    assert_eq!(
        result
            .get("turn")
            .and_then(|t| t.get("id"))
            .and_then(Json::as_str),
        Some("t-1")
    );
    assert_eq!(server_req_seen.load(Ordering::SeqCst), 1);

    // 验证 200 条通知按严格顺序全部到达且未丢失。
    for i in 0..200 {
        let n = notif_rx.recv().expect("notification should arrive");
        assert_eq!(n.method, "item/agentMessage/delta");
        assert_eq!(
            n.params.get("delta").and_then(Json::as_str),
            Some(format!("chunk-{i}").as_str())
        );
    }

    conn.close_write();
    server_thread.join().expect("server thread join");
}

#[test]
fn rpc_unblocks_pending_requests_on_clean_eof_and_survives_malformed_frames() {
    let (client_w, server_r) = MemoryPipe::pair();
    let (server_w, client_r) = MemoryPipe::pair();

    let eof_called = Arc::new(AtomicUsize::new(0));
    let eof_clone = Arc::clone(&eof_called);
    let (conn, _notif_rx) = RpcConnection::start(
        RpcMode::JsonRpc2,
        Box::new(client_w),
        Box::new(client_r),
        Arc::new(|_| Err((-32601, "unused".into()))),
        Some(Arc::new(move |_| {
            eof_clone.fetch_add(1, Ordering::SeqCst);
        })),
    );

    let server_thread = std::thread::spawn(move || {
        let mut br = BufReader::new(server_r);
        let mut sw = server_w;

        // 第一个请求：先发坏帧和空行，再发合法 JSON-RPC 2.0 响应。
        let mut line = String::new();
        br.read_line(&mut line).expect("read req 1");
        let parsed = Json::parse(line.trim()).expect("json req 1");
        assert_eq!(parsed.get("jsonrpc").and_then(Json::as_str), Some("2.0"));
        sw.write_all(
            b"\r\nnot-valid-json\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\r\n",
        )
        .expect("write resp 1");
        sw.flush().expect("flush 1");

        // 第二个请求：读到后直接关闭 stdout（模拟子进程突然退出），不回复。
        line.clear();
        br.read_line(&mut line).expect("read req 2");
        drop(sw);
    });

    let res1 = conn
        .request("ping", None, Some(Duration::from_secs(3)))
        .expect("req 1 should survive malformed frame");
    assert_eq!(res1.get("ok").and_then(Json::as_bool), Some(true));

    let err2 = conn
        .request("hang", None, Some(Duration::from_secs(5)))
        .expect_err("req 2 must unblock immediately on EOF");
    assert!(
        matches!(err2, AgentError::Closed(_)),
        "EOF 应返回 AgentError::Closed，实际为：{err2:?}"
    );

    server_thread.join().expect("server thread join");
    // 等待 EOF 回调完成。
    let deadline = Instant::now() + Duration::from_secs(1);
    while eof_called.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(eof_called.load(Ordering::SeqCst), 1);
}

#[test]
fn config_validation_binary_override_and_helper_parsers() {
    // 相对 cwd 必须直接拒绝。
    let rel_cfg = SessionConfig::new(AgentKind::Codex, PathBuf::from("relative/workspace"));
    assert!(matches!(
        rel_cfg.validate(),
        Err(AgentError::InvalidConfig(_))
    ));

    // service_tier 含换行或控制字符必须拒绝；合法值应通过校验。
    let dir = TempDir::new("validate-tier");
    let mut bad_tier_cfg = SessionConfig::new(AgentKind::Codex, dir.path().to_path_buf());
    bad_tier_cfg.service_tier = Some("priority\ninjected".into());
    assert!(matches!(
        bad_tier_cfg.validate(),
        Err(AgentError::InvalidConfig(_))
    ));
    bad_tier_cfg.service_tier = Some("priority".into());
    assert!(bad_tier_cfg.validate().is_ok());

    // 显式 program_override 指向不存在文件必须直接报错，绝不静默回退到 PATH。
    let missing = PathBuf::from("C:/nonexistent-winc-agent-binary-99999.exe");
    assert!(matches!(
        resolve_codex_binary(Some(&missing), &[]),
        Err(AgentError::BinaryNotFound(_))
    ));
    assert!(matches!(
        resolve_agy_launch(Some(&missing), &[]),
        Err(AgentError::BinaryNotFound(_))
    ));

    // SemVer 解析测试。
    assert_eq!(
        SemVer::parse_from_output("codex-cli 0.177.1\n"),
        Some(SemVer::new(0, 177, 1))
    );
    assert_eq!(
        SemVer::parse_from_output("v1.5.30-beta.1"),
        Some(SemVer::new(1, 5, 30))
    );
    assert_eq!(SemVer::parse_from_output("no version here"), None);

    // 模型变体拆分测试。
    assert_eq!(
        split_model_variant("gemini-3.8-flash-high"),
        Some(("gemini-3.8-flash", "high"))
    );
    assert_eq!(
        split_model_variant("gemini-3.8-pro-xhigh"),
        Some(("gemini-3.8-pro", "xhigh"))
    );
    assert_eq!(
        split_model_variant("gemini-3.8-flash-minimal"),
        Some(("gemini-3.8-flash", "minimal"))
    );
    assert_eq!(split_model_variant("gpt-5.4"), None);
    assert_eq!(split_model_variant("-high"), None);

    // `agy acp` 命令行参数透传 GEMINI_HOME -> --gemini-dir。
    let args = cli_launch_args(&[("GEMINI_HOME".into(), "D:/custom-gemini".into())]);
    assert_eq!(
        args,
        vec![
            "acp",
            "--app-data-dir",
            "antigravity-acp",
            "--gemini-dir",
            "D:/custom-gemini"
        ]
    );
}

#[test]
fn path_confinement_and_approval_policies_reject_workspace_escapes() {
    let dir = TempDir::new("confine");
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).expect("create src");

    // 合法路径：已存在子目录、尚未创建的新文件、工作区内绝对路径。
    let ok_rel = resolve_confined_path(root, Path::new("src/new_dir/hello.rs"))
        .expect("nested new file inside cwd should be allowed");
    assert!(ok_rel.ends_with(Path::new("src").join("new_dir").join("hello.rs")));

    let ok_abs = resolve_confined_path(root, &root.join("src").join("lib.rs"))
        .expect("absolute file inside cwd should be allowed");
    assert!(ok_abs.ends_with(Path::new("src").join("lib.rs")));

    // 越界路径：相对 `..` 逃逸、父目录绝对路径。
    assert!(resolve_confined_path(root, Path::new("../outside.txt")).is_err());
    if let Some(parent) = root.parent() {
        assert!(resolve_confined_path(root, &parent.join("outside.txt")).is_err());
    }

    // Codex 反向审批策略：工作区内批准，越界一律拒绝，未建模请求返回 RPC 错误。
    let ok_cmd = handle_codex_server_request(
        root,
        RpcServerRequest {
            id: Json::Number(1.0),
            method: "item/commandExecution/requestApproval".into(),
            params: Json::object([(
                "cwd",
                Json::String(root.join("src").to_string_lossy().into_owned()),
            )]),
        },
    )
    .expect("ok cmd approval");
    assert_eq!(
        ok_cmd.get("decision").and_then(Json::as_str),
        Some("accept")
    );

    let bad_file = handle_codex_server_request(
        root,
        RpcServerRequest {
            id: Json::Number(2.0),
            method: "item/fileChange/requestApproval".into(),
            params: Json::object([("grantRoot", Json::String("../escape".into()))]),
        },
    )
    .expect("declined file approval");
    assert_eq!(
        bad_file.get("decision").and_then(Json::as_str),
        Some("decline")
    );

    let unknown = handle_codex_server_request(
        root,
        RpcServerRequest {
            id: Json::Number(3.0),
            method: "item/tool/call".into(),
            params: Json::Null,
        },
    );
    assert!(unknown.is_err());

    // ACP 权限策略：即使 allow_always 排在前面，也绝不选 allow_always，只选 allow_once；越界则选 reject_once。
    let options = Json::Array(vec![
        Json::object([
            ("optionId", Json::String("opt-always".into())),
            ("kind", Json::String("allow_always".into())),
        ]),
        Json::object([
            ("optionId", Json::String("opt-once".into())),
            ("kind", Json::String("allow_once".into())),
        ]),
        Json::object([
            ("optionId", Json::String("opt-reject".into())),
            ("kind", Json::String("reject_once".into())),
        ]),
    ]);
    let inside_perm = handle_acp_permission(
        root,
        &Json::object([
            ("options", options.clone()),
            (
                "toolCall",
                Json::object([(
                    "locations",
                    Json::Array(vec![Json::object([(
                        "path",
                        Json::String("src/main.rs".into()),
                    )])]),
                )]),
            ),
        ]),
    );
    assert_eq!(
        inside_perm
            .get("outcome")
            .and_then(|o| o.get("optionId"))
            .and_then(Json::as_str),
        Some("opt-once")
    );

    let outside_perm = handle_acp_permission(
        root,
        &Json::object([
            ("options", options),
            (
                "toolCall",
                Json::object([(
                    "locations",
                    Json::Array(vec![Json::object([(
                        "path",
                        Json::String("../secret.txt".into()),
                    )])]),
                )]),
            ),
        ]),
    );
    assert_eq!(
        outside_perm
            .get("outcome")
            .and_then(|o| o.get("optionId"))
            .and_then(Json::as_str),
        Some("opt-reject")
    );
}

/// 等待直到在会话事件流中收到满足断言的事件（带超时）。
fn wait_for_event(
    session: &AgentSession,
    timeout: Duration,
    collected: &mut Vec<AgentEvent>,
    mut predicate: impl FnMut(&AgentEvent) -> bool,
) -> AgentEvent {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Some(ev) = session.recv_timeout(remaining.min(Duration::from_millis(200))) {
            let matched = predicate(&ev);
            collected.push(ev.clone());
            if matched {
                return ev;
            }
        }
    }
    panic!("等待期望事件超时，已收到事件：{collected:#?}");
}

#[cfg(windows)]
#[test]
fn windows_cmd_wrapper_stdio_roundtrip_and_process_tree_kill() {
    let dir = TempDir::new("win-cmd");

    // 1. 测试 `.cmd` 包装脚本的 stdin/stdout 双向 NDJSON 往返。
    let echo_cmd = dir.path().join("echo_ndjson.cmd");
    std::fs::write(&echo_cmd, "@echo off\r\nset /p LINE=\r\necho %LINE%\r\n")
        .expect("write echo cmd");

    let mut proc =
        ManagedProcess::spawn(&echo_cmd, &[], dir.path(), &[]).expect("spawn .cmd wrapper");
    let mut stdin = proc.take_stdin().expect("stdin");
    let stdout = proc.take_stdout().expect("stdout");
    stdin
        .write_all(b"{\"hello\":\"windows-cmd\"}\n")
        .expect("write stdin");
    stdin.flush().expect("flush stdin");
    drop(stdin);

    let mut br = BufReader::new(stdout);
    let mut reply = String::new();
    br.read_line(&mut reply).expect("read stdout");
    assert_eq!(reply.trim(), "{\"hello\":\"windows-cmd\"}");
    let exit = proc.wait().expect("wait echo cmd");
    assert!(exit.success);

    // 2. 测试 `.cmd` 派生孙进程（PowerShell 睡眠进程）时，`kill()` 能连同整棵进程树一起清理。
    let pid_file = dir.path().join("grandchild.pid");
    let tree_ps1 = dir.path().join("spawn_tree.ps1");
    let tree_cmd = dir.path().join("spawn_tree.cmd");
    std::fs::write(
        &tree_ps1,
        format!(
            "$p = Start-Process -FilePath 'powershell.exe' -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 60' -WindowStyle Hidden -PassThru\r\n\
             [System.IO.File]::WriteAllText('{}', $p.Id.ToString())\r\n\
             [Console]::Out.WriteLine('READY')\r\n\
             [Console]::Out.Flush()\r\n\
             Start-Sleep -Seconds 60\r\n",
            pid_file.to_string_lossy().replace('\'', "''")
        ),
    )
    .expect("write tree ps1");
    std::fs::write(
        &tree_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0spawn_tree.ps1\"\r\n",
    )
    .expect("write tree cmd");

    let mut tree_proc =
        ManagedProcess::spawn(&tree_cmd, &[], dir.path(), &[]).expect("spawn tree cmd");
    let _pid = tree_proc.pid();
    let tree_stdout = tree_proc.take_stdout().expect("tree stdout");
    let mut tree_br = BufReader::new(tree_stdout);
    let mut ready_line = String::new();
    tree_br.read_line(&mut ready_line).expect("read ready");
    assert_eq!(ready_line.trim(), "READY");

    let grandchild_pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("read grandchild pid")
        .trim()
        .parse()
        .expect("parse pid");

    tree_proc.kill();
    let _ = tree_proc.wait();

    // 验证孙进程已被 JobObject / taskkill /T /F 彻底结束，无孤儿残留。
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut gone = false;
    while Instant::now() < deadline {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {grandchild_pid}"), "/NH"])
            .output()
            .expect("tasklist");
        let text = String::from_utf8_lossy(&out.stdout);
        if !text.contains(&grandchild_pid.to_string()) {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        gone,
        "孙进程 PID {grandchild_pid} 在 kill() 后仍存活，疑似发生进程泄漏"
    );
}

#[cfg(windows)]
#[test]
fn codex_app_server_full_session_turn_steer_approvals_and_file_written() {
    let dir = TempDir::new("codex-e2e");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let record_file = dir.path().join("codex-records.jsonl");

    let mock_ps1 = dir.path().join("mock_codex.ps1");
    let mock_cmd = dir.path().join("mock_codex.cmd");

    let ps_script = format!(
        r#"
$ErrorActionPreference = 'Stop'
if ($args.Count -gt 0 -and $args[0] -eq '--version') {{
    [Console]::Out.WriteLine('codex-cli 0.177.1')
    exit 0
}}
$recordPath = '{record}'
function Record($obj) {{
    $line = ($obj | ConvertTo-Json -Compress -Depth 10)
    [System.IO.File]::AppendAllText($recordPath, $line + "`n")
}}
function Send($obj) {{
    $line = ($obj | ConvertTo-Json -Compress -Depth 10)
    [Console]::Out.WriteLine($line)
    [Console]::Out.Flush()
}}

$turnSeq = 0
$activeTurn = $null

while ($true) {{
    $raw = [Console]::In.ReadLine()
    if ($null -eq $raw) {{ break }}
    if ([string]::IsNullOrWhiteSpace($raw)) {{ continue }}
    $msg = $raw | ConvertFrom-Json
    $hasJsonRpc = $null -ne $msg.PSObject.Properties['jsonrpc']
    Record @{{ received = $msg; hasJsonRpc = $hasJsonRpc }}

    $method = $msg.method
    $id = $msg.id

    if ($method -eq 'initialize') {{
        Send @{{ id = $id; result = @{{ userAgent = 'mock-codex' }} }}
    }} elseif ($method -eq 'initialized') {{
        # no reply
    }} elseif ($method -eq 'thread/start') {{
        Send @{{ id = $id; result = @{{ thread = @{{ id = 'thr-42' }}; model = 'gpt-5.4'; reasoningEffort = 'high' }} }}
    }} elseif ($method -eq 'turn/start') {{
        $turnSeq++
        $turnId = "turn-$turnSeq"
        $activeTurn = $turnId
        Send @{{ id = $id; result = @{{ turn = @{{ id = $turnId }} }} }}
        Send @{{ method = 'turn/started'; params = @{{ threadId = 'thr-42'; turn = @{{ id = $turnId }} }} }}

        if ($turnSeq -eq 1) {{
            Send @{{ method = 'item/reasoning/summaryTextDelta'; params = @{{ turnId = $turnId; itemId = 'rs-1'; delta = 'Analyzing workspace' }} }}
            Send @{{ method = 'item/agentMessage/delta'; params = @{{ turnId = $turnId; itemId = 'msg-1'; delta = 'Working on task...' }} }}
            Send @{{ method = 'turn/plan/updated'; params = @{{ turnId = $turnId; plan = @(@{{ step = 'Edit src/main.rs'; status = 'inProgress' }}) }} }}

            # 1) confined approval request -> expect accept
            Send @{{ id = 501; method = 'item/fileChange/requestApproval'; params = @{{ threadId = 'thr-42'; turnId = $turnId; itemId = 'fc-1'; grantRoot = 'src' }} }}
            $r1 = ([Console]::In.ReadLine() | ConvertFrom-Json)
            Record @{{ approvalReply1 = $r1 }}

            # 2) escaping approval request -> expect decline
            Send @{{ id = 502; method = 'item/fileChange/requestApproval'; params = @{{ threadId = 'thr-42'; turnId = $turnId; itemId = 'fc-2'; grantRoot = '..\outside' }} }}
            $r2 = ([Console]::In.ReadLine() | ConvertFrom-Json)
            Record @{{ approvalReply2 = $r2 }}

            # Emit fileChange completed -> client emits ToolActivity + FileWritten
            Send @{{ method = 'item/completed'; params = @{{ threadId = 'thr-42'; turnId = $turnId; item = @{{ type = 'fileChange'; id = 'fc-1'; status = 'completed'; changes = @(@{{ path = 'src/main.rs'; kind = @{{ type = 'update' }} }}) }} }} }}
            # Keep turn-1 active waiting for turn/steer
        }} elseif ($turnSeq -eq 2) {{
            # Keep turn-2 active waiting for turn/interrupt
            Send @{{ method = 'item/agentMessage/delta'; params = @{{ turnId = $turnId; itemId = 'msg-2'; delta = 'Starting turn 2' }} }}
        }} elseif ($turnSeq -eq 3) {{
            Send @{{ method = 'item/agentMessage/delta'; params = @{{ turnId = $turnId; itemId = 'msg-3'; delta = "Pivoted: $($msg.params.input[0].text)" }} }}
            Send @{{ method = 'turn/completed'; params = @{{ threadId = 'thr-42'; turn = @{{ id = $turnId; status = 'completed' }} }} }}
            $activeTurn = $null
        }}
    }} elseif ($method -eq 'turn/steer') {{
        $expected = $msg.params.expectedTurnId
        $steerText = $msg.params.input[0].text
        Send @{{ id = $id; result = @{{ turnId = $expected }} }}
        Send @{{ method = 'item/agentMessage/delta'; params = @{{ turnId = $expected; itemId = 'msg-1b'; delta = "Steered: $steerText" }} }}
        Send @{{ method = 'turn/completed'; params = @{{ threadId = 'thr-42'; turn = @{{ id = $expected; status = 'completed' }} }} }}
        $activeTurn = $null
    }} elseif ($method -eq 'turn/interrupt') {{
        $t = $msg.params.turnId
        Send @{{ id = $id; result = @{{}} }}
        Send @{{ method = 'turn/completed'; params = @{{ threadId = 'thr-42'; turn = @{{ id = $t; status = 'interrupted' }} }} }}
        $activeTurn = $null
    }}
}}
"#,
        record = record_file.to_string_lossy().replace('\'', "''")
    );
    std::fs::write(&mock_ps1, ps_script).expect("write mock codex ps1");
    std::fs::write(
        &mock_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0mock_codex.ps1\" %*\r\n",
    )
    .expect("write mock codex cmd");

    // 先验证 probe_readiness。
    let report = AgentSession::probe_readiness(&AgentKind::Codex, Some(&mock_cmd), &[])
        .expect("probe_readiness for mock codex");
    assert_eq!(report.version.as_deref(), Some("0.177.1"));

    let wake_count = Arc::new(AtomicUsize::new(0));
    let written_files = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let wake_cb = Arc::clone(&wake_count);
    let written_cb = Arc::clone(&written_files);

    let mut cfg = SessionConfig::new(AgentKind::Codex, workspace.clone());
    cfg.program_override = Some(mock_cmd.clone());
    cfg.system_prompt = Some("Follow workspace rules.".into());
    cfg.model = Some("gpt-5.4".into());
    cfg.effort = Some("high".into());
    cfg.on_wake = Some(Arc::new(move || {
        wake_cb.fetch_add(1, Ordering::SeqCst);
    }));
    cfg.on_file_written = Some(Arc::new(move |p: &Path| {
        written_cb
            .lock()
            .expect("written lock")
            .push(p.to_path_buf());
    }));

    let session = AgentSession::spawn(cfg).expect("spawn codex session");
    assert_eq!(session.session_id(), "thr-42");

    let mut events = Vec::new();
    let ready = wait_for_event(&session, Duration::from_secs(5), &mut events, |e| {
        matches!(e, AgentEvent::Ready { .. })
    });
    assert!(matches!(
        ready,
        AgentEvent::Ready { ref session_id, ref model, .. }
            if session_id == "thr-42" && model.as_deref() == Some("gpt-5.4")
    ));

    // Turn 1: 触发推理、正文、计划、工作区内/外审批及 FileWritten。
    session.prompt("implement feature").expect("prompt turn 1");
    assert!(session.is_turn_active());

    wait_for_event(&session, Duration::from_secs(10), &mut events, |e| {
        matches!(e, AgentEvent::FileWritten { .. })
    });
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ThoughtChunk { text } if text == "Analyzing workspace"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::PlanUpdated { entries }
            if entries.len() == 1 && entries[0].status == PlanEntryStatus::InProgress
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolActivity { kind, status: ToolStatus::Completed, .. }
            if kind.as_deref() == Some("edit")
    )));
    assert!(wake_count.load(Ordering::SeqCst) > 0);
    assert_eq!(written_files.lock().expect("written").len(), 1);

    // 在 Turn 1 仍活跃时执行原生 turn/steer！
    assert!(session.is_turn_active());
    session
        .steer("also add tests", SteerMode::Auto)
        .expect("native turn/steer");

    let finished1 = wait_for_event(&session, Duration::from_secs(10), &mut events, |e| {
        matches!(e, AgentEvent::TurnFinished { .. })
    });
    assert_eq!(
        finished1,
        AgentEvent::TurnFinished {
            stop_reason: "completed".into()
        }
    );
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::MessageChunk { text } if text == "Steered: also add tests"
    )));
    assert!(!session.is_turn_active());

    // Turn 2 -> InterruptAndPrompt -> 自动在中断后派发 Turn 3。
    session.prompt("long task").expect("prompt turn 2");
    wait_for_event(
        &session,
        Duration::from_secs(10),
        &mut events,
        |e| matches!(e, AgentEvent::MessageChunk { text } if text == "Starting turn 2"),
    );
    session
        .steer("pivot now", SteerMode::InterruptAndPrompt)
        .expect("interrupt and prompt");

    wait_for_event(
        &session,
        Duration::from_secs(10),
        &mut events,
        |e| matches!(e, AgentEvent::TurnFinished { stop_reason } if stop_reason == "interrupted"),
    );
    wait_for_event(
        &session,
        Duration::from_secs(10),
        &mut events,
        |e| matches!(e, AgentEvent::MessageChunk { text } if text == "Pivoted: pivot now"),
    );
    wait_for_event(
        &session,
        Duration::from_secs(10),
        &mut events,
        |e| matches!(e, AgentEvent::TurnFinished { stop_reason } if stop_reason == "completed"),
    );

    session.shutdown();

    // 核对底层协议记录：无 jsonrpc 字段、sandbox = workspace-write、审批结果与 turn/steer 均准确无误。
    let recorded = std::fs::read_to_string(&record_file).expect("read codex records");
    assert!(recorded.contains("\"hasJsonRpc\":false"));
    assert!(!recorded.contains("\"hasJsonRpc\":true"));
    assert!(recorded.contains("\"sandbox\":\"workspace-write\""));
    assert!(recorded.contains("\"approvalPolicy\":\"never\""));
    assert!(recorded.contains("\"model_reasoning_effort\":\"high\""));
    assert!(recorded.contains("\"developerInstructions\":\"Follow workspace rules.\""));
    assert!(recorded.contains("\"method\":\"turn/steer\""));
    assert!(recorded.contains("\"expectedTurnId\":\"turn-1\""));
    assert!(
        recorded.contains("\"approvalReply1\":{\"id\":501,\"result\":{\"decision\":\"accept\"}}")
    );
    assert!(
        recorded.contains("\"approvalReply2\":{\"id\":502,\"result\":{\"decision\":\"decline\"}}")
    );
}

#[cfg(windows)]
#[test]
fn agy_acp_full_session_preamble_variant_permissions_fs_and_native_steer() {
    let dir = TempDir::new("agy-e2e");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let record_file = dir.path().join("agy-records.jsonl");

    let mock_ps1 = dir.path().join("mock_agy.ps1");
    let mock_cmd = dir.path().join("mock_agy.cmd");

    let ps_script = format!(
        r#"
$ErrorActionPreference = 'Stop'
if ($args.Count -gt 0 -and $args[0] -eq '--version') {{
    [Console]::Out.WriteLine('1.5.30')
    exit 0
}}
if ($args.Count -gt 0 -and $args[0] -eq 'models') {{
    [Console]::Out.WriteLine('gemini-3.8-flash')
    exit 0
}}
$recordPath = '{record}'
function Record($obj) {{
    $line = ($obj | ConvertTo-Json -Compress -Depth 12)
    [System.IO.File]::AppendAllText($recordPath, $line + "`n")
}}
function Send($obj) {{
    $line = ($obj | ConvertTo-Json -Compress -Depth 12)
    [Console]::Out.WriteLine($line)
    [Console]::Out.Flush()
}}

Record @{{
    launchArgs = @($args)
    disableTrust = $env:AGY_ACP_DISABLE_WORKSPACE_TRUST
}}

$firstPromptId = $null
$promptCount = 0

while ($true) {{
    $raw = [Console]::In.ReadLine()
    if ($null -eq $raw) {{ break }}
    if ([string]::IsNullOrWhiteSpace($raw)) {{ continue }}
    $msg = $raw | ConvertFrom-Json
    Record @{{ received = $msg }}

    $method = $msg.method
    $id = $msg.id

    if ($method -eq 'initialize') {{
        Send @{{
            jsonrpc = '2.0'
            id = $id
            result = @{{
                protocolVersion = 1
                agentInfo = @{{ name = 'agy'; version = '1.5.30' }}
            }}
        }}
    }} elseif ($method -eq 'session/new') {{
        Send @{{
            jsonrpc = '2.0'
            id = $id
            result = @{{
                sessionId = 'acp-sess-1'
                modes = @{{ availableModes = @(@{{ id = 'default' }}, @{{ id = 'accept-edits' }}) }}
                configOptions = @(@{{ id = 'model'; category = 'model' }}, @{{ id = 'thought_level'; category = 'thought_level' }})
            }}
        }}
    }} elseif ($method -eq 'session/set_mode') {{
        Send @{{ jsonrpc = '2.0'; id = $id; result = @{{}} }}
    }} elseif ($method -eq 'session/set_config_option') {{
        Send @{{ jsonrpc = '2.0'; id = $id; result = @{{}} }}
    }} elseif ($method -eq 'session/prompt') {{
        $promptCount++
        if ($promptCount -eq 1) {{
            $firstPromptId = $id
            Send @{{
                jsonrpc = '2.0'
                method = 'session/update'
                params = @{{
                    sessionId = 'acp-sess-1'
                    update = @{{ sessionUpdate = 'agent_thought_chunk'; content = @{{ type = 'text'; text = 'Inspecting project' }} }}
                }}
            }}

            # 1) confined permission request (allow_always first, must choose allow_once)
            Send @{{
                jsonrpc = '2.0'
                id = 701
                method = 'session/request_permission'
                params = @{{
                    sessionId = 'acp-sess-1'
                    toolCall = @{{ toolCallId = 'tc-1'; locations = @(@{{ path = 'src/app.rs' }}) }}
                    options = @(
                        @{{ optionId = 'opt-always'; kind = 'allow_always' }},
                        @{{ optionId = 'opt-once'; kind = 'allow_once' }},
                        @{{ optionId = 'opt-reject'; kind = 'reject_once' }}
                    )
                }}
            }}
            $p1 = ([Console]::In.ReadLine() | ConvertFrom-Json)
            Record @{{ permReply1 = $p1 }}

            # 2) escaping permission request -> must choose reject_once
            Send @{{
                jsonrpc = '2.0'
                id = 702
                method = 'session/request_permission'
                params = @{{
                    sessionId = 'acp-sess-1'
                    toolCall = @{{ toolCallId = 'tc-2'; locations = @(@{{ path = '..\escape.rs' }}) }}
                    options = @(
                        @{{ optionId = 'opt-once'; kind = 'allow_once' }},
                        @{{ optionId = 'opt-reject'; kind = 'reject_once' }}
                    )
                }}
            }}
            $p2 = ([Console]::In.ReadLine() | ConvertFrom-Json)
            Record @{{ permReply2 = $p2 }}

            # 3) fs/write_text_file inside cwd
            Send @{{
                jsonrpc = '2.0'
                id = 703
                method = 'fs/write_text_file'
                params = @{{ sessionId = 'acp-sess-1'; path = 'src/app.rs'; content = "line1`nline2`nline3`n" }}
            }}
            $w1 = ([Console]::In.ReadLine() | ConvertFrom-Json)
            Record @{{ writeOk = $w1 }}

            # 4) fs/read_text_file with line=2, limit=1
            Send @{{
                jsonrpc = '2.0'
                id = 704
                method = 'fs/read_text_file'
                params = @{{ sessionId = 'acp-sess-1'; path = 'src/app.rs'; line = 2; limit = 1 }}
            }}
            $rd1 = ([Console]::In.ReadLine() | ConvertFrom-Json)
            Record @{{ readSlice = $rd1 }}

            # 5) fs/write_text_file escaping cwd must be rejected with -32602
            Send @{{
                jsonrpc = '2.0'
                id = 705
                method = 'fs/write_text_file'
                params = @{{ sessionId = 'acp-sess-1'; path = '..\evil.txt'; content = 'pwned' }}
            }}
            $wBad = ([Console]::In.ReadLine() | ConvertFrom-Json)
            Record @{{ writeEscape = $wBad }}

            # Notify client ready for concurrent steer prompt
            Send @{{
                jsonrpc = '2.0'
                method = 'session/update'
                params = @{{
                    sessionId = 'acp-sess-1'
                    update = @{{ sessionUpdate = 'agent_message_chunk'; content = @{{ type = 'text'; text = 'READY_FOR_STEER' }} }}
                }}
            }}
        }} elseif ($promptCount -eq 2) {{
            # Simulate agy acp 1.5.4+ handoff: answer prompt 1 immediately, continue under prompt 2
            Send @{{ jsonrpc = '2.0'; id = $firstPromptId; result = @{{ stopReason = 'end_turn' }} }}
            Start-Sleep -Milliseconds 120
            Send @{{
                jsonrpc = '2.0'
                method = 'session/update'
                params = @{{
                    sessionId = 'acp-sess-1'
                    update = @{{ sessionUpdate = 'agent_message_chunk'; content = @{{ type = 'text'; text = 'STEER_HANDOFF_DONE' }} }}
                }}
            }}
            Send @{{ jsonrpc = '2.0'; id = $id; result = @{{ stopReason = 'end_turn' }} }}
        }}
    }}
}}
"#,
        record = record_file.to_string_lossy().replace('\'', "''")
    );
    std::fs::write(&mock_ps1, ps_script).expect("write mock agy ps1");
    std::fs::write(
        &mock_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0mock_agy.ps1\" %*\r\n",
    )
    .expect("write mock agy cmd");

    let custom_gemini = dir.path().join("my-gemini-home");
    let written_files = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let written_cb = Arc::clone(&written_files);

    let mut cfg = SessionConfig::new(AgentKind::Agy, workspace.clone());
    cfg.program_override = Some(mock_cmd.clone());
    cfg.system_prompt = Some("Always write clean Rust.".into());
    cfg.model = Some("gemini-3.8-flash-high".into());
    cfg.env = vec![(
        "GEMINI_HOME".into(),
        custom_gemini.to_string_lossy().into_owned(),
    )];
    cfg.on_file_written = Some(Arc::new(move |p: &Path| {
        written_cb
            .lock()
            .expect("written lock")
            .push(p.to_path_buf());
    }));

    let session = AgentSession::spawn(cfg).expect("spawn agy acp session");
    assert_eq!(session.session_id(), "acp-sess-1");

    let mut events = Vec::new();
    let ready = wait_for_event(&session, Duration::from_secs(5), &mut events, |e| {
        matches!(e, AgentEvent::Ready { .. })
    });
    assert!(matches!(
        ready,
        AgentEvent::Ready { ref model, .. } if model.as_deref() == Some("gemini-3.8-flash")
    ));

    session.prompt("fix bug").expect("prompt 1");
    wait_for_event(
        &session,
        Duration::from_secs(10),
        &mut events,
        |e| matches!(e, AgentEvent::MessageChunk { text } if text == "READY_FOR_STEER"),
    );

    // 确认工作区内文件已真实写入，越界文件未被创建！
    assert_eq!(
        std::fs::read_to_string(workspace.join("src/app.rs")).expect("read written app.rs"),
        "line1\nline2\nline3\n"
    );
    assert!(!dir.path().join("evil.txt").exists());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::FileWritten { .. }))
    );
    assert_eq!(written_files.lock().expect("written").len(), 1);

    // 发起 `agy acp` 原生并发 steer：第一个 prompt 交接返回期间回合必须保持活跃！
    assert!(session.is_turn_active());
    session
        .steer("cover edge cases", SteerMode::Auto)
        .expect("native agy steer");

    wait_for_event(
        &session,
        Duration::from_secs(10),
        &mut events,
        |e| matches!(e, AgentEvent::MessageChunk { text } if text == "STEER_HANDOFF_DONE"),
    );
    let finished = wait_for_event(&session, Duration::from_secs(10), &mut events, |e| {
        matches!(e, AgentEvent::TurnFinished { .. })
    });
    assert_eq!(
        finished,
        AgentEvent::TurnFinished {
            stop_reason: "end_turn".into()
        }
    );
    // 整个交接过程只应发出一次 TurnFinished！
    let turn_finished_count = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .count();
    assert_eq!(turn_finished_count, 1);

    session.shutdown();

    let recorded = std::fs::read_to_string(&record_file).expect("read agy records");
    assert!(recorded.contains("\"disableTrust\":\"1\""));
    assert!(recorded.contains("\"--app-data-dir\",\"antigravity-acp\",\"--gemini-dir\""));
    // 绝不调用 authenticate！
    assert!(!recorded.contains("\"method\":\"authenticate\""));
    // 模式映射为 accept-edits
    assert!(recorded.contains("\"modeId\":\"accept-edits\""));
    // 模型变体拆分：model = gemini-3.8-flash，thought_level = high
    assert!(
        recorded.contains(
            "\"configId\":\"model\",\"sessionId\":\"acp-sess-1\",\"value\":\"gemini-3.8-flash\""
        ) || recorded.contains("\"configId\":\"model\"")
            && recorded.contains("\"value\":\"gemini-3.8-flash\"")
    );
    assert!(
        recorded.contains("\"configId\":\"thought_level\"")
            && recorded.contains("\"value\":\"high\"")
    );
    // 纯文本前置常驻指令（2 个 text block，无 resource URI）
    assert!(recorded.contains("Always write clean Rust."));
    assert!(!recorded.contains("\"type\":\"resource\""));
    // 权限策略与文件切片读取、越界拒绝
    assert!(recorded.contains("\"optionId\":\"opt-once\""));
    assert!(!recorded.contains("\"optionId\":\"opt-always\""));
    assert!(recorded.contains("\"optionId\":\"opt-reject\""));
    assert!(recorded.contains("\"content\":\"line2\\n\""));
    assert!(recorded.contains("\"code\":-32602"));
}

#[cfg(windows)]
#[test]
fn agy_standalone_queued_steer_fallback_and_signin_probe() {
    let dir = TempDir::new("agy-standalone");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    // 1. 测试 `agy models` 登录态探测：仅当包含 "please sign in" 时判为 AuthRequired。
    let signed_out_cmd = dir.path().join("agy_signed_out.cmd");
    std::fs::write(
        &signed_out_cmd,
        "@echo off\r\necho Please sign in first by running agy\r\nexit /b 0\r\n",
    )
    .expect("write signed out cmd");
    assert!(matches!(
        probe_agy_signed_in(&signed_out_cmd, &[]),
        Err(AgentError::AuthRequired(_))
    ));

    let signed_in_cmd = dir.path().join("agy_signed_in.cmd");
    std::fs::write(
        &signed_in_cmd,
        "@echo off\r\necho gemini-3.8-flash\r\nexit /b 0\r\n",
    )
    .expect("write signed in cmd");
    assert_eq!(
        probe_agy_signed_in(&signed_in_cmd, &[]).expect("signed in"),
        Some(true)
    );

    // 2. 测试独立 `agy_acp_server`（无并发 steer）模式：mode 为 yolo，steer 自动排队到下一回合执行。
    let record_file = dir.path().join("standalone-records.jsonl");
    let mock_ps1 = dir.path().join("agy_acp_server.ps1");
    let mock_cmd = dir.path().join("agy_acp_server.cmd");
    let ps_script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$recordPath = '{record}'
function Record($obj) {{
    [System.IO.File]::AppendAllText($recordPath, ($obj | ConvertTo-Json -Compress -Depth 10) + "`n")
}}
function Send($obj) {{
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 10))
    [Console]::Out.Flush()
}}
$turn = 0
while ($true) {{
    $raw = [Console]::In.ReadLine()
    if ($null -eq $raw) {{ break }}
    if ([string]::IsNullOrWhiteSpace($raw)) {{ continue }}
    $msg = $raw | ConvertFrom-Json
    Record $msg
    if ($msg.method -eq 'initialize') {{
        Send @{{ jsonrpc = '2.0'; id = $msg.id; result = @{{ protocolVersion = 1; agentInfo = @{{ name = 'agy_acp_server'; version = '1.4.0' }} }} }}
    }} elseif ($msg.method -eq 'session/new') {{
        Send @{{ jsonrpc = '2.0'; id = $msg.id; result = @{{ sessionId = 'standalone-1'; modes = @{{ availableModes = @(@{{ id = 'default' }}, @{{ id = 'yolo' }}) }} }} }}
    }} elseif ($msg.method -eq 'session/set_mode') {{
        Send @{{ jsonrpc = '2.0'; id = $msg.id; result = @{{}} }}
    }} elseif ($msg.method -eq 'session/prompt') {{
        $turn++
        $text = $msg.params.prompt[0].text
        Send @{{ jsonrpc = '2.0'; method = 'session/update'; params = @{{ sessionId = 'standalone-1'; update = @{{ sessionUpdate = 'agent_message_chunk'; content = @{{ type = 'text'; text = "T${{turn}}:$text" }} }} }} }}
        if ($turn -eq 1) {{
            Start-Sleep -Milliseconds 350
        }}
        Send @{{ jsonrpc = '2.0'; id = $msg.id; result = @{{ stopReason = 'end_turn' }} }}
    }}
}}
"#,
        record = record_file.to_string_lossy().replace('\'', "''")
    );
    std::fs::write(&mock_ps1, ps_script).expect("write standalone ps1");
    std::fs::write(
        &mock_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0agy_acp_server.ps1\"\r\n",
    )
    .expect("write standalone cmd");

    let mut cfg = SessionConfig::new(AgentKind::Agy, workspace);
    cfg.program_override = Some(mock_cmd);

    let session = AgentSession::spawn(cfg).expect("spawn standalone acp");
    let mut events = Vec::new();
    wait_for_event(&session, Duration::from_secs(5), &mut events, |e| {
        matches!(e, AgentEvent::Ready { .. })
    });

    session.prompt("first").expect("prompt 1");
    wait_for_event(
        &session,
        Duration::from_secs(10),
        &mut events,
        |e| matches!(e, AgentEvent::MessageChunk { text } if text == "T1:first"),
    );
    // 回合 1 进行中发起 Auto steer：独立服务器不支持并发 steer，应自动排队在回合 1 结束后执行！
    assert!(session.is_turn_active());
    session
        .steer("queued-second", SteerMode::Auto)
        .expect("queued steer fallback");

    wait_for_event(
        &session,
        Duration::from_secs(10),
        &mut events,
        |e| matches!(e, AgentEvent::MessageChunk { text } if text == "T2:queued-second"),
    );
    wait_for_event(&session, Duration::from_secs(10), &mut events, |e| {
        matches!(e, AgentEvent::TurnFinished { .. })
    });

    session.shutdown();

    let recorded = std::fs::read_to_string(&record_file).expect("read standalone records");
    assert!(recorded.contains("\"modeId\":\"yolo\""));
}

#[test]
fn agy_driver_sets_workspace_trust_env_by_default() {
    let dir = TempDir::new("agy-env");
    #[cfg(windows)]
    let (server_name, harness_name) = ("agy_acp_server.exe", "localharness_external.exe");
    #[cfg(not(windows))]
    let (server_name, harness_name) = ("agy_acp_server", "localharness_external");

    let fake_server = dir.path().join(server_name);
    let fake_harness = dir.path().join(harness_name);
    std::fs::write(&fake_server, b"#!/bin/sh\nexit 0\n").expect("write fake server");
    std::fs::write(&fake_harness, b"#!/bin/sh\nexit 0\n").expect("write fake harness");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_server, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake server");
        std::fs::set_permissions(&fake_harness, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake harness");
    }

    let target = resolve_agy_launch(Some(&fake_server), &[]).expect("resolve standalone");
    assert!(!target.is_cli_server);
    assert!(
        target
            .env
            .iter()
            .any(|(k, v)| k == DISABLE_WORKSPACE_TRUST_ENV && v == "1")
    );
    assert!(
        target
            .env
            .iter()
            .any(|(k, v)| k == "ANTIGRAVITY_HARNESS_PATH" && v.ends_with(harness_name))
    );
}

#[test]
fn agent_driver_trait_dispatches_uniformly() {
    use crate::{AgentDriver, AgyDriver, CodexDriver};

    let drivers: Vec<Box<dyn AgentDriver>> = vec![Box::new(CodexDriver), Box::new(AgyDriver)];
    let labels: Vec<String> = drivers
        .iter()
        .map(|d| d.kind().label().to_owned())
        .collect();
    assert_eq!(labels, vec!["Codex".to_owned(), "Agy".to_owned()]);

    let missing = PathBuf::from("C:/nonexistent-wincco-driver-99999.exe");
    for driver in &drivers {
        assert!(matches!(
            driver.probe(Some(&missing), &[]),
            Err(AgentError::BinaryNotFound(_))
        ));
    }
}

#[cfg(windows)]
#[test]
fn agy_acp_terminal_handlers_confine_cwd_and_capture_output() {
    let dir = TempDir::new("agy-term");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let record_file = dir.path().join("term-records.jsonl");

    let mock_ps1 = dir.path().join("custom_acp.ps1");
    let mock_cmd = dir.path().join("custom_acp.cmd");
    let ps_script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$recordPath = '{record}'
function Record($obj) {{
    [System.IO.File]::AppendAllText($recordPath, ($obj | ConvertTo-Json -Compress -Depth 10) + "`n")
}}
function Send($obj) {{
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 10))
    [Console]::Out.Flush()
}}
while ($true) {{
    $raw = [Console]::In.ReadLine()
    if ($null -eq $raw) {{ break }}
    if ([string]::IsNullOrWhiteSpace($raw)) {{ continue }}
    $msg = $raw | ConvertFrom-Json
    if ($msg.method -eq 'initialize') {{
        Send @{{ jsonrpc = '2.0'; id = $msg.id; result = @{{ protocolVersion = 1 }} }}
    }} elseif ($msg.method -eq 'session/new') {{
        Send @{{ jsonrpc = '2.0'; id = $msg.id; result = @{{ sessionId = 'term-sess-1' }} }}
    }} elseif ($msg.method -eq 'session/set_mode') {{
        Send @{{ jsonrpc = '2.0'; id = $msg.id; result = @{{}} }}
    }} elseif ($msg.method -eq 'session/prompt') {{
        # 1) terminal/create with escaping cwd must fail with -32602
        Send @{{
            jsonrpc = '2.0'; id = 901; method = 'terminal/create'
            params = @{{ command = 'cmd.exe'; args = @('/c', 'echo', 'bad'); cwd = '..\outside' }}
        }}
        $badTerm = ([Console]::In.ReadLine() | ConvertFrom-Json)
        Record @{{ badTerm = $badTerm }}

        # 2) terminal/create inside workspace -> wait -> output -> release
        Send @{{
            jsonrpc = '2.0'; id = 902; method = 'terminal/create'
            params = @{{ command = 'cmd.exe'; args = @('/c', 'echo', 'TERM_OK') }}
        }}
        $created = ([Console]::In.ReadLine() | ConvertFrom-Json)
        $tid = $created.result.terminalId

        Send @{{ jsonrpc = '2.0'; id = 903; method = 'terminal/wait_for_exit'; params = @{{ terminalId = $tid }} }}
        $waited = ([Console]::In.ReadLine() | ConvertFrom-Json)
        Record @{{ waited = $waited }}

        Send @{{ jsonrpc = '2.0'; id = 904; method = 'terminal/output'; params = @{{ terminalId = $tid }} }}
        $out = ([Console]::In.ReadLine() | ConvertFrom-Json)
        Record @{{ output = $out }}

        Send @{{ jsonrpc = '2.0'; id = 905; method = 'terminal/release'; params = @{{ terminalId = $tid }} }}
        $rel = ([Console]::In.ReadLine() | ConvertFrom-Json)
        Record @{{ released = $rel }}

        Send @{{ jsonrpc = '2.0'; id = $msg.id; result = @{{ stopReason = 'end_turn' }} }}
    }}
}}
"#,
        record = record_file.to_string_lossy().replace('\'', "''")
    );
    std::fs::write(&mock_ps1, ps_script).expect("write custom acp ps1");
    std::fs::write(
        &mock_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0custom_acp.ps1\"\r\n",
    )
    .expect("write custom acp cmd");

    let cfg = SessionConfig::new(
        AgentKind::CustomAcp {
            name: "CustomMock".into(),
            program: mock_cmd,
            args: Vec::new(),
        },
        workspace,
    );
    let session = AgentSession::spawn(cfg).expect("spawn custom acp");
    assert_eq!(session.kind().label(), "CustomMock");

    let mut events = Vec::new();
    wait_for_event(&session, Duration::from_secs(5), &mut events, |e| {
        matches!(e, AgentEvent::Ready { .. })
    });

    session.prompt("run terminal").expect("prompt terminal");
    wait_for_event(&session, Duration::from_secs(10), &mut events, |e| {
        matches!(e, AgentEvent::TurnFinished { .. })
    });
    session.shutdown();

    let recorded = std::fs::read_to_string(&record_file).expect("read terminal records");
    assert!(recorded.contains("\"code\":-32602"));
    assert!(recorded.contains("\"exitCode\":0"));
    assert!(recorded.contains("TERM_OK"));
}

#[cfg(windows)]
#[test]
fn codex_service_tier_propagates_to_thread_start_and_turn_start() {
    let dir = TempDir::new("codex-service-tier");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let record_file = dir.path().join("tier-records.jsonl");

    let mock_ps1 = dir.path().join("mock_codex_tier.ps1");
    let mock_cmd = dir.path().join("mock_codex_tier.cmd");
    let ps_script = format!(
        r#"
$ErrorActionPreference = 'Stop'
if ($args.Count -gt 0 -and $args[0] -eq '--version') {{
    [Console]::Out.WriteLine('codex-cli 0.177.1')
    exit 0
}}
$recordPath = '{record}'
function Record($obj) {{
    [System.IO.File]::AppendAllText($recordPath, ($obj | ConvertTo-Json -Compress -Depth 10) + "`n")
}}
function Send($obj) {{
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 10))
    [Console]::Out.Flush()
}}
while ($true) {{
    $raw = [Console]::In.ReadLine()
    if ($null -eq $raw) {{ break }}
    if ([string]::IsNullOrWhiteSpace($raw)) {{ continue }}
    $msg = $raw | ConvertFrom-Json
    Record $msg
    if ($msg.method -eq 'initialize') {{
        Send @{{ id = $msg.id; result = @{{ userAgent = 'mock-codex' }} }}
    }} elseif ($msg.method -eq 'thread/start') {{
        Send @{{ id = $msg.id; result = @{{ thread = @{{ id = 'thr-fast-1' }}; model = 'gpt-6.2-sol'; serviceTier = $msg.params.serviceTier }} }}
    }} elseif ($msg.method -eq 'turn/start') {{
        Send @{{ id = $msg.id; result = @{{ turn = @{{ id = 'turn-fast-1' }} }} }}
        Send @{{ method = 'turn/completed'; params = @{{ threadId = 'thr-fast-1'; turn = @{{ id = 'turn-fast-1'; status = 'completed' }} }} }}
    }}
}}
"#,
        record = record_file.to_string_lossy().replace('\'', "''")
    );
    std::fs::write(&mock_ps1, ps_script).expect("write mock tier ps1");
    std::fs::write(
        &mock_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0mock_codex_tier.ps1\" %*\r\n",
    )
    .expect("write mock tier cmd");

    let mut cfg = SessionConfig::new(AgentKind::Codex, workspace);
    cfg.program_override = Some(mock_cmd);
    cfg.model = Some("gpt-6.2-sol".into());
    cfg.service_tier = Some("priority".into());

    let session = AgentSession::spawn(cfg).expect("spawn codex with service_tier");
    let mut events = Vec::new();
    wait_for_event(&session, Duration::from_secs(5), &mut events, |e| {
        matches!(e, AgentEvent::Ready { .. })
    });
    session
        .prompt("fast check")
        .expect("prompt with service_tier");
    wait_for_event(&session, Duration::from_secs(10), &mut events, |e| {
        matches!(e, AgentEvent::TurnFinished { .. })
    });
    session.shutdown();

    let recorded = std::fs::read_to_string(&record_file).expect("read tier records");
    let mut saw_thread_tier = false;
    let mut saw_turn_tier = false;
    for line in recorded.lines() {
        let Some(frame) = Json::parse(line) else {
            continue;
        };
        let method = frame.get("method").and_then(Json::as_str);
        let tier = frame
            .get("params")
            .and_then(|p| p.get("serviceTier"))
            .and_then(Json::as_str);
        if method == Some("thread/start") && tier == Some("priority") {
            saw_thread_tier = true;
        }
        if method == Some("turn/start") && tier == Some("priority") {
            saw_turn_tier = true;
        }
    }
    assert!(
        saw_thread_tier,
        "thread/start 必须携带 serviceTier=priority：{recorded}"
    );
    assert!(
        saw_turn_tier,
        "turn/start 必须携带 serviceTier=priority：{recorded}"
    );
}

#[cfg(windows)]
#[test]
fn telemetry_version_cache_parallel_agy_and_usage_only_skip_redundant_calls() {
    use crate::{
        query_agy_telemetry, query_agy_usage_only, query_codex_telemetry, query_codex_usage_only,
    };

    let dir = TempDir::new("telemetry-cache-opt");
    let agy_log_dir = dir.path().join("agy-calls");
    std::fs::create_dir_all(&agy_log_dir).expect("create agy log dir");
    let agy_ps1 = dir.path().join("mock_agy_tel.ps1");
    let agy_cmd = dir.path().join("mock_agy_tel.cmd");

    let agy_script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$logDir = '{log_dir}'
$cmd = if ($args.Count -gt 0) {{ $args[0] }} else {{ '' }}
$marker = Join-Path $logDir ("{{0}}-{{1}}.txt" -f $PID, [Guid]::NewGuid().ToString('N'))
[System.IO.File]::WriteAllText($marker, $cmd)
if ($cmd -eq '--version') {{
    [Console]::Out.WriteLine('1.5.30')
    exit 0
}}
if ($cmd -eq 'usage') {{
    Start-Sleep -Milliseconds 150
    [Console]::Out.WriteLine('{{"status":"SUCCESS","command":{{"name":"usage","data":{{"groups":[{{"name":"Gemini Models","buckets":[{{"id":"g5h","window":"5h","remaining_fraction":0.88}}]}}]}}}}}}')
    exit 0
}}
if ($cmd -eq 'models') {{
    Start-Sleep -Milliseconds 150
    [Console]::Out.WriteLine("gemini-4-neon-high`tGemini 4 Neon (High)")
    exit 0
}}
"#,
        log_dir = agy_log_dir.to_string_lossy().replace('\'', "''")
    );
    std::fs::write(&agy_ps1, agy_script).expect("write agy tel ps1");
    std::fs::write(
        &agy_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0mock_agy_tel.ps1\" %*\r\n",
    )
    .expect("write agy tel cmd");

    // 1. 首次完整 Agy 遥测：执行一次 --version，并并行执行 usage + models。
    let agy_full = query_agy_telemetry(Some(&agy_cmd), &[]);
    assert!(agy_full.installed);
    assert!(agy_full.signed_in);
    assert_eq!(agy_full.version.as_deref(), Some("v1.5.30"));
    assert_eq!(agy_full.quotas.len(), 1);
    assert_eq!(agy_full.models.len(), 1);
    assert_eq!(agy_full.models[0].id, "gemini-4-neon");
    assert!(agy_full.models[0].is_default);

    // 2. 二次按需 usage-only 刷新：命中版本缓存（不跑 --version），跳过 models（仅跑 usage）。
    let agy_fast = query_agy_usage_only(Some(&agy_cmd), &agy_full.models, &[]);
    assert!(agy_fast.installed);
    assert!(agy_fast.signed_in);
    assert_eq!(agy_fast.version.as_deref(), Some("v1.5.30"));
    assert_eq!(agy_fast.quotas.len(), 1);
    assert_eq!(agy_fast.models, agy_full.models);

    let agy_calls: Vec<String> = std::fs::read_dir(&agy_log_dir)
        .expect("read agy log dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(
        agy_calls
            .iter()
            .filter(|c| c.as_str() == "--version")
            .count(),
        1,
        "agy --version 应命中指纹缓存仅执行一次：{agy_calls:?}"
    );
    assert_eq!(
        agy_calls.iter().filter(|c| c.as_str() == "models").count(),
        1,
        "query_agy_usage_only 传入缓存模型时不应再次运行 agy models：{agy_calls:?}"
    );
    assert_eq!(
        agy_calls.iter().filter(|c| c.as_str() == "usage").count(),
        2,
        "两次刷新均应执行 agy usage：{agy_calls:?}"
    );

    // 3. Codex 遥测缓存与 usage-only 刷新验证。
    let codex_log = dir.path().join("codex-calls.log");
    let codex_ps1 = dir.path().join("mock_codex_tel.ps1");
    let codex_cmd = dir.path().join("mock_codex_tel.cmd");
    let codex_script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$logPath = '{log}'
if ($args.Count -gt 0 -and $args[0] -eq '--version') {{
    [System.IO.File]::AppendAllText($logPath, "--version`n")
    [Console]::Out.WriteLine('codex-cli 0.177.1')
    exit 0
}}
function Send($obj) {{
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 10))
    [Console]::Out.Flush()
}}
while ($true) {{
    $raw = [Console]::In.ReadLine()
    if ($null -eq $raw) {{ break }}
    if ([string]::IsNullOrWhiteSpace($raw)) {{ continue }}
    $msg = $raw | ConvertFrom-Json
    [System.IO.File]::AppendAllText($logPath, $msg.method + "`n")
    if ($msg.method -eq 'initialize') {{
        Send @{{ id = $msg.id; result = @{{ userAgent = 'mock' }} }}
    }} elseif ($msg.method -eq 'account/read') {{
        Send @{{ id = $msg.id; result = @{{ account = @{{ type = 'chatgpt'; email = 'dev@example.com'; planType = 'pro' }} }} }}
    }} elseif ($msg.method -eq 'account/rateLimits/read') {{
        Send @{{ id = $msg.id; result = @{{ rateLimits = @{{ secondary = @{{ usedPercent = 10; windowDurationMins = 300 }} }} }} }}
    }} elseif ($msg.method -eq 'model/list') {{
        Send @{{ id = $msg.id; result = @{{ data = @(@{{ id = 'gpt-6.2-sol'; displayName = 'GPT-6.2-Sol'; isDefault = $true; serviceTiers = @(@{{ id = 'priority'; name = 'Fast'; description = '2x speed' }}) }}) }} }}
    }}
}}
"#,
        log = codex_log.to_string_lossy().replace('\'', "''")
    );
    std::fs::write(&codex_ps1, codex_script).expect("write codex tel ps1");
    std::fs::write(
        &codex_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0mock_codex_tel.ps1\" %*\r\n",
    )
    .expect("write codex tel cmd");

    let codex_full = query_codex_telemetry(Some(&codex_cmd), &[]);
    assert!(codex_full.installed);
    assert!(codex_full.signed_in);
    assert_eq!(codex_full.version.as_deref(), Some("codex-cli 0.177.1"));
    assert_eq!(codex_full.models.len(), 1);
    assert_eq!(
        codex_full.models[0].fast_tier().map(|t| t.id.as_str()),
        Some("priority")
    );

    let codex_fast = query_codex_usage_only(Some(&codex_cmd), &codex_full.models, &[]);
    assert!(codex_fast.installed);
    assert!(codex_fast.signed_in);
    assert_eq!(codex_fast.version.as_deref(), Some("codex-cli 0.177.1"));
    assert_eq!(codex_fast.quotas.len(), 1);
    assert_eq!(codex_fast.models, codex_full.models);

    let codex_calls: Vec<String> = std::fs::read_to_string(&codex_log)
        .expect("read codex log")
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(
        codex_calls
            .iter()
            .filter(|c| c.as_str() == "--version")
            .count(),
        1,
        "codex --version 应命中指纹缓存仅执行一次：{codex_calls:?}"
    );
    assert_eq!(
        codex_calls
            .iter()
            .filter(|c| c.as_str() == "model/list")
            .count(),
        1,
        "query_codex_usage_only 传入缓存模型时不应再次请求 model/list：{codex_calls:?}"
    );
    assert_eq!(
        codex_calls
            .iter()
            .filter(|c| c.as_str() == "account/rateLimits/read")
            .count(),
        2,
        "两次刷新均应拉取最新配额：{codex_calls:?}"
    );
}

#[cfg(windows)]
#[test]
fn windows_shutdown_releases_cwd_handle_for_immediate_remove_dir_all() {
    // 1. 直接验证 `ManagedProcess::kill_and_wait`：启动 `cmd.exe /c ...` 并派生持续占用同一 `cwd` 的孙进程，
    //    在句柄尚未 Drop 时调用 `kill_and_wait`，紧接着零重试调用 `remove_dir_all` 必须立刻成功（无 os error 32）。
    let root = TempDir::new("cwd-lock-release");
    let direct_cwd = root.path().join("direct-cwd");
    std::fs::create_dir_all(&direct_cwd).expect("create direct cwd");

    let mut proc = ManagedProcess::spawn(
        Path::new("cmd.exe"),
        &[
            "/c".to_owned(),
            "echo HOLDING& ping -n 30 127.0.0.1 >nul".to_owned(),
        ],
        &direct_cwd,
        &[],
    )
    .expect("spawn cmd holding cwd");

    let stdout = proc.take_stdout().expect("stdout");
    let mut br = BufReader::new(stdout);
    let mut line = String::new();
    br.read_line(&mut line).expect("read HOLDING");
    assert_eq!(line.trim(), "HOLDING");

    proc.kill_and_wait(Duration::from_secs(2));
    // 故意保持 `proc` 仍处于作用域内（尚未 Drop），验证 `kill_and_wait` 已同步等待 JobObject 归零。
    std::fs::remove_dir_all(&direct_cwd)
        .expect("remove_dir_all must succeed immediately after kill_and_wait without os error 32");
    drop(proc);

    // 2. 端到端验证 `AgentSession::shutdown()`：模拟真实配对场景下 `.cmd` -> PowerShell 进程树持有 `cwd`，
    //    在 `session` 仍存活于作用域时调用 `shutdown()`，紧接着零重试删除 `cwd` 必须立即成功。
    let scripts_dir = root.path().join("scripts");
    let session_cwd = root.path().join("agent-a");
    std::fs::create_dir_all(&scripts_dir).expect("create scripts dir");
    std::fs::create_dir_all(&session_cwd).expect("create agent-a dir");

    let mock_ps1 = scripts_dir.join("mock_codex_lock.ps1");
    let mock_cmd = scripts_dir.join("mock_codex_lock.cmd");
    let ps_script = r#"
$ErrorActionPreference = 'Stop'
if ($args.Count -gt 0 -and $args[0] -eq '--version') {
    [Console]::Out.WriteLine('codex-cli 0.177.1')
    exit 0
}
# Spawn a lingering grandchild holding the exact same cwd inside the JobObject.
Start-Process -FilePath 'powershell.exe' -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 60' -WindowStyle Hidden
function Send($obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 10))
    [Console]::Out.Flush()
}
while ($true) {
    $raw = [Console]::In.ReadLine()
    if ($null -eq $raw) {
        # Intentionally linger after stdin EOF so shutdown must kill_and_wait the JobObject.
        Start-Sleep -Seconds 60
        break
    }
    if ([string]::IsNullOrWhiteSpace($raw)) { continue }
    $msg = $raw | ConvertFrom-Json
    if ($msg.method -eq 'initialize') {
        Send @{ id = $msg.id; result = @{ userAgent = 'mock-codex' } }
    } elseif ($msg.method -eq 'thread/start') {
        Send @{ id = $msg.id; result = @{ thread = @{ id = 'thr-lock-1' }; model = 'gpt-5.4' } }
    }
}
"#;
    std::fs::write(&mock_ps1, ps_script).expect("write mock lock ps1");
    std::fs::write(
        &mock_cmd,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0mock_codex_lock.ps1\" %*\r\n",
    )
    .expect("write mock lock cmd");

    let mut cfg = SessionConfig::new(AgentKind::Codex, session_cwd.clone());
    cfg.program_override = Some(mock_cmd);

    let session = AgentSession::spawn(cfg).expect("spawn codex session holding cwd");
    let mut events = Vec::new();
    wait_for_event(&session, Duration::from_secs(5), &mut events, |e| {
        matches!(e, AgentEvent::Ready { .. })
    });

    session.shutdown();
    // 故意保持 `session` 仍未 Drop，模拟配对交付流程在 `shutdown()` 返回后立即删除 `agent-a/`。
    std::fs::remove_dir_all(&session_cwd).expect(
        "remove_dir_all must succeed immediately after AgentSession::shutdown without os error 32",
    );
    drop(session);
}
