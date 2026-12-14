//! 共享的换行分隔 JSON（`NDJSON`）RPC 传输层。
//!
//! 同时支持两类协议帧：
//! - **无 `jsonrpc` 头模式**（[`RpcMode::Frameless`]）：匹配 `codex app-server --stdio`，请求帧为
//!   `{id, method, params}`，无 `"jsonrpc": "2.0"` 字段。
//! - **JSON-RPC 2.0 模式**（[`RpcMode::JsonRpc2`]）：匹配 `agy acp` 与通用 ACP 服务器，出站帧携带
//!   `"jsonrpc": "2.0"`。
//!
//! 入站帧完全依据字段存在性分发（与 `codexappserver/rpc.go` 一致）：
//! - `id` 存在且 `method` 存在：服务端向客户端发起的请求（审批、`fs/*`、`terminal/*`），
//!   在独立线程中异步处理并经由独立的写锁回复，绝不阻塞读循环；
//! - `id` 存在且 `method` 缺失：对客户端请求的响应，立即唤醒对应等待中的调用方；
//! - `id` 缺失且 `method` 存在：服务端通知，经由按字节限流（32 MiB）的解耦队列转发，
//!   防止突发通知阻塞响应关联；
//! - 遇到 EOF 或读取错误时立即唤醒所有挂起中的请求，防止调用方在已退出进程上永久阻塞。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use winc_config::Json;

use crate::types::AgentError;

/// 单帧 `NDJSON` 允许的最大字节数（64 MiB），避免大 diff 或长输出在行中截断。
pub(crate) const MAX_FRAME_BYTES: usize = 64 << 20;

/// 通知解耦队列允许占用的最大字节数（32 MiB），与 `codexappserver/rpc.go` 一致。
const MAX_NOTIFICATION_QUEUED_BYTES: usize = 32 << 20;

/// 单条通知在队列字节统计中的固定元数据开销。
const NOTIFICATION_QUEUE_OVERHEAD: usize = 64;

/// RPC 出站帧格式模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpcMode {
    /// 不附带 `"jsonrpc"` 字段（适用于 `codex app-server`）。
    Frameless,
    /// 附带 `"jsonrpc": "2.0"` 字段（适用于 `agy acp` 及通用 ACP 服务器）。
    JsonRpc2,
}

/// 服务端发来的通知帧（无 `id`，有 `method`）。
#[derive(Debug, Clone)]
pub struct RpcNotification {
    /// 通知方法名。
    pub method: String,
    /// 可选参数值。
    pub params: Json,
}

/// 服务端向客户端发起的请求帧（同时包含 `id` 与 `method`）。
#[derive(Debug, Clone)]
pub struct RpcServerRequest {
    /// 原始 `id`（可能是数字或字符串，回复时原样回传）。
    pub id: Json,
    /// 请求方法名。
    pub method: String,
    /// 可选参数值。
    pub params: Json,
}

/// 服务端请求处理器返回的结果：成功返回 `result` JSON，失败返回 `(code, message)` 错误对象。
pub type ServerRequestResult = Result<Json, (i64, String)>;

/// 服务端请求处理回调。
pub type ServerRequestHandler =
    Arc<dyn Fn(RpcServerRequest) -> ServerRequestResult + Send + Sync + 'static>;

/// 读循环退出（EOF 或读错误）时的通知回调。
pub type EofHandler = Arc<dyn Fn(Option<String>) + Send + Sync + 'static>;

/// 按请求 ID 键化的内部查找键（兼容整数 ID 与字符串 ID）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RequestIdKey {
    Int(i64),
    Text(String),
}

impl RequestIdKey {
    fn from_json(value: &Json) -> Option<Self> {
        match value {
            Json::Number(n) if n.is_finite() && n.fract() == 0.0 => Some(Self::Int(*n as i64)),
            Json::String(s) if !s.is_empty() => Some(Self::Text(s.clone())),
            _ => None,
        }
    }
}

/// 响应结果：成功携带 `result`，失败携带 [`AgentError`]。
type PendingSender = mpsc::Sender<Result<Json, AgentError>>;

/// 受互斥锁保护的挂起请求表。
struct PendingState {
    closed: bool,
    close_reason: Option<String>,
    pending: HashMap<RequestIdKey, PendingSender>,
}

/// 按字节限流的解耦通知队列：读循环与通知消费者彻底解耦。
struct NotificationQueue {
    state: Mutex<NotificationQueueInner>,
    not_empty: Condvar,
    not_full: Condvar,
}

struct NotificationQueueInner {
    items: VecDeque<(RpcNotification, usize)>,
    queued_bytes: usize,
    closed: bool,
}

impl NotificationQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(NotificationQueueInner {
                items: VecDeque::new(),
                queued_bytes: 0,
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
        }
    }

    fn push(&self, notification: RpcNotification, approx_bytes: usize) {
        let size = NOTIFICATION_QUEUE_OVERHEAD.saturating_add(approx_bytes);
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        while !guard.closed && guard.queued_bytes >= MAX_NOTIFICATION_QUEUED_BYTES {
            guard = match self.not_full.wait(guard) {
                Ok(g) => g,
                Err(_) => return,
            };
        }
        if guard.closed {
            return;
        }
        guard.queued_bytes = guard.queued_bytes.saturating_add(size);
        guard.items.push_back((notification, size));
        self.not_empty.notify_one();
    }

    fn pop_blocking(&self) -> Option<RpcNotification> {
        let Ok(mut guard) = self.state.lock() else {
            return None;
        };
        loop {
            if let Some((item, size)) = guard.items.pop_front() {
                guard.queued_bytes = guard.queued_bytes.saturating_sub(size);
                self.not_full.notify_one();
                return Some(item);
            }
            if guard.closed {
                return None;
            }
            guard = match self.not_empty.wait(guard) {
                Ok(g) => g,
                Err(_) => return None,
            };
        }
    }

    fn close(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.closed = true;
            self.not_empty.notify_all();
            self.not_full.notify_all();
        }
    }
}

/// 活跃的 `NDJSON` RPC 连接。
///
/// 写锁与读循环完全分离，可在多条并发请求、通知突发与服务端反向请求同时发生时安全运行。
pub struct RpcConnection {
    mode: RpcMode,
    next_id: AtomicI64,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    pending: Arc<Mutex<PendingState>>,
    notifications: Arc<NotificationQueue>,
}

impl RpcConnection {
    /// 基于任意 `Write + Send` 与 `Read + Send` 管道建立 `NDJSON` RPC 连接并启动读循环线程。
    ///
    /// 返回 `(connection, notification_rx)`：调用方可在独立泵线程中消费 `notification_rx`。
    #[must_use]
    pub fn start(
        mode: RpcMode,
        writer: Box<dyn Write + Send>,
        reader: Box<dyn Read + Send>,
        on_server_request: ServerRequestHandler,
        on_eof: Option<EofHandler>,
    ) -> (Arc<Self>, RpcNotificationReceiver) {
        let conn = Arc::new(Self {
            mode,
            next_id: AtomicI64::new(0),
            writer: Arc::new(Mutex::new(Some(writer))),
            pending: Arc::new(Mutex::new(PendingState {
                closed: false,
                close_reason: None,
                pending: HashMap::new(),
            })),
            notifications: Arc::new(NotificationQueue::new()),
        });

        let reader_conn = Arc::clone(&conn);
        let _ = std::thread::Builder::new()
            .name("wincco-agent-rpc-read".into())
            .spawn(move || {
                reader_conn.read_loop(reader, on_server_request, on_eof);
            });

        let rx = RpcNotificationReceiver {
            queue: Arc::clone(&conn.notifications),
        };
        (conn, rx)
    }

    /// 发送客户端到服务端的请求并等待对应响应；`timeout` 为 `None` 时持续等待直至响应或连接关闭。
    ///
    /// # Errors
    ///
    /// 当连接已关闭、写入管道失败、等待超时或服务端返回 RPC 错误时返回 [`AgentError`]。
    pub fn request(
        &self,
        method: &str,
        params: Option<Json>,
        timeout: Option<Duration>,
    ) -> Result<Json, AgentError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let key = RequestIdKey::Int(id);
        let (tx, rx) = mpsc::channel();

        {
            let mut guard = self
                .pending
                .lock()
                .map_err(|_| AgentError::Closed("RPC 状态锁已损坏".into()))?;
            if guard.closed {
                let reason = guard
                    .close_reason
                    .clone()
                    .unwrap_or_else(|| "连接已关闭".into());
                return Err(AgentError::Closed(format!("{method}: {reason}")));
            }
            guard.pending.insert(key.clone(), tx);
        }

        let mut frame = BTreeMap::new();
        if self.mode == RpcMode::JsonRpc2 {
            frame.insert("jsonrpc".into(), Json::String("2.0".into()));
        }
        frame.insert("id".into(), Json::Number(id as f64));
        frame.insert("method".into(), Json::String(method.into()));
        if let Some(p) = params {
            frame.insert("params".into(), p);
        }

        if let Err(err) = self.write_json(&Json::Object(frame)) {
            if let Ok(mut guard) = self.pending.lock() {
                guard.pending.remove(&key);
            }
            return Err(err);
        }

        match timeout {
            Some(dur) => match rx.recv_timeout(dur) {
                Ok(res) => res,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Ok(mut guard) = self.pending.lock() {
                        guard.pending.remove(&key);
                    }
                    Err(AgentError::Timeout(format!(
                        "{method} 在 {}s 内未收到响应",
                        dur.as_secs()
                    )))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    Err(AgentError::Closed(format!("{method}: RPC 连接已关闭")))
                }
            },
            None => match rx.recv() {
                Ok(res) => res,
                Err(_) => Err(AgentError::Closed(format!("{method}: RPC 连接已关闭"))),
            },
        }
    }

    /// 发送客户端到服务端的单向通知（不附带 `id`，不等待响应）。
    ///
    /// # Errors
    ///
    /// 当写入管道失败或连接已关闭时返回 [`AgentError`]。
    pub fn notify(&self, method: &str, params: Option<Json>) -> Result<(), AgentError> {
        let mut frame = BTreeMap::new();
        if self.mode == RpcMode::JsonRpc2 {
            frame.insert("jsonrpc".into(), Json::String("2.0".into()));
        }
        frame.insert("method".into(), Json::String(method.into()));
        if let Some(p) = params {
            frame.insert("params".into(), p);
        }
        self.write_json(&Json::Object(frame))
    }

    /// 关闭写端（关闭子进程 `stdin`），触发服务端优雅退出。
    pub fn close_write(&self) {
        if let Ok(mut guard) = self.writer.lock()
            && let Some(mut w) = guard.take()
        {
            let _ = w.flush();
        }
    }

    fn write_json(&self, value: &Json) -> Result<(), AgentError> {
        let mut line = value.compact();
        line.push('\n');
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| AgentError::Closed("RPC 写锁已损坏".into()))?;
        let Some(writer) = guard.as_mut() else {
            return Err(AgentError::Closed("RPC 写端已关闭".into()));
        };
        writer.write_all(line.as_bytes())?;
        writer.flush()?;
        Ok(())
    }

    fn read_loop(
        self: Arc<Self>,
        reader: Box<dyn Read + Send>,
        on_server_request: ServerRequestHandler,
        on_eof: Option<EofHandler>,
    ) {
        let mut br = BufReader::with_capacity(64 << 10, reader);
        let mut line_buf = Vec::new();
        let mut read_error: Option<String> = None;

        loop {
            match read_ndjson_line(&mut br, &mut line_buf, MAX_FRAME_BYTES) {
                Ok(LineRead::Eof) => break,
                Ok(LineRead::TooLarge) => {
                    // 单帧超出 64 MiB 上限：已完整丢弃至行尾，保持连接继续运行。
                    continue;
                }
                Ok(LineRead::Line) => {
                    if line_buf.is_empty() {
                        continue;
                    }
                    let Ok(text) = std::str::from_utf8(&line_buf) else {
                        continue;
                    };
                    let Some(parsed) = Json::parse(text) else {
                        // 单条不可解析帧绝不杀死整条连接（与 codexappserver/rpc.go 一致）。
                        continue;
                    };
                    self.dispatch_frame(parsed, text.len(), &on_server_request);
                }
                Err(err) => {
                    read_error = Some(err.to_string());
                    break;
                }
            }
        }

        // 读循环结束：立即关闭并唤醒所有挂起中的请求，防止任何调用方永久死锁。
        let pending_senders = {
            if let Ok(mut guard) = self.pending.lock() {
                guard.closed = true;
                guard.close_reason = read_error.clone();
                std::mem::take(&mut guard.pending)
            } else {
                HashMap::new()
            }
        };
        let reason = read_error
            .clone()
            .unwrap_or_else(|| "对端已关闭输出流（EOF）".into());
        for (_, tx) in pending_senders {
            let _ = tx.send(Err(AgentError::Closed(reason.clone())));
        }
        self.notifications.close();

        if let Some(callback) = on_eof {
            callback(read_error);
        }
    }

    fn dispatch_frame(
        self: &Arc<Self>,
        frame: Json,
        raw_len: usize,
        on_server_request: &ServerRequestHandler,
    ) {
        let Some(obj) = frame.as_object() else {
            return;
        };
        let id = obj.get("id").filter(|v| !matches!(v, Json::Null)).cloned();
        let method = obj
            .get("method")
            .and_then(Json::as_str)
            .filter(|m| !m.is_empty())
            .map(ToOwned::to_owned);

        match (id, method) {
            // 1. 服务端 -> 客户端请求：在独立线程异步应答，绝不阻塞读循环。
            (Some(req_id), Some(req_method)) => {
                let params = obj.get("params").cloned().unwrap_or(Json::Null);
                let handler = Arc::clone(on_server_request);
                let conn = Arc::clone(self);
                let _ = std::thread::Builder::new()
                    .name("wincco-agent-rpc-reply".into())
                    .spawn(move || {
                        let req = RpcServerRequest {
                            id: req_id.clone(),
                            method: req_method,
                            params,
                        };
                        let reply = handler(req);
                        conn.send_server_reply(req_id, reply);
                    });
            }
            // 2. 服务端对客户端请求的响应：按 id 关联并唤醒等待者。
            (Some(resp_id), None) => {
                let Some(key) = RequestIdKey::from_json(&resp_id) else {
                    return;
                };
                let sender = self
                    .pending
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.pending.remove(&key));
                let Some(tx) = sender else {
                    return;
                };
                if let Some(err_val) = obj.get("error").filter(|v| !matches!(v, Json::Null)) {
                    let code = err_val
                        .get("code")
                        .and_then(Json::as_number)
                        .map_or(-32000, |n| n as i64);
                    let message = err_val
                        .get("message")
                        .and_then(Json::as_str)
                        .unwrap_or("未知 RPC 错误")
                        .to_owned();
                    let _ = tx.send(Err(AgentError::Rpc { code, message }));
                } else {
                    let result = obj.get("result").cloned().unwrap_or(Json::Null);
                    let _ = tx.send(Ok(result));
                }
            }
            // 3. 服务端单向通知：推入解耦的字节限流队列。
            (None, Some(notif_method)) => {
                let params = obj.get("params").cloned().unwrap_or(Json::Null);
                self.notifications.push(
                    RpcNotification {
                        method: notif_method,
                        params,
                    },
                    raw_len,
                );
            }
            (None, None) => {}
        }
    }

    fn send_server_reply(&self, id: Json, result: ServerRequestResult) {
        let mut frame = BTreeMap::new();
        if self.mode == RpcMode::JsonRpc2 {
            frame.insert("jsonrpc".into(), Json::String("2.0".into()));
        }
        frame.insert("id".into(), id);
        match result {
            Ok(val) => {
                frame.insert("result".into(), val);
            }
            Err((code, message)) => {
                frame.insert(
                    "error".into(),
                    Json::object([
                        ("code", Json::Number(code as f64)),
                        ("message", Json::String(message)),
                    ]),
                );
            }
        }
        let _ = self.write_json(&Json::Object(frame));
    }
}

/// 通知队列的阻塞读取端，供后端事件归一化泵线程顺序消费。
pub struct RpcNotificationReceiver {
    queue: Arc<NotificationQueue>,
}

impl RpcNotificationReceiver {
    /// 阻塞接收下一条通知；当连接关闭且队列排空后返回 `None`。
    #[must_use]
    pub fn recv(&self) -> Option<RpcNotification> {
        self.queue.pop_blocking()
    }
}

/// 读取一行 `NDJSON` 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineRead {
    Line,
    TooLarge,
    Eof,
}

/// 读取一条换行分隔（`\n`）的帧，裁剪末尾 `\r\n`；超出 `max_bytes` 时排空本行并返回 `TooLarge`。
fn read_ndjson_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<LineRead> {
    buf.clear();
    let mut total = 0usize;
    let mut too_large = false;

    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            if total == 0 {
                return Ok(LineRead::Eof);
            }
            break;
        }

        let (take, found_nl) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };

        total = total.saturating_add(take);
        if total > max_bytes {
            too_large = true;
            buf.clear();
        } else if !too_large {
            buf.extend_from_slice(&available[..take]);
        }

        reader.consume(take);
        if found_nl {
            break;
        }
    }

    if too_large {
        return Ok(LineRead::TooLarge);
    }

    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    Ok(LineRead::Line)
}
