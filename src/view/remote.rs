//! 控制接口在界面线程的一侧：接收连接线程转来的请求，操作会话并返回结果。
use super::TerminalWindow;
use gpui_kit::{Context, Window};
use kototerm::control::{self, Backend};
use serde_json::{Value, json};
use std::time::Duration;

/// 控制接口允许同时存在的会话总数，防止失控的脚本无限开会话。
const MAX_SESSIONS: usize = 32;

/// 控制接口的一次调用：请求，以及把结果送回连接线程的通道。
pub(super) type ControlCall = (Value, std::sync::mpsc::Sender<Result<Value, String>>);

/// 把连接线程上的调用转到界面线程执行。
struct WindowBackend(async_channel::Sender<ControlCall>);

impl Backend for WindowBackend {
    fn call(&self, request: &Value) -> Result<Value, String> {
        let (reply, result) = std::sync::mpsc::channel();
        self.0
            .send_blocking((request.clone(), reply))
            .map_err(|_| "终端窗口已经关闭".to_owned())?;
        result
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "终端窗口没有响应".to_owned())?
    }
}

/// 启动控制接口。失败时终端照常工作，只是不能被外部程序使用。
pub(super) fn start_control() -> (
    Option<control::Server>,
    Option<async_channel::Receiver<ControlCall>>,
) {
    let (calls, receiver) = async_channel::bounded(64);
    let server = control::socket_path(std::process::id())
        .ok_or_else(|| std::io::Error::other("没有 HOME"))
        .and_then(|path| control::Server::start(path, std::sync::Arc::new(WindowBackend(calls))));
    match server {
        Ok(server) => (Some(server), Some(receiver)),
        Err(error) => {
            eprintln!("控制接口不可用：{error}");
            (None, None)
        }
    }
}

impl TerminalWindow {
    pub(super) fn serve_control(
        &mut self,
        calls: async_channel::Receiver<ControlCall>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            while let Ok((request, reply)) = calls.recv().await {
                let result = window_handle
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.control(&request, window, cx))
                    })
                    .map_err(|_| "终端窗口已经关闭".to_owned())
                    .and_then(|result| result.map_err(|_| "终端窗口已经关闭".to_owned()))
                    .and_then(|result| result);
                let _ = reply.send(result);
            }
        })
        .detach();
    }

    pub(super) fn session_info(&self, index: usize) -> Value {
        let pane = &self.panes[index];
        json!({
            "session": pane.id,
            "title": pane.title(self.home.as_deref()),
            "cwd": pane.cwd().display().to_string(),
            "state": pane.state_name(),
            "command": pane.observer.command(),
            "exit_code": pane.observer.last_status(),
            "last_sequence": pane.observer.last_sequence(),
            "agent": pane.agent,
            "active": index == self.active,
            "rows": self.grid_size.rows,
            "columns": self.grid_size.columns,
        })
    }

    /// 执行控制接口的一个基本操作。读取对所有会话开放；
    /// 输入和关闭只对通过接口打开的会话开放，用户自己的会话不会被外部程序操作。
    pub(super) fn control(
        &mut self,
        request: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let op = request["op"].as_str().unwrap_or_default();
        match op {
            "list" => {
                let sessions: Vec<_> = (0..self.panes.len())
                    .map(|index| self.session_info(index))
                    .collect();
                return Ok(json!({"sessions": sessions}));
            }
            "open" => {
                if self.panes.len() >= MAX_SESSIONS {
                    return Err(format!(
                        "会话数量已到上限（{MAX_SESSIONS}），先关闭不用的会话"
                    ));
                }
                let directory = match request["cwd"].as_str() {
                    Some(path) if std::path::Path::new(path).is_dir() => path.into(),
                    Some(path) => return Err(format!("目录不存在：{path}")),
                    None => kototerm::pty::launch_directory(),
                };
                let name: String = request["name"]
                    .as_str()
                    .unwrap_or("agent")
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(32)
                    .collect();
                let name = if name.trim().is_empty() {
                    "agent".to_owned()
                } else {
                    name.trim().to_owned()
                };
                // 在后台打开：不打断用户正在看的会话，侧栏里能看到它出现。
                let id = self.open_pane(directory, Some(name), false, window, cx);
                return Ok(json!({"session": id}));
            }
            _ => {}
        }
        let id = request["session"]
            .as_u64()
            .ok_or("缺少 session（会话编号）")?;
        let index = self
            .panes
            .iter()
            .position(|pane| pane.id as u64 == id)
            .ok_or_else(|| format!("没有会话 {id}"))?;
        let owned = self.panes[index].agent.is_some();
        let read_only =
            || format!("会话 {id} 是用户的会话，只能读取。用 open 打开自己的会话再操作。");
        let pane = &mut self.panes[index];
        match op {
            "info" => Ok(self.session_info(index)),
            "screen" => Ok(json!({
                "text": pane.screen_text(),
                "rows": self.grid_size.rows,
                "columns": self.grid_size.columns,
            })),
            "history" => {
                let limit = request["limit"].as_u64().unwrap_or(20).min(200) as usize;
                let records: Vec<_> = pane
                    .observer
                    .records(limit)
                    .iter()
                    .map(control::record_json)
                    .collect();
                Ok(json!({"records": records}))
            }
            "record" => {
                let sequence = request["sequence"].as_u64().unwrap_or(0);
                let record = pane.observer.record(sequence);
                Ok(json!({"record": record.as_ref().map(control::record_json)}))
            }
            "write" => {
                if !owned {
                    return Err(read_only());
                }
                let text = request["text"].as_str().ok_or("缺少 text")?;
                if text.len() > 1024 * 1024 {
                    return Err("一次输入不能超过 1 MiB".into());
                }
                if !pane.write(text.as_bytes()) {
                    return Err(format!("会话 {id} 已经结束"));
                }
                cx.notify();
                Ok(json!({}))
            }
            "close" => {
                if !owned {
                    return Err(read_only());
                }
                self.close_pane_at(index, window, cx);
                Ok(json!({}))
            }
            other => Err(format!("未知的操作：{other}")),
        }
    }
}
