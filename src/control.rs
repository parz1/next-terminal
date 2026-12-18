//! 本地控制接口：让其他程序（主要是编码 agent）通过 Unix socket 使用这个终端。
//!
//! 协议是一行一个 JSON：请求 `{"op": "...", ...}`，回复 `{"ok": true, ...}` 或
//! `{"ok": false, "error": "..."}`。一条连接可以连续发多个请求。
//!
//! 基本操作（list、open、info、screen、history、record、write、close）由界面线程上的
//! `Backend` 执行，权限也在那里判断；`run` 和 `wait` 在连接线程里用轮询组合出来，
//! 这样界面线程上的每次调用都是立即返回的。
use crate::shell_observer::CommandRecord;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 会话里的程序通过这个环境变量找到控制接口。
pub const SOCKET_ENV: &str = "NEXT_TERMINAL_SOCKET";
/// 会话自己的编号。
pub const SESSION_ENV: &str = "NEXT_TERMINAL_SESSION";

/// `run` 默认等待命令结束的时间与上限。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_TIMEOUT: Duration = Duration::from_secs(3600);
/// 新开的会话等 shell 第一次出现提示符的时间。
const PROMPT_TIMEOUT: Duration = Duration::from_secs(10);

/// 界面一侧的实现。调用来自连接线程，必须很快返回。
pub trait Backend: Send + Sync + 'static {
    fn call(&self, request: &Value) -> Result<Value, String>;
}

/// 控制接口的 socket 所在目录：只有当前用户可以进入。
pub fn socket_directory() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/NextTerminal"))
}

pub fn socket_path(pid: u32) -> Option<PathBuf> {
    Some(socket_directory()?.join(format!("control-{pid}.sock")))
}

/// 客户端查找正在运行的终端：优先环境变量，其次是目录里最新且能连上的 socket。
pub fn discover() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(SOCKET_ENV).filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let mut sockets: Vec<_> = std::fs::read_dir(socket_directory()?)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".sock"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    sockets.sort();
    sockets
        .into_iter()
        .rev()
        .map(|(_, path)| path)
        .find(|path| UnixStream::connect(path).is_ok())
}

/// 发送一个请求并等待回复。
pub fn request(path: &Path, request: &Value) -> std::io::Result<Value> {
    let mut stream = UnixStream::connect(path)?;
    stream.write_all(format!("{request}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(&line).map_err(std::io::Error::other)
}

pub fn record_json(record: &CommandRecord) -> Value {
    json!({
        "sequence": record.sequence,
        "command": record.command,
        "cwd": record.cwd,
        "output": record.output,
        "truncated": record.truncated,
        "fullscreen": record.fullscreen,
        "exit_code": record.exit_code,
        "running": record.running,
        "started_ms": record.started_ms,
        "finished_ms": record.finished_ms,
        "duration_ms": record.finished_ms.map(|finished| finished.saturating_sub(record.started_ms)),
    })
}

pub struct Server {
    path: PathBuf,
}

impl Server {
    /// 在 `path` 上监听。目录设为仅当前用户可进入，socket 仅当前用户可读写。
    pub fn start(path: PathBuf, backend: Arc<dyn Backend>) -> std::io::Result<Self> {
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)?;
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
            remove_stale_sockets(directory);
        }
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        std::thread::Builder::new()
            .name("control-listener".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let backend = backend.clone();
                    let _ = std::thread::Builder::new()
                        .name("control-connection".into())
                        .spawn(move || serve(stream, &*backend));
                }
            })?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 上次异常退出留下的 socket 已经连不上，启动时顺手清掉。
fn remove_stale_sockets(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "sock")
            && UnixStream::connect(&path).is_err()
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn serve(stream: UnixStream, backend: &dyn Backend) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(request) => handle(backend, &request),
            Err(error) => Err(format!("请求不是合法的 JSON：{error}")),
        };
        let reply = match reply {
            Ok(Value::Object(mut fields)) => {
                fields.insert("ok".into(), Value::Bool(true));
                Value::Object(fields)
            }
            Ok(value) => json!({"ok": true, "value": value}),
            Err(error) => json!({"ok": false, "error": error}),
        };
        if writer.write_all(format!("{reply}\n").as_bytes()).is_err() {
            break;
        }
    }
}

/// 处理一个请求。公开出来是为了不经过 socket 直接测试。
pub fn handle(backend: &dyn Backend, request: &Value) -> Result<Value, String> {
    match request["op"].as_str() {
        Some("run") => run(backend, request),
        Some("wait") => wait(backend, request),
        Some("list" | "open" | "info" | "screen" | "history" | "record" | "write" | "close") => {
            backend.call(request)
        }
        Some(other) => Err(format!("未知的操作：{other}")),
        None => Err("缺少 op".into()),
    }
}

fn session(request: &Value) -> Result<u64, String> {
    request["session"]
        .as_u64()
        .ok_or_else(|| "缺少 session（会话编号）".to_owned())
}

fn timeout(request: &Value) -> Duration {
    request["timeout_ms"]
        .as_u64()
        .map_or(DEFAULT_TIMEOUT, Duration::from_millis)
        .min(MAX_TIMEOUT)
}

/// 轮询间隔从 20ms 逐渐放宽到 100ms：短命令回得快，长命令不占界面线程。
fn pause(started: Instant) {
    let elapsed = started.elapsed();
    std::thread::sleep(if elapsed < Duration::from_millis(500) {
        Duration::from_millis(20)
    } else {
        Duration::from_millis(100)
    });
}

/// 等到 shell 停在提示符。正在运行命令时立即报错，不排队。
fn wait_for_prompt(backend: &dyn Backend, session: u64) -> Result<Value, String> {
    let started = Instant::now();
    loop {
        let info = backend.call(&json!({"op": "info", "session": session}))?;
        match info["state"].as_str() {
            Some("prompt") => return Ok(info),
            Some("running") => {
                return Err(format!(
                    "会话 {session} 正在运行命令：{}。先 wait 等它结束，或用 write 发送输入。",
                    info["command"].as_str().unwrap_or("（未知）")
                ));
            }
            Some("ended") => return Err(format!("会话 {session} 已经结束")),
            _ if started.elapsed() > PROMPT_TIMEOUT => {
                return Err(format!(
                    "会话 {session} 没有报告提示符（shell 集成不可用）。可以用 write 和 screen 直接读写。"
                ));
            }
            _ => pause(started),
        }
    }
}

/// 在会话里执行一条命令并等它结束，返回这条命令的记录。
/// 超时不会终止命令：返回到目前为止的输出和 `timed_out: true`。
fn run(backend: &dyn Backend, request: &Value) -> Result<Value, String> {
    let session = session(request)?;
    let command = request["command"]
        .as_str()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .ok_or("缺少 command")?;
    let limit = timeout(request);
    let info = wait_for_prompt(backend, session)?;
    let baseline = info["last_sequence"].as_u64().unwrap_or(0);
    // 多行命令用括号粘贴送入，shell 把它当成一条命令执行，只产生一条记录。
    let text = if command.contains('\n') {
        format!("\x1b[200~{command}\x1b[201~\r")
    } else {
        format!("{command}\r")
    };
    backend.call(&json!({"op": "write", "session": session, "text": text}))?;
    let started = Instant::now();
    let mut latest = Value::Null;
    loop {
        let reply = backend.call(&json!({
            "op": "record", "session": session, "sequence": baseline + 1,
        }))?;
        if !reply["record"].is_null() {
            latest = reply["record"].clone();
            if latest["running"] == Value::Bool(false) {
                return Ok(json!({"record": latest, "timed_out": false}));
            }
        }
        if started.elapsed() > limit {
            return Ok(json!({"record": latest, "timed_out": true}));
        }
        pause(started);
    }
}

/// 等会话里正在运行的命令结束，返回最近一条命令的记录。
fn wait(backend: &dyn Backend, request: &Value) -> Result<Value, String> {
    let session = session(request)?;
    let limit = timeout(request);
    let started = Instant::now();
    loop {
        let info = backend.call(&json!({"op": "info", "session": session}))?;
        let running = info["state"] == "running";
        if !running || started.elapsed() > limit {
            let sequence = info["last_sequence"].as_u64().unwrap_or(0);
            let record = backend.call(&json!({
                "op": "record", "session": session, "sequence": sequence,
            }))?;
            return Ok(json!({"record": record["record"], "timed_out": running}));
        }
        pause(started);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 模拟一个会话：写入命令后，再被查询 `polls` 次才算结束。
    #[derive(Default)]
    struct Fake {
        state: Mutex<FakeState>,
    }

    #[derive(Default)]
    struct FakeState {
        sequence: u64,
        command: Option<String>,
        remaining_polls: u32,
        polls_per_command: u32,
        written: Vec<String>,
        integrated: bool,
    }

    impl Fake {
        fn new(polls_per_command: u32) -> Self {
            let fake = Self::default();
            {
                let mut state = fake.state.lock().unwrap();
                state.polls_per_command = polls_per_command;
                state.integrated = true;
            }
            fake
        }
    }

    impl Backend for Fake {
        fn call(&self, request: &Value) -> Result<Value, String> {
            let mut state = self.state.lock().unwrap();
            if request["session"].as_u64() != Some(7) {
                return Err("没有这个会话".into());
            }
            match request["op"].as_str().unwrap() {
                "info" => Ok(json!({
                    "state": if !state.integrated {
                        "unknown"
                    } else if state.command.is_some() {
                        "running"
                    } else {
                        "prompt"
                    },
                    "command": state.command,
                    "last_sequence": state.sequence,
                })),
                "write" => {
                    let text = request["text"].as_str().unwrap().to_owned();
                    state.written.push(text.clone());
                    state.sequence += 1;
                    state.command = Some(text.trim_end().to_owned());
                    state.remaining_polls = state.polls_per_command;
                    Ok(json!({}))
                }
                "record" => {
                    let sequence = request["sequence"].as_u64().unwrap();
                    if sequence == 0 || sequence > state.sequence {
                        return Ok(json!({"record": null}));
                    }
                    if sequence == state.sequence && state.command.is_some() {
                        if state.remaining_polls == 0 {
                            state.command = None;
                        } else {
                            state.remaining_polls -= 1;
                        }
                    }
                    let running = sequence == state.sequence && state.command.is_some();
                    Ok(json!({"record": {
                        "sequence": sequence,
                        "running": running,
                        "output": if running { "partial" } else { "done" },
                        "exit_code": if running { Value::Null } else { json!(0) },
                    }}))
                }
                other => Err(format!("unexpected {other}")),
            }
        }
    }

    #[test]
    fn run_writes_the_command_and_returns_its_finished_record() {
        let fake = Fake::new(3);
        let reply = handle(
            &fake,
            &json!({"op": "run", "session": 7, "command": "  cargo test  "}),
        )
        .unwrap();
        assert_eq!(reply["timed_out"], false);
        assert_eq!(reply["record"]["sequence"], 1);
        assert_eq!(reply["record"]["output"], "done");
        assert_eq!(reply["record"]["exit_code"], 0);
        assert_eq!(fake.state.lock().unwrap().written, ["cargo test\r"]);
    }

    #[test]
    fn multi_line_commands_are_sent_as_one_bracketed_paste() {
        let fake = Fake::new(0);
        handle(
            &fake,
            &json!({"op": "run", "session": 7, "command": "for i in 1 2\ndo echo $i\ndone"}),
        )
        .unwrap();
        assert_eq!(
            fake.state.lock().unwrap().written,
            ["\x1b[200~for i in 1 2\ndo echo $i\ndone\x1b[201~\r"]
        );
    }

    #[test]
    fn run_times_out_with_partial_output_and_refuses_a_busy_session() {
        let fake = Fake::new(u32::MAX);
        let reply = handle(
            &fake,
            &json!({"op": "run", "session": 7, "command": "sleep 100", "timeout_ms": 60}),
        )
        .unwrap();
        assert_eq!(reply["timed_out"], true);
        assert_eq!(reply["record"]["running"], true);
        assert_eq!(reply["record"]["output"], "partial");
        // 上一条还在跑：不排队，直接说明原因，也不写入任何东西。
        let error =
            handle(&fake, &json!({"op": "run", "session": 7, "command": "ls"})).unwrap_err();
        assert!(error.contains("sleep 100"), "{error}");
        assert_eq!(fake.state.lock().unwrap().written.len(), 1);
    }

    #[test]
    fn wait_returns_once_the_running_command_finishes() {
        let fake = Fake::new(u32::MAX);
        handle(
            &fake,
            &json!({"op": "run", "session": 7, "command": "make", "timeout_ms": 0}),
        )
        .unwrap();
        let waiting = handle(
            &fake,
            &json!({"op": "wait", "session": 7, "timeout_ms": 30}),
        )
        .unwrap();
        assert_eq!(waiting["timed_out"], true);
        fake.state.lock().unwrap().command = None;
        let finished = handle(&fake, &json!({"op": "wait", "session": 7})).unwrap();
        assert_eq!(finished["timed_out"], false);
        assert_eq!(finished["record"]["running"], false);
    }

    #[test]
    fn invalid_requests_are_rejected_with_a_reason() {
        let fake = Fake::new(0);
        assert!(handle(&fake, &json!({})).unwrap_err().contains("op"));
        assert!(
            handle(&fake, &json!({"op": "reboot"}))
                .unwrap_err()
                .contains("reboot")
        );
        assert!(
            handle(&fake, &json!({"op": "run", "command": "ls"}))
                .unwrap_err()
                .contains("session")
        );
        assert!(
            handle(&fake, &json!({"op": "run", "session": 7, "command": "  "}))
                .unwrap_err()
                .contains("command")
        );
        assert!(handle(&fake, &json!({"op": "run", "session": 8, "command": "ls"})).is_err());
    }

    #[test]
    fn requests_round_trip_over_a_private_socket() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("control").join("test.sock");
        let server = Server::start(path.clone(), Arc::new(Fake::new(1))).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(&path), 0o600);

        let reply = request(&path, &json!({"op": "run", "session": 7, "command": "ls"})).unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["record"]["output"], "done");
        let reply = request(&path, &json!({"op": "nope"})).unwrap();
        assert_eq!(reply["ok"], false);

        // 一条连接可以连续发多个请求；坏的一行不影响后面的。
        let mut stream = UnixStream::connect(&path).unwrap();
        stream
            .write_all(b"not json\n{\"op\":\"info\",\"session\":7}\n")
            .unwrap();
        let mut lines = BufReader::new(stream).lines();
        let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        let second: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(first["ok"], false);
        assert_eq!(second["state"], "prompt");

        drop(server);
        assert!(!path.exists());
    }
}
