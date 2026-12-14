//! Unix / macOS 平台下的符号链接工作区隔离、二进制回退探测、进程组清理与模拟服务器端到端测试。

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use winc_config::Json;

use super::{TempDir, wait_for_event};
use crate::agy::{probe_agy_signed_in, resolve_agy_launch};
use crate::codex::resolve_codex_binary;
use crate::transport::{ManagedProcess, resolve_confined_path};
use crate::types::{AgentError, AgentEvent, AgentKind, SessionConfig, SteerMode, ToolStatus};
use crate::{
    AgentSession, PlanEntryStatus, query_agy_telemetry, query_agy_usage_only,
    query_codex_telemetry, query_codex_usage_only,
};

/// 原子写入可执行脚本（先写临时文件、赋 `0o755` 并关闭句柄，再 `rename`），彻底避免 `ETXTBSY`。
fn write_executable_script(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create script parent dir");
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut file = std::fs::File::create(&tmp).expect("create temp script");
        file.write_all(content.as_bytes()).expect("write script");
        file.sync_all().expect("sync script");
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).expect("chmod script");
    std::fs::rename(&tmp, path).expect("rename executable script");
}

#[test]
fn unix_symlink_workspace_confinement_and_escape_rejection() {
    let dir = TempDir::new("symlink-confine");
    let real_ws = dir.path().join("real-workspace");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(real_ws.join("src")).expect("create real_ws/src");
    std::fs::create_dir_all(&outside).expect("create outside");
    std::fs::write(outside.join("secret.txt"), "top-secret").expect("write secret");

    // 模拟 macOS `/var` -> `/private/var` 场景：工作区根目录经由符号链接传入。
    let link_ws = dir.path().join("link-workspace");
    symlink(&real_ws, &link_ws).expect("symlink workspace root");

    // 1. 相对与绝对的新建嵌套路径、经由符号链接根路径的合法路径均应放行。
    let via_link_new = resolve_confined_path(&link_ws, &link_ws.join("src/new_sub/mod.rs"))
        .expect("new file via symlinked workspace root should be allowed");
    assert!(via_link_new.ends_with(Path::new("real-workspace/src/new_sub/mod.rs")));

    let via_real_new = resolve_confined_path(&link_ws, &real_ws.join("src/another.rs"))
        .expect("canonical workspace path should match symlinked root");
    assert!(via_real_new.ends_with(Path::new("real-workspace/src/another.rs")));

    // 2. 不存在组件后紧跟 `..` 但仍停留在工作区内，必须正确展开符号链接前缀并放行。
    let dotdot_inside = resolve_confined_path(&link_ws, &link_ws.join("nonexistent/../src/ok.rs"))
        .expect("lexical .. staying inside symlinked workspace should be allowed");
    assert!(dotdot_inside.ends_with(Path::new("real-workspace/src/ok.rs")));

    // 3. 指向工作区内部目录的符号链接允许访问。
    let internal_link = real_ws.join("src_alias");
    symlink(real_ws.join("src"), &internal_link).expect("symlink inside workspace");
    let via_internal = resolve_confined_path(&link_ws, Path::new("src_alias/inside.rs"))
        .expect("internal symlink inside workspace should be allowed");
    assert!(via_internal.ends_with(Path::new("real-workspace/src/inside.rs")));

    // 4. 指向工作区外部的符号链接（已存在目标与悬空目标）均必须拒绝。
    let escape_link = real_ws.join("escape_dir");
    symlink(&outside, &escape_link).expect("symlink escaping workspace");
    assert!(resolve_confined_path(&link_ws, Path::new("escape_dir/secret.txt")).is_err());
    assert!(resolve_confined_path(&link_ws, Path::new("escape_dir/new_file.txt")).is_err());

    let dangling_escape = real_ws.join("dangling_escape");
    symlink(outside.join("not-yet-created.txt"), &dangling_escape)
        .expect("dangling symlink escaping workspace");
    assert!(resolve_confined_path(&link_ws, Path::new("dangling_escape")).is_err());
}

#[test]
fn unix_binary_fallback_discovery_respects_path_and_home_locations() {
    let dir = TempDir::new("unix-discovery");
    let empty_path_dir = dir.path().join("empty-bin");
    std::fs::create_dir_all(&empty_path_dir).expect("create empty bin");
    let path_dir = dir.path().join("path-bin");
    let home_dir = dir.path().join("home");
    let pnpm_dir = dir.path().join("custom-pnpm");
    let nvm_dir = dir.path().join("custom-nvm");

    // 1. 回退查找 `$HOME/Library/pnpm/bin/codex`（macOS 常见 pnpm 全局路径）。
    let home_codex = home_dir.join("Library/pnpm/bin/codex");
    write_executable_script(&home_codex, "#!/bin/sh\necho 'codex-cli 0.177.1'\n");
    let env_home = vec![
        ("PATH".into(), empty_path_dir.to_string_lossy().into_owned()),
        ("HOME".into(), home_dir.to_string_lossy().into_owned()),
        ("XDG_DATA_HOME".into(), String::new()),
        ("PNPM_HOME".into(), String::new()),
        ("VOLTA_HOME".into(), String::new()),
        ("FNM_DIR".into(), String::new()),
        ("CARGO_HOME".into(), String::new()),
        ("NVM_BIN".into(), String::new()),
        ("NVM_DIR".into(), String::new()),
    ];
    let found_home = resolve_codex_binary(None, &env_home).expect("find codex under HOME");
    assert_eq!(found_home, home_codex);

    // 2. `$PNPM_HOME/codex` 优先于 `$HOME/Library/pnpm/bin/codex`。
    let pnpm_codex = pnpm_dir.join("codex");
    write_executable_script(&pnpm_codex, "#!/bin/sh\necho 'codex-cli 0.177.1'\n");
    let env_pnpm = vec![
        ("PATH".into(), empty_path_dir.to_string_lossy().into_owned()),
        ("HOME".into(), home_dir.to_string_lossy().into_owned()),
        ("XDG_DATA_HOME".into(), String::new()),
        ("PNPM_HOME".into(), pnpm_dir.to_string_lossy().into_owned()),
        ("VOLTA_HOME".into(), String::new()),
        ("FNM_DIR".into(), String::new()),
        ("CARGO_HOME".into(), String::new()),
        ("NVM_BIN".into(), String::new()),
        ("NVM_DIR".into(), String::new()),
    ];
    let found_pnpm = resolve_codex_binary(None, &env_pnpm).expect("find codex under PNPM_HOME");
    assert_eq!(found_pnpm, pnpm_codex);

    // 3. 显式 `PATH` 覆盖始终优先于所有回退目录。
    let path_codex = path_dir.join("codex");
    write_executable_script(&path_codex, "#!/bin/sh\necho 'codex-cli 0.177.1'\n");
    let env_path = vec![
        ("PATH".into(), path_dir.to_string_lossy().into_owned()),
        ("HOME".into(), home_dir.to_string_lossy().into_owned()),
        ("XDG_DATA_HOME".into(), String::new()),
        ("PNPM_HOME".into(), pnpm_dir.to_string_lossy().into_owned()),
        ("VOLTA_HOME".into(), String::new()),
        ("FNM_DIR".into(), String::new()),
        ("CARGO_HOME".into(), String::new()),
        ("NVM_BIN".into(), String::new()),
        ("NVM_DIR".into(), String::new()),
    ];
    let found_path = resolve_codex_binary(None, &env_path).expect("find codex from PATH");
    assert_eq!(found_path, path_codex);

    // 4. NVM 版本目录回退选取最高版本中的 `codex`。
    let nvm_old = nvm_dir.join("versions/node/v20.11.0/bin/codex");
    let nvm_new = nvm_dir.join("versions/node/v22.5.1/bin/codex");
    write_executable_script(&nvm_old, "#!/bin/sh\necho 'codex-cli 0.177.1'\n");
    write_executable_script(&nvm_new, "#!/bin/sh\necho 'codex-cli 0.177.1'\n");
    let empty_home = dir.path().join("empty-home");
    std::fs::create_dir_all(&empty_home).expect("create empty home");
    let env_nvm = vec![
        ("PATH".into(), empty_path_dir.to_string_lossy().into_owned()),
        ("HOME".into(), empty_home.to_string_lossy().into_owned()),
        ("XDG_DATA_HOME".into(), String::new()),
        ("PNPM_HOME".into(), String::new()),
        ("VOLTA_HOME".into(), String::new()),
        ("FNM_DIR".into(), String::new()),
        ("CARGO_HOME".into(), String::new()),
        ("NVM_BIN".into(), String::new()),
        ("NVM_DIR".into(), nvm_dir.to_string_lossy().into_owned()),
    ];
    let found_nvm = resolve_codex_binary(None, &env_nvm).expect("find codex under NVM_DIR");
    assert_eq!(found_nvm, nvm_new);

    // 5. `agy` 回退查找 `$HOME/.local/bin/agy`。
    let home_agy = home_dir.join(".local/bin/agy");
    write_executable_script(&home_agy, "#!/bin/sh\necho '1.5.30'\n");
    let agy_env = vec![
        ("PATH".into(), empty_path_dir.to_string_lossy().into_owned()),
        ("HOME".into(), home_dir.to_string_lossy().into_owned()),
        ("XDG_DATA_HOME".into(), String::new()),
    ];
    let target = resolve_agy_launch(None, &agy_env).expect("find agy under HOME/.local/bin");
    assert!(target.is_cli_server);
    assert_eq!(target.program, home_agy);
}

#[test]
fn unix_wrapper_stdio_roundtrip_and_process_group_kill() {
    let dir = TempDir::new("unix-proc-group");

    // 1. POSIX 脚本的 stdin/stdout NDJSON 双向往返。
    let echo_sh = dir.path().join("echo_ndjson.sh");
    write_executable_script(
        &echo_sh,
        "#!/bin/sh\nIFS= read -r line\nprintf '%s\\n' \"$line\"\n",
    );

    let mut proc = ManagedProcess::spawn(&echo_sh, &[], dir.path(), &[]).expect("spawn echo sh");
    let mut stdin = proc.take_stdin().expect("stdin");
    let stdout = proc.take_stdout().expect("stdout");
    stdin
        .write_all(b"{\"hello\":\"unix-sh\"}\n")
        .expect("write stdin");
    stdin.flush().expect("flush stdin");
    drop(stdin);

    let mut br = BufReader::new(stdout);
    let mut reply = String::new();
    br.read_line(&mut reply).expect("read stdout");
    assert_eq!(reply.trim(), "{\"hello\":\"unix-sh\"}");
    let exit = proc.wait().expect("wait echo sh");
    assert!(exit.success);

    // 2. 脚本派生后台孙进程 `sleep 60` 时，`kill_and_wait` 必须通过 `-pgid` 同步终止整个进程组。
    let pid_file = dir.path().join("grandchild.pid");
    let tree_sh = dir.path().join("spawn_tree.sh");
    write_executable_script(
        &tree_sh,
        &format!(
            "#!/bin/sh\nsleep 60 &\necho $! > '{}'\necho READY\nwait\n",
            pid_file.display()
        ),
    );

    let mut tree_proc =
        ManagedProcess::spawn(&tree_sh, &[], dir.path(), &[]).expect("spawn tree sh");
    let pgid = tree_proc.pid() as i32;
    let tree_stdout = tree_proc.take_stdout().expect("tree stdout");
    let mut tree_br = BufReader::new(tree_stdout);
    let mut ready_line = String::new();
    tree_br.read_line(&mut ready_line).expect("read ready");
    assert_eq!(ready_line.trim(), "READY");

    let grandchild_pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("read grandchild pid")
        .trim()
        .parse()
        .expect("parse pid");

    tree_proc.kill_and_wait(Duration::from_secs(3));

    // `kill_and_wait` 返回后，进程组与孙进程均必须已彻底退出（`ESRCH`）。
    assert!(
        !unix_pid_alive(grandchild_pid),
        "孙进程 PID {grandchild_pid} 在 kill_and_wait() 后仍存活"
    );
    assert!(
        !unix_process_group_alive(pgid),
        "进程组 -{pgid} 在 kill_and_wait() 后仍有存活进程"
    );
}

#[test]
fn unix_shutdown_releases_process_group_for_immediate_remove_dir_all() {
    let root = TempDir::new("unix-cwd-release");
    let scripts_dir = root.path().join("scripts");
    let session_cwd = root.path().join("agent-a");
    std::fs::create_dir_all(&scripts_dir).expect("create scripts dir");
    std::fs::create_dir_all(&session_cwd).expect("create agent-a dir");

    let pid_file = root.path().join("lingering.pid");
    let mock_codex = scripts_dir.join("mock_codex_lock.py");
    write_executable_script(
        &mock_codex,
        &format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys, time

if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("codex-cli 0.177.1", flush=True)
    sys.exit(0)

child = subprocess.Popen(["sleep", "60"])
with open({pid_path:?}, "w") as f:
    f.write(str(child.pid))

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({{"id": msg["id"], "result": {{"userAgent": "mock-codex"}}}}), flush=True)
    elif method == "thread/start":
        print(json.dumps({{"id": msg["id"], "result": {{"thread": {{"id": "thr-lock-1"}}, "model": "gpt-5.4"}}}}), flush=True)

# 故意在 stdin EOF 后继续停留，验证 shutdown() 通过 kill_and_wait 强制结束整个进程组。
time.sleep(60)
"#,
            pid_path = pid_file.to_string_lossy()
        ),
    );

    let mut cfg = SessionConfig::new(AgentKind::Codex, session_cwd.clone());
    cfg.program_override = Some(mock_codex);

    let session = AgentSession::spawn(cfg).expect("spawn codex session holding cwd");
    let mut events = Vec::new();
    wait_for_event(&session, Duration::from_secs(5), &mut events, |e| {
        matches!(e, AgentEvent::Ready { .. })
    });

    let lingering_pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("read lingering pid")
        .trim()
        .parse()
        .expect("parse lingering pid");

    session.shutdown();
    assert!(
        !unix_pid_alive(lingering_pid),
        "shutdown() 返回后孙进程 PID {lingering_pid} 必须已退出"
    );
    std::fs::remove_dir_all(&session_cwd)
        .expect("remove_dir_all must succeed immediately after AgentSession::shutdown");
    drop(session);
}

#[test]
fn unix_codex_app_server_full_session_turn_steer_approvals_and_file_written() {
    let dir = TempDir::new("unix-codex-e2e");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let record_file = dir.path().join("codex-records.jsonl");

    let mock_codex = dir.path().join("mock_codex.py");
    write_executable_script(
        &mock_codex,
        &format!(
            r#"#!/usr/bin/env python3
import json, sys

if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("codex-cli 0.177.1", flush=True)
    sys.exit(0)

record_path = {record:?}

def record(obj):
    with open(record_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj, separators=(",", ":")) + "\n")

def send(obj):
    print(json.dumps(obj, separators=(",", ":")), flush=True)

turn_seq = 0

while True:
    raw = sys.stdin.readline()
    if not raw:
        break
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    record({{"received": msg, "hasJsonRpc": "jsonrpc" in msg}})

    method = msg.get("method")
    req_id = msg.get("id")

    if method == "initialize":
        send({{"id": req_id, "result": {{"userAgent": "mock-codex"}}}})
    elif method == "initialized":
        pass
    elif method == "thread/start":
        send({{"id": req_id, "result": {{"thread": {{"id": "thr-42"}}, "model": "gpt-5.4", "reasoningEffort": "high"}}}})
    elif method == "turn/start":
        turn_seq += 1
        turn_id = f"turn-{{turn_seq}}"
        send({{"id": req_id, "result": {{"turn": {{"id": turn_id}}}}}})
        send({{"method": "turn/started", "params": {{"threadId": "thr-42", "turn": {{"id": turn_id}}}}}})
        if turn_seq == 1:
            send({{"method": "item/reasoning/summaryTextDelta", "params": {{"turnId": turn_id, "itemId": "rs-1", "delta": "Analyzing workspace"}}}})
            send({{"method": "item/agentMessage/delta", "params": {{"turnId": turn_id, "itemId": "msg-1", "delta": "Working on task..."}}}})
            send({{"method": "turn/plan/updated", "params": {{"turnId": turn_id, "plan": [{{"step": "Edit src/main.rs", "status": "inProgress"}}]}}}})

            send({{"id": 501, "method": "item/fileChange/requestApproval", "params": {{"threadId": "thr-42", "turnId": turn_id, "itemId": "fc-1", "grantRoot": "src"}}}})
            r1 = json.loads(sys.stdin.readline())
            record({{"approvalReply1": r1}})

            send({{"id": 502, "method": "item/fileChange/requestApproval", "params": {{"threadId": "thr-42", "turnId": turn_id, "itemId": "fc-2", "grantRoot": "../outside"}}}})
            r2 = json.loads(sys.stdin.readline())
            record({{"approvalReply2": r2}})

            send({{"method": "item/completed", "params": {{"threadId": "thr-42", "turnId": turn_id, "item": {{"type": "fileChange", "id": "fc-1", "status": "completed", "changes": [{{"path": "src/main.rs", "kind": {{"type": "update"}}}}]}}}}}})
        elif turn_seq == 2:
            send({{"method": "item/agentMessage/delta", "params": {{"turnId": turn_id, "itemId": "msg-2", "delta": "Starting turn 2"}}}})
        elif turn_seq == 3:
            text = msg["params"]["input"][0]["text"]
            send({{"method": "item/agentMessage/delta", "params": {{"turnId": turn_id, "itemId": "msg-3", "delta": f"Pivoted: {{text}}"}}}})
            send({{"method": "turn/completed", "params": {{"threadId": "thr-42", "turn": {{"id": turn_id, "status": "completed"}}}}}})
    elif method == "turn/steer":
        expected = msg["params"]["expectedTurnId"]
        steer_text = msg["params"]["input"][0]["text"]
        send({{"id": req_id, "result": {{"turnId": expected}}}})
        send({{"method": "item/agentMessage/delta", "params": {{"turnId": expected, "itemId": "msg-1b", "delta": f"Steered: {{steer_text}}"}}}})
        send({{"method": "turn/completed", "params": {{"threadId": "thr-42", "turn": {{"id": expected, "status": "completed"}}}}}})
    elif method == "turn/interrupt":
        t = msg["params"]["turnId"]
        send({{"id": req_id, "result": {{}}}})
        send({{"method": "turn/completed", "params": {{"threadId": "thr-42", "turn": {{"id": t, "status": "interrupted"}}}}}})
"#,
            record = record_file.to_string_lossy()
        ),
    );

    let report = AgentSession::probe_readiness(&AgentKind::Codex, Some(&mock_codex), &[])
        .expect("probe_readiness for mock codex");
    assert_eq!(report.version.as_deref(), Some("0.177.1"));

    let wake_count = Arc::new(AtomicUsize::new(0));
    let written_files = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let wake_cb = Arc::clone(&wake_count);
    let written_cb = Arc::clone(&written_files);

    let mut cfg = SessionConfig::new(AgentKind::Codex, workspace.clone());
    cfg.program_override = Some(mock_codex);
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

#[test]
fn unix_codex_service_tier_propagates_to_thread_start_and_turn_start() {
    let dir = TempDir::new("unix-codex-tier");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let record_file = dir.path().join("tier-records.jsonl");

    let mock_codex = dir.path().join("mock_codex_tier.py");
    write_executable_script(
        &mock_codex,
        &format!(
            r#"#!/usr/bin/env python3
import json, sys

if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("codex-cli 0.177.1", flush=True)
    sys.exit(0)

record_path = {record:?}

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    with open(record_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg, separators=(",", ":")) + "\n")
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({{"id": msg["id"], "result": {{"userAgent": "mock-codex"}}}}), flush=True)
    elif method == "thread/start":
        tier = msg.get("params", {{}}).get("serviceTier")
        print(json.dumps({{"id": msg["id"], "result": {{"thread": {{"id": "thr-fast-1"}}, "model": "gpt-6.2-sol", "serviceTier": tier}}}}), flush=True)
    elif method == "turn/start":
        print(json.dumps({{"id": msg["id"], "result": {{"turn": {{"id": "turn-fast-1"}}}}}}), flush=True)
        print(json.dumps({{"method": "turn/completed", "params": {{"threadId": "thr-fast-1", "turn": {{"id": "turn-fast-1", "status": "completed"}}}}}}), flush=True)
"#,
            record = record_file.to_string_lossy()
        ),
    );

    let mut cfg = SessionConfig::new(AgentKind::Codex, workspace);
    cfg.program_override = Some(mock_codex);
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
        "thread/start 必须携带 serviceTier=priority"
    );
    assert!(saw_turn_tier, "turn/start 必须携带 serviceTier=priority");
}

#[test]
fn unix_agy_acp_full_session_preamble_variant_permissions_fs_and_native_steer() {
    let dir = TempDir::new("unix-agy-e2e");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let record_file = dir.path().join("agy-records.jsonl");

    let mock_agy = dir.path().join("mock_agy.py");
    write_executable_script(
        &mock_agy,
        &format!(
            r#"#!/usr/bin/env python3
import json, os, sys, time

if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("1.5.30", flush=True)
    sys.exit(0)
if len(sys.argv) > 1 and sys.argv[1] == "models":
    print("gemini-3.8-flash", flush=True)
    sys.exit(0)

record_path = {record:?}

def record(obj):
    with open(record_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj, separators=(",", ":")) + "\n")

def send(obj):
    print(json.dumps(obj, separators=(",", ":")), flush=True)

record({{"launchArgs": sys.argv[1:], "disableTrust": os.environ.get("AGY_ACP_DISABLE_WORKSPACE_TRUST")}})

first_prompt_id = None
prompt_count = 0

while True:
    raw = sys.stdin.readline()
    if not raw:
        break
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    record({{"received": msg}})

    method = msg.get("method")
    req_id = msg.get("id")

    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1, "agentInfo": {{"name": "agy", "version": "1.5.30"}}}}}})
    elif method == "session/new":
        send({{
            "jsonrpc": "2.0", "id": req_id,
            "result": {{
                "sessionId": "acp-sess-1",
                "modes": {{"availableModes": [{{"id": "default"}}, {{"id": "accept-edits"}}]}},
                "configOptions": [{{"id": "model", "category": "model"}}, {{"id": "thought_level", "category": "thought_level"}}]
            }}
        }})
    elif method in ("session/set_mode", "session/set_config_option"):
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method == "session/prompt":
        prompt_count += 1
        if prompt_count == 1:
            first_prompt_id = req_id
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "acp-sess-1", "update": {{"sessionUpdate": "agent_thought_chunk", "content": {{"type": "text", "text": "Inspecting project"}}}}}}}})

            send({{
                "jsonrpc": "2.0", "id": 701, "method": "session/request_permission",
                "params": {{
                    "sessionId": "acp-sess-1",
                    "toolCall": {{"toolCallId": "tc-1", "locations": [{{"path": "src/app.rs"}}]}},
                    "options": [
                        {{"optionId": "opt-always", "kind": "allow_always"}},
                        {{"optionId": "opt-once", "kind": "allow_once"}},
                        {{"optionId": "opt-reject", "kind": "reject_once"}}
                    ]
                }}
            }})
            record({{"permReply1": json.loads(sys.stdin.readline())}})

            send({{
                "jsonrpc": "2.0", "id": 702, "method": "session/request_permission",
                "params": {{
                    "sessionId": "acp-sess-1",
                    "toolCall": {{"toolCallId": "tc-2", "locations": [{{"path": "../escape.rs"}}]}},
                    "options": [
                        {{"optionId": "opt-once", "kind": "allow_once"}},
                        {{"optionId": "opt-reject", "kind": "reject_once"}}
                    ]
                }}
            }})
            record({{"permReply2": json.loads(sys.stdin.readline())}})

            send({{"jsonrpc": "2.0", "id": 703, "method": "fs/write_text_file", "params": {{"sessionId": "acp-sess-1", "path": "src/app.rs", "content": "line1\nline2\nline3\n"}}}})
            record({{"writeOk": json.loads(sys.stdin.readline())}})

            send({{"jsonrpc": "2.0", "id": 704, "method": "fs/read_text_file", "params": {{"sessionId": "acp-sess-1", "path": "src/app.rs", "line": 2, "limit": 1}}}})
            record({{"readSlice": json.loads(sys.stdin.readline())}})

            send({{"jsonrpc": "2.0", "id": 705, "method": "fs/write_text_file", "params": {{"sessionId": "acp-sess-1", "path": "../evil.txt", "content": "pwned"}}}})
            record({{"writeEscape": json.loads(sys.stdin.readline())}})

            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "acp-sess-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "READY_FOR_STEER"}}}}}}}})
        elif prompt_count == 2:
            send({{"jsonrpc": "2.0", "id": first_prompt_id, "result": {{"stopReason": "end_turn"}}}})
            time.sleep(0.12)
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "acp-sess-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "STEER_HANDOFF_DONE"}}}}}}}})
            send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
"#,
            record = record_file.to_string_lossy()
        ),
    );

    let custom_gemini = dir.path().join("my-gemini-home");
    let written_files = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let written_cb = Arc::clone(&written_files);

    let mut cfg = SessionConfig::new(AgentKind::Agy, workspace.clone());
    cfg.program_override = Some(mock_agy);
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
    let turn_finished_count = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .count();
    assert_eq!(turn_finished_count, 1);

    session.shutdown();

    let recorded = std::fs::read_to_string(&record_file).expect("read agy records");
    assert!(recorded.contains("\"disableTrust\":\"1\""));
    assert!(recorded.contains("\"--app-data-dir\",\"antigravity-acp\",\"--gemini-dir\""));
    assert!(!recorded.contains("\"method\":\"authenticate\""));
    assert!(recorded.contains("\"modeId\":\"accept-edits\""));
    assert!(
        recorded.contains("\"configId\":\"model\"")
            && recorded.contains("\"value\":\"gemini-3.8-flash\"")
    );
    assert!(
        recorded.contains("\"configId\":\"thought_level\"")
            && recorded.contains("\"value\":\"high\"")
    );
    assert!(recorded.contains("Always write clean Rust."));
    assert!(!recorded.contains("\"type\":\"resource\""));
    assert!(recorded.contains("\"optionId\":\"opt-once\""));
    assert!(!recorded.contains("\"optionId\":\"opt-always\""));
    assert!(recorded.contains("\"optionId\":\"opt-reject\""));
    assert!(recorded.contains("\"content\":\"line2\\n\""));
    assert!(recorded.contains("\"code\":-32602"));
}

#[test]
fn unix_agy_standalone_queued_steer_fallback_and_signin_probe() {
    let dir = TempDir::new("unix-agy-standalone");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let signed_out = dir.path().join("agy_signed_out");
    write_executable_script(
        &signed_out,
        "#!/bin/sh\necho 'Please sign in first by running agy'\nexit 0\n",
    );
    assert!(matches!(
        probe_agy_signed_in(&signed_out, &[]),
        Err(AgentError::AuthRequired(_))
    ));

    let signed_in = dir.path().join("agy_signed_in");
    write_executable_script(&signed_in, "#!/bin/sh\necho 'gemini-3.8-flash'\nexit 0\n");
    assert_eq!(
        probe_agy_signed_in(&signed_in, &[]).expect("signed in"),
        Some(true)
    );

    let record_file = dir.path().join("standalone-records.jsonl");
    let standalone_bin = dir.path().join("agy_acp_server");
    write_executable_script(
        &standalone_bin,
        &format!(
            r#"#!/usr/bin/env python3
import json, sys, time

record_path = {record:?}
turn = 0

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    with open(record_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg, separators=(",", ":")) + "\n")
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1, "agentInfo": {{"name": "agy_acp_server", "version": "1.4.0"}}}}}}), flush=True)
    elif method == "session/new":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "standalone-1", "modes": {{"availableModes": [{{"id": "default"}}, {{"id": "yolo"}}]}}}}}}), flush=True)
    elif method == "session/set_mode":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}), flush=True)
    elif method == "session/prompt":
        turn += 1
        text = msg["params"]["prompt"][0]["text"]
        print(json.dumps({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "standalone-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": f"T{{turn}}:{{text}}"}}}}}}}}), flush=True)
        if turn == 1:
            time.sleep(0.35)
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}}), flush=True)
"#,
            record = record_file.to_string_lossy()
        ),
    );

    let mut cfg = SessionConfig::new(AgentKind::Agy, workspace);
    cfg.program_override = Some(standalone_bin);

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
    let finished_count = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .count();
    if finished_count < 2 {
        wait_for_event(&session, Duration::from_secs(10), &mut events, |e| {
            matches!(e, AgentEvent::TurnFinished { .. })
        });
    }

    session.shutdown();

    let recorded = std::fs::read_to_string(&record_file).expect("read standalone records");
    assert!(recorded.contains("\"modeId\":\"yolo\""));
}

#[test]
fn unix_agy_acp_terminal_handlers_confine_cwd_and_capture_output() {
    let dir = TempDir::new("unix-agy-term");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let record_file = dir.path().join("term-records.jsonl");

    let custom_acp = dir.path().join("custom_acp.py");
    write_executable_script(
        &custom_acp,
        &format!(
            r#"#!/usr/bin/env python3
import json, sys

record_path = {record:?}

def record(obj):
    with open(record_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj, separators=(",", ":")) + "\n")

def send(obj):
    print(json.dumps(obj, separators=(",", ":")), flush=True)

while True:
    raw = sys.stdin.readline()
    if not raw:
        break
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1}}}})
    elif method == "session/new":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "term-sess-1"}}}})
    elif method == "session/set_mode":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method == "session/prompt":
        send({{
            "jsonrpc": "2.0", "id": 901, "method": "terminal/create",
            "params": {{"command": "/bin/sh", "args": ["-c", "echo bad"], "cwd": "../outside"}}
        }})
        record({{"badTerm": json.loads(sys.stdin.readline())}})

        send({{
            "jsonrpc": "2.0", "id": 902, "method": "terminal/create",
            "params": {{"command": "/bin/sh", "args": ["-c", "echo TERM_OK"]}}
        }})
        created = json.loads(sys.stdin.readline())
        tid = created["result"]["terminalId"]

        send({{"jsonrpc": "2.0", "id": 903, "method": "terminal/wait_for_exit", "params": {{"terminalId": tid}}}})
        record({{"waited": json.loads(sys.stdin.readline())}})

        send({{"jsonrpc": "2.0", "id": 904, "method": "terminal/output", "params": {{"terminalId": tid}}}})
        record({{"output": json.loads(sys.stdin.readline())}})

        send({{"jsonrpc": "2.0", "id": 905, "method": "terminal/release", "params": {{"terminalId": tid}}}})
        record({{"released": json.loads(sys.stdin.readline())}})

        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
"#,
            record = record_file.to_string_lossy()
        ),
    );

    let cfg = SessionConfig::new(
        AgentKind::CustomAcp {
            name: "CustomMock".into(),
            program: custom_acp,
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

#[test]
fn unix_telemetry_version_cache_parallel_agy_and_usage_only_skip_redundant_calls() {
    let dir = TempDir::new("unix-telemetry-cache");
    let agy_log = dir.path().join("agy-calls.log");
    let mock_agy = dir.path().join("mock_agy_tel.py");
    write_executable_script(
        &mock_agy,
        &format!(
            r#"#!/usr/bin/env python3
import sys, time

cmd = sys.argv[1] if len(sys.argv) > 1 else ""
with open({log:?}, "a", encoding="utf-8") as f:
    f.write(cmd + "\n")

if cmd == "--version":
    print("1.5.30", flush=True)
elif cmd == "usage":
    time.sleep(0.12)
    print('{{"status":"SUCCESS","command":{{"name":"usage","data":{{"groups":[{{"name":"Gemini Models","buckets":[{{"id":"g5h","window":"5h","remaining_fraction":0.88}}]}}]}}}}}}', flush=True)
elif cmd == "models":
    time.sleep(0.12)
    print("gemini-4-neon-high\tGemini 4 Neon (High)", flush=True)
"#,
            log = agy_log.to_string_lossy()
        ),
    );

    let agy_full = query_agy_telemetry(Some(&mock_agy), &[]);
    assert!(agy_full.installed);
    assert!(agy_full.signed_in);
    assert_eq!(agy_full.version.as_deref(), Some("v1.5.30"));
    assert_eq!(agy_full.quotas.len(), 1);
    assert_eq!(agy_full.models.len(), 1);
    assert_eq!(agy_full.models[0].id, "gemini-4-neon");
    assert!(agy_full.models[0].is_default);

    let agy_fast = query_agy_usage_only(Some(&mock_agy), &agy_full.models, &[]);
    assert!(agy_fast.installed);
    assert!(agy_fast.signed_in);
    assert_eq!(agy_fast.version.as_deref(), Some("v1.5.30"));
    assert_eq!(agy_fast.quotas.len(), 1);
    assert_eq!(agy_fast.models, agy_full.models);

    let agy_calls: Vec<String> = std::fs::read_to_string(&agy_log)
        .expect("read agy log")
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(
        agy_calls
            .iter()
            .filter(|c| c.as_str() == "--version")
            .count(),
        1
    );
    assert_eq!(
        agy_calls.iter().filter(|c| c.as_str() == "models").count(),
        1
    );
    assert_eq!(
        agy_calls.iter().filter(|c| c.as_str() == "usage").count(),
        2
    );

    let codex_log = dir.path().join("codex-calls.log");
    let mock_codex = dir.path().join("mock_codex_tel.py");
    write_executable_script(
        &mock_codex,
        &format!(
            r#"#!/usr/bin/env python3
import json, sys

log_path = {log:?}
if len(sys.argv) > 1 and sys.argv[1] == "--version":
    with open(log_path, "a", encoding="utf-8") as f:
        f.write("--version\n")
    print("codex-cli 0.177.1", flush=True)
    sys.exit(0)

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method", "")
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(method + "\n")
    if method == "initialize":
        print(json.dumps({{"id": msg["id"], "result": {{"userAgent": "mock"}}}}), flush=True)
    elif method == "account/read":
        print(json.dumps({{"id": msg["id"], "result": {{"account": {{"type": "chatgpt", "email": "dev@example.com", "planType": "pro"}}}}}}), flush=True)
    elif method == "account/rateLimits/read":
        print(json.dumps({{"id": msg["id"], "result": {{"rateLimits": {{"secondary": {{"usedPercent": 10, "windowDurationMins": 300}}}}}}}}), flush=True)
    elif method == "model/list":
        print(json.dumps({{"id": msg["id"], "result": {{"data": [{{"id": "gpt-6.2-sol", "displayName": "GPT-6.2-Sol", "isDefault": True, "serviceTiers": [{{"id": "priority", "name": "Fast", "description": "2x speed"}}]}}]}}}}), flush=True)
"#,
            log = codex_log.to_string_lossy()
        ),
    );

    let codex_full = query_codex_telemetry(Some(&mock_codex), &[]);
    assert!(codex_full.installed);
    assert!(codex_full.signed_in);
    assert_eq!(codex_full.version.as_deref(), Some("codex-cli 0.177.1"));
    assert_eq!(codex_full.models.len(), 1);
    assert_eq!(
        codex_full.models[0].fast_tier().map(|t| t.id.as_str()),
        Some("priority")
    );

    let codex_fast = query_codex_usage_only(Some(&mock_codex), &codex_full.models, &[]);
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
        1
    );
    assert_eq!(
        codex_calls
            .iter()
            .filter(|c| c.as_str() == "model/list")
            .count(),
        1
    );
    assert_eq!(
        codex_calls
            .iter()
            .filter(|c| c.as_str() == "account/rateLimits/read")
            .count(),
        2
    );
}

#[test]
fn unix_xdg_pnpm_discovery_and_shim_path_augmentation_work_under_minimal_path() {
    let dir = TempDir::new("xdg-shim-path");
    let minimal_path_dir = dir.path().join("minimal-bin");
    std::fs::create_dir_all(&minimal_path_dir).expect("create minimal bin");

    let home_dir = dir.path().join("home");
    let xdg_data = dir.path().join("xdg-data");

    // 1. Linux 默认 XDG 数据目录 `$HOME/.local/share/pnpm/bin/codex` 可被回退发现，且同目录辅助脚本
    //    在初始 `PATH` 仅指向空目录（隔离宿主机 `/usr/bin/codex`）时也能通过 `PATH` 尾部补全被解析执行。
    let home_pnpm_dir = home_dir.join(".local/share/pnpm/bin");
    let sibling_helper = home_pnpm_dir.join("codex-sibling-helper");
    write_executable_script(&sibling_helper, "#!/bin/sh\necho 'codex-cli 0.177.4'\n");
    let home_pnpm_codex = home_pnpm_dir.join("codex");
    write_executable_script(
        &home_pnpm_codex,
        "#!/bin/sh\nexec codex-sibling-helper \"$@\"\n",
    );

    let env_home_xdg = vec![
        (
            "PATH".into(),
            minimal_path_dir.to_string_lossy().into_owned(),
        ),
        ("HOME".into(), home_dir.to_string_lossy().into_owned()),
        ("XDG_DATA_HOME".into(), String::new()),
        ("PNPM_HOME".into(), String::new()),
        ("VOLTA_HOME".into(), String::new()),
        ("FNM_DIR".into(), String::new()),
        ("CARGO_HOME".into(), String::new()),
        ("NVM_BIN".into(), String::new()),
        ("NVM_DIR".into(), String::new()),
    ];
    let resolved_home =
        resolve_codex_binary(None, &env_home_xdg).expect("discover ~/.local/share/pnpm/bin/codex");
    assert_eq!(resolved_home, home_pnpm_codex);

    let probe = AgentSession::probe_readiness(&AgentKind::Codex, None, &env_home_xdg)
        .expect("probe fallback pnpm shim under isolated minimal PATH");
    assert_eq!(probe.binary, home_pnpm_codex);
    assert_eq!(probe.version.as_deref(), Some("0.177.4"));

    // 2. 显式 `XDG_DATA_HOME` 下的 `pnpm/bin/codex` 优先于 `$HOME/.local/share/pnpm/bin/codex`，
    //    且当初始 `PATH` 不包含 `node` 时自动补充发现的 NVM `node` 目录以支持 `exec node`。
    let nvm_node = home_dir.join(".nvm/versions/node/v22.9.0/bin/node");
    write_executable_script(&nvm_node, "#!/bin/sh\necho 'codex-cli 0.177.9'\n");
    let xdg_pnpm_codex = xdg_data.join("pnpm/bin/codex");
    write_executable_script(
        &xdg_pnpm_codex,
        "#!/bin/sh\nif command -v node >/dev/null 2>&1; then exec node \"$@\"; else exit 127; fi\n",
    );
    let env_xdg_no_node = vec![
        (
            "PATH".into(),
            minimal_path_dir.to_string_lossy().into_owned(),
        ),
        ("HOME".into(), home_dir.to_string_lossy().into_owned()),
        (
            "XDG_DATA_HOME".into(),
            xdg_data.to_string_lossy().into_owned(),
        ),
        ("PNPM_HOME".into(), String::new()),
        ("VOLTA_HOME".into(), String::new()),
        ("FNM_DIR".into(), String::new()),
        ("CARGO_HOME".into(), String::new()),
        ("NVM_BIN".into(), String::new()),
        ("NVM_DIR".into(), String::new()),
    ];
    let resolved_xdg =
        resolve_codex_binary(None, &env_xdg_no_node).expect("discover XDG_DATA_HOME pnpm codex");
    assert_eq!(resolved_xdg, xdg_pnpm_codex);
    let probe_node = AgentSession::probe_readiness(&AgentKind::Codex, None, &env_xdg_no_node)
        .expect("probe fallback pnpm shim invoking user-installed node");
    assert_eq!(probe_node.binary, xdg_pnpm_codex);
    assert_eq!(probe_node.version.as_deref(), Some("0.177.9"));

    // 3. `agy` 支持从 `$XDG_DATA_HOME/antigravity/bin/agy` 回退发现。
    let xdg_agy = xdg_data.join("antigravity/bin/agy");
    write_executable_script(&xdg_agy, "#!/bin/sh\necho '1.5.30'\n");
    let agy_env = vec![
        (
            "PATH".into(),
            minimal_path_dir.to_string_lossy().into_owned(),
        ),
        ("HOME".into(), home_dir.to_string_lossy().into_owned()),
        (
            "XDG_DATA_HOME".into(),
            xdg_data.to_string_lossy().into_owned(),
        ),
        ("GEMINI_HOME".into(), String::new()),
    ];
    let target = resolve_agy_launch(None, &agy_env).expect("discover XDG agy binary");
    assert!(target.is_cli_server);
    assert_eq!(target.program, xdg_agy);
    assert_eq!(
        target.args,
        vec!["acp", "--app-data-dir", "antigravity-acp"]
    );

    // 4. Linux 上回退到独立 `agy_acp_server` 时自动附加 `--uid=` 启动参数。
    #[cfg(target_os = "linux")]
    {
        let standalone = dir.path().join("standalone/agy_acp_server");
        write_executable_script(&standalone, "#!/bin/sh\nexit 0\n");
        let standalone_target =
            resolve_agy_launch(Some(&standalone), &[]).expect("resolve standalone agy_acp_server");
        assert!(!standalone_target.is_cli_server);
        assert_eq!(standalone_target.args, vec!["--uid="]);
    }
}

#[allow(unsafe_code, reason = "测试中通过 kill(pid, 0) 验证孙进程已彻底退出")]
fn unix_pid_alive(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_millis(50);
    loop {
        // SAFETY: 信号 0 仅探测 PID 是否存在，不发送信号也不访问调用方内存。
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return false;
        }
        if Instant::now() >= deadline {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[allow(
    unsafe_code,
    reason = "测试中通过 kill(-pgid, 0) 验证整个独立进程组已彻底退出"
)]
fn unix_process_group_alive(pgid: i32) -> bool {
    // SAFETY: 信号 0 仅探测进程组是否存在，不发送信号也不访问调用方内存。
    let rc = unsafe { libc::kill(-pgid, 0) };
    !(rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
}
