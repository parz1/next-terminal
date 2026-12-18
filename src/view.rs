//! 终端窗口：标题栏、（多于一个会话时的）会话侧栏和当前会话的网格，以及 Cmd+P 总览。
//! 会话本身在 `pane`，绘制细节在 `grid`，按键编码在 `keys`，颜色尺寸在 `theme`。
use crate::chrome::split_path;
use crate::grid::{self, CellMetrics, CursorFocus, GridMetrics};
use crate::keys::{is_text_input, key_bytes, paste_bytes, scroll_lines, wheel_bytes};
use crate::pane::{Lifecycle, Pane, Status};
use crate::theme::{Metrics, Rgb, Theme, color, tint};
use alacritty_terminal::Term;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::{TermMode, viewport_to_point};
use alacritty_terminal::vte::ansi::{ClearMode, Handler};
use gpui_kit::{
    AnyElement, Bounds, ClipboardItem, Context, Div, ElementInputHandler, EntityInputHandler,
    FocusHandle, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Render,
    UTF16Selection, Window, canvas, div, fill, point, prelude::*, px, size,
};
use kototerm::control::{self, Backend};
use kototerm::screen::GridSize;
use serde_json::{Value, json};
use std::ops::Range;
use std::time::{Duration, Instant};

/// 调整窗口时行列提示停留的时间。
const SIZE_HINT: Duration = Duration::from_millis(900);
/// 总览卡片里预览的行数。
const PREVIEW_LINES: usize = 4;

/// 控制接口允许同时存在的会话总数，防止失控的脚本无限开会话。
const MAX_SESSIONS: usize = 32;

/// 控制接口的一次调用：请求，以及把结果送回连接线程的通道。
type ControlCall = (Value, std::sync::mpsc::Sender<Result<Value, String>>);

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
fn start_control() -> (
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

/// Cmd+P 总览：所有会话的卡片，输入文字可以筛选。
#[derive(Default)]
struct Switcher {
    query: String,
    /// 筛选结果中的选中位置。
    selected: usize,
}

pub struct TerminalWindow {
    panes: Vec<Pane>,
    active: usize,
    next_pane_id: usize,
    /// 用户是否允许显示侧栏；只有一个会话时无论如何都不显示。
    sidebar_enabled: bool,
    switcher: Option<Switcher>,
    focus: FocusHandle,
    grid_size: GridSize,
    cell: CellMetrics,
    grid_bounds: Option<Bounds<Pixels>>,
    home: Option<String>,
    window_title: String,
    theme: Theme,
    /// 最近一次因调整窗口改变行列的时间，用于短暂显示行列提示。
    resized_at: Option<Instant>,
    /// 供其他程序使用的本地控制接口；窗口关闭时随之移除。
    control: Option<control::Server>,
}

impl TerminalWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let theme = Theme::global(cx).clone();
        let focus = cx.focus_handle();
        // 主题是全局令牌；设置页替换主题时，视图重新测量格宽并重排。
        cx.observe_global_in::<Theme>(window, |this, window, cx| {
            this.theme = Theme::global(cx).clone();
            this.sync_size(window, cx);
        })
        .detach();
        focus.focus(window, cx);
        let cell = CellMetrics::measure(window, &theme);
        let grid_size = available_grid_size(window, cell.width, &theme.metrics, false);
        let (control, calls) = start_control();
        let mut view = Self {
            panes: Vec::new(),
            active: 0,
            next_pane_id: 0,
            sidebar_enabled: true,
            switcher: None,
            focus,
            grid_size,
            cell,
            grid_bounds: None,
            home: std::env::var("HOME").ok(),
            window_title: String::new(),
            theme,
            resized_at: None,
            control,
        };
        view.open_pane(kototerm::pty::launch_directory(), None, true, window, cx);
        if let Some(calls) = calls {
            view.serve_control(calls, window, cx);
        }
        // 启动时的初始尺寸不算“调整窗口”，不显示行列提示。
        view.resized_at = None;
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = this.update(cx, |this, cx| this.close_window(window, cx));
            false
        });
        cx.observe_window_bounds(window, |this, window, cx| {
            this.sync_size(window, cx);
        })
        .detach();
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        view
    }

    // -----------------------------------------------------------------------
    // 会话管理

    fn pane(&self) -> Option<&Pane> {
        self.panes.get(self.active)
    }

    fn pane_mut(&mut self) -> Option<&mut Pane> {
        self.panes.get_mut(self.active)
    }

    fn sidebar_shown(&self) -> bool {
        self.sidebar_enabled && self.panes.len() > 1
    }

    /// 新开一个会话，返回它的编号；会话各自的事件循环把输出送回这里。
    /// `agent` 是通过控制接口打开时打开者的名字；`activate` 决定是否切过去。
    fn open_pane(
        &mut self,
        directory: std::path::PathBuf,
        agent: Option<String>,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        // 侧栏可能因为这个会话而出现，先按新布局算好行列再启动 shell。
        let sidebar = self.sidebar_enabled && !self.panes.is_empty();
        let size = available_grid_size(window, self.cell.width, &self.theme.metrics, sidebar);
        let mut environment = vec![(control::SESSION_ENV.to_owned(), id.to_string())];
        if let Some(server) = &self.control {
            environment.push((
                control::SOCKET_ENV.to_owned(),
                server.path().display().to_string(),
            ));
        }
        let (pane, events) = Pane::start(id, size, directory, environment, agent);
        if let Some(session) = &pane.session {
            let shutdown = session.shutdown.clone();
            cx.on_app_quit(move |_, _| {
                let shutdown = shutdown.clone();
                shutdown.request();
                async move {
                    shutdown.wait().await;
                }
            })
            .detach();
        }
        self.panes.push(pane);
        if activate {
            self.active = self.panes.len() - 1;
        }
        if let Some(events) = events {
            let executor = cx.background_executor().clone();
            let window_handle = window.window_handle();
            cx.spawn(async move |this, cx| {
                while let Ok(first) = events.recv().await {
                    let mut batch = vec![first];
                    // 有界通道 + 每帧合并，既限制积压，又避免逐字节触发重绘。
                    while batch.len() < 64 {
                        match events.try_recv() {
                            Ok(event) => batch.push(event),
                            Err(_) => break,
                        }
                    }
                    if window_handle
                        .update(cx, |_, window, cx| {
                            this.update(cx, |this, cx| this.handle_events(id, batch, window, cx))
                        })
                        .is_err()
                    {
                        break;
                    }
                    executor.timer(Duration::from_millis(16)).await;
                }
            })
            .detach();
        }
        self.sync_size(window, cx);
        self.update_window_title(window);
        id
    }

    fn handle_events(
        &mut self,
        id: usize,
        batch: Vec<kototerm::pty::Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.panes.iter().position(|pane| pane.id == id) else {
            return;
        };
        // 总览打开时用户看不到网格，后台完成的提示照常保留。
        let active = index == self.active && self.switcher.is_none();
        let mut remove = false;
        for event in batch {
            remove |= self.panes[index].handle_event(event, active);
        }
        if remove {
            self.remove_pane(index, window, cx);
            return;
        }
        self.update_window_title(window);
        cx.notify();
    }

    /// shell 正常退出或用户关闭会话后把它移出窗口；最后一个会话结束时关窗。
    fn remove_pane(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.panes.remove(index);
        if self.panes.is_empty() {
            window.remove_window();
            return;
        }
        if self.active > index || self.active >= self.panes.len() {
            self.active -= 1;
        }
        self.activate(self.active, window, cx);
        self.sync_size(window, cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.panes.len() {
            return;
        }
        if let Some(pane) = self.pane_mut() {
            pane.preedit.clear();
            pane.selecting = false;
        }
        self.active = index;
        self.panes[index].mark_seen();
        self.update_window_title(window);
        cx.notify();
    }

    fn activate_relative(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.panes.len() as isize;
        if count > 1 {
            let index = (self.active as isize + delta).rem_euclid(count) as usize;
            self.activate(index, window, cx);
        }
    }

    fn new_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 新会话沿用当前会话所在的目录。
        let directory = self
            .pane()
            .map_or_else(kototerm::pty::launch_directory, Pane::cwd);
        self.switcher = None;
        self.open_pane(directory, None, true, window, cx);
    }

    /// Cmd+W：关闭当前会话。已经结束的会话直接移除，仍在运行的先回收 shell。
    fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_pane_at(self.active, window, cx);
    }

    fn close_pane_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get_mut(index) else {
            window.remove_window();
            return;
        };
        match &pane.session {
            Some(session) => {
                pane.closing = true;
                session.shutdown.request();
            }
            None => self.remove_pane(index, window, cx),
        }
    }

    /// 关闭按钮／Cmd+Q：回收所有会话的 shell 后再关窗。
    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shutdowns: Vec<_> = self
            .panes
            .iter_mut()
            .filter_map(|pane| {
                pane.preedit.clear();
                pane.session
                    .as_ref()
                    .map(|session| session.shutdown.clone())
            })
            .collect();
        for shutdown in &shutdowns {
            shutdown.request();
        }
        let handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            for shutdown in shutdowns {
                shutdown.wait().await;
            }
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        })
        .detach();
    }

    fn update_window_title(&mut self, window: &mut Window) {
        let title = self
            .pane()
            .map(|pane| pane.directory(self.home.as_deref()))
            .unwrap_or_default();
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }

    fn sync_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cell = CellMetrics::measure(window, &self.theme);
        let size = available_grid_size(
            window,
            cell.width,
            &self.theme.metrics,
            self.sidebar_shown(),
        );
        if size != self.grid_size {
            // 所有会话保持同一尺寸，切换时不需要重排。
            for pane in &mut self.panes {
                pane.resize(size);
            }
            self.grid_size = size;
            self.show_size_hint(cx);
        }
        self.cell = cell;
        cx.notify();
    }

    fn show_size_hint(&mut self, cx: &mut Context<Self>) {
        self.resized_at = Some(Instant::now());
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(SIZE_HINT).await;
            let _ = this.update(cx, |this, cx| {
                // 连续拖动时只有最后一次到期才收起提示。
                if this.resized_at.is_some_and(|at| at.elapsed() >= SIZE_HINT) {
                    this.resized_at = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // 控制接口

    fn serve_control(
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

    fn session_info(&self, index: usize) -> Value {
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
    fn control(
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

    // -----------------------------------------------------------------------
    // 总览

    fn toggle_switcher(&mut self, cx: &mut Context<Self>) {
        self.switcher = match self.switcher {
            Some(_) => None,
            None => Some(Switcher {
                query: String::new(),
                selected: self.active,
            }),
        };
        if let Some(pane) = self.pane_mut() {
            pane.preedit.clear();
        }
        cx.notify();
    }

    /// 总览里符合筛选条件的会话下标。标题（目录名或正在运行的命令）和完整目录都参与匹配。
    fn matches(&self, query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        let home = self.home.as_deref();
        (0..self.panes.len())
            .filter(|&index| {
                let pane = &self.panes[index];
                query.is_empty()
                    || pane.title(home).to_lowercase().contains(&query)
                    || pane.directory(home).to_lowercase().contains(&query)
            })
            .collect()
    }

    fn switcher_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let Some(switcher) = &self.switcher else {
            return;
        };
        let matches = self.matches(&switcher.query);
        let selected = switcher.selected.min(matches.len().saturating_sub(1));
        let step = |delta: isize| {
            if matches.is_empty() {
                0
            } else {
                (selected as isize + delta).rem_euclid(matches.len() as isize) as usize
            }
        };
        match key.key.as_str() {
            "escape" => self.switcher = None,
            "p" if key.modifiers.platform => self.switcher = None,
            "t" if key.modifiers.platform => {
                self.new_pane(window, cx);
                cx.stop_propagation();
                return;
            }
            "enter" => {
                self.switcher = None;
                if let Some(&index) = matches.get(selected) {
                    self.activate(index, window, cx);
                }
            }
            "left" | "up" => self.switcher.as_mut().unwrap().selected = step(-1),
            "right" | "down" | "tab" => self.switcher.as_mut().unwrap().selected = step(1),
            "backspace" => {
                let switcher = self.switcher.as_mut().unwrap();
                switcher.query.pop();
                switcher.selected = 0;
            }
            // 可见字符交给输入法，上屏后进入筛选文字（见 replace_text_in_range）。
            _ if is_text_input(key) => return,
            _ => {}
        }
        cx.stop_propagation();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // 输入

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let bracketed = self
                .pane()
                .is_some_and(|pane| pane.mode().contains(TermMode::BRACKETED_PASTE));
            self.write_input(&paste_bytes(&text, bracketed), cx);
        }
    }

    /// Cmd+K：清空屏幕和回看历史，再让 shell 在顶部重画提示符。
    fn clear(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.pane_mut() else { return };
        if pane.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        if let Some(terminal) = &mut pane.terminal {
            terminal.clear_screen(ClearMode::Saved);
        }
        self.write_input(b"\x0c", cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher.is_some() {
            self.switcher_key(event, window, cx);
            return;
        }
        let key = &event.keystroke;
        if key.modifiers.platform && !key.modifiers.control && !key.modifiers.alt {
            let handled = match key.key.as_str() {
                "c" => {
                    if let Some(text) = self
                        .pane()
                        .and_then(|pane| pane.terminal.as_ref())
                        .and_then(Term::selection_to_string)
                    {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    true
                }
                "v" => {
                    self.paste(cx);
                    true
                }
                "k" => {
                    self.clear(cx);
                    true
                }
                "t" => {
                    self.new_pane(window, cx);
                    true
                }
                "w" => {
                    self.close_pane(window, cx);
                    true
                }
                "q" => {
                    self.close_window(window, cx);
                    true
                }
                "p" => {
                    self.toggle_switcher(cx);
                    true
                }
                "b" => {
                    self.sidebar_enabled = !self.sidebar_enabled;
                    self.sync_size(window, cx);
                    true
                }
                "[" | "{" if key.modifiers.shift => {
                    self.activate_relative(-1, window, cx);
                    true
                }
                "]" | "}" if key.modifiers.shift => {
                    self.activate_relative(1, window, cx);
                    true
                }
                digit if digit.len() == 1 && matches!(digit.as_bytes()[0], b'1'..=b'9') => {
                    self.activate((digit.as_bytes()[0] - b'1') as usize, window, cx);
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
                return;
            }
        }
        // 可见字符交给平台输入法：拼音等先组字，上屏后经 replace_text_in_range 写入 PTY。
        // 长按重复的按键仍在这里直接写入，避免 macOS 弹出重音字符菜单而不能连续输入。
        if is_text_input(key) && !event.is_held {
            return;
        }
        let application_cursor = self
            .pane()
            .is_some_and(|pane| pane.mode().contains(TermMode::APP_CURSOR));
        if let Some(bytes) = key_bytes(key, application_cursor) {
            self.write_input(&bytes, cx);
            cx.stop_propagation();
        }
    }

    fn write_input(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if let Some(pane) = self.pane_mut() {
            pane.write_input(bytes);
            cx.notify();
        }
    }

    fn selection_position(&self, position: gpui_kit::Point<Pixels>) -> Option<(GridPoint, Side)> {
        let bounds = self.grid_bounds?;
        let offset = position - bounds.origin;
        let x = f32::from(offset.x) / f32::from(self.cell.width);
        let row = (f32::from(offset.y) / self.theme.metrics.line_height)
            .floor()
            .clamp(0.0, self.grid_size.rows as f32 - 1.0) as i32;
        let column = x.floor().clamp(0.0, self.grid_size.columns as f32 - 1.0) as usize;
        let side = if x - (column as f32) < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        let terminal = self.pane()?.terminal.as_ref()?;
        Some((
            viewport_to_point(
                terminal.grid().display_offset(),
                GridPoint::new(row as usize, Column(column)),
            ),
            side,
        ))
    }

    fn in_grid(&self, position: gpui_kit::Point<Pixels>) -> bool {
        self.switcher.is_none()
            && self
                .grid_bounds
                .is_some_and(|bounds| bounds.contains(&position))
    }

    fn on_scroll(&mut self, event: &gpui_kit::ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.in_grid(event.position) {
            return;
        }
        let line_height = self.theme.metrics.line_height;
        let Some(pane) = self.pane_mut() else { return };
        if matches!(event.touch_phase, gpui_kit::TouchPhase::Started) {
            pane.scroll_remainder = 0.0;
        }
        let delta = f32::from(event.delta.pixel_delta(px(line_height)).y) / line_height;
        let lines = scroll_lines(delta, &mut pane.scroll_remainder);
        cx.stop_propagation();
        if lines == 0 {
            return;
        }
        let mode = pane.mode();
        if mode.contains(TermMode::ALT_SCREEN) {
            // 全屏程序没有回看历史。程序自己接管鼠标时不代为翻页（鼠标协议尚未支持）。
            if !mode.intersects(TermMode::MOUSE_MODE) {
                pane.write(&wheel_bytes(lines, mode.contains(TermMode::APP_CURSOR)));
            }
            return;
        }
        let Some(terminal) = &mut pane.terminal else {
            return;
        };
        let previous = terminal.grid().display_offset();
        terminal.scroll_display(Scroll::Delta(lines));
        if terminal.grid().display_offset() == previous {
            pane.scroll_remainder = 0.0;
        }
        pane.selecting = false;
        cx.notify();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        if !self.in_grid(event.position) {
            return;
        }
        let position = self.selection_position(event.position);
        let Some(pane) = self.pane_mut() else { return };
        pane.selecting = false;
        if let Some(terminal) = &mut pane.terminal {
            terminal.selection = None;
            if let Some((point, side)) = position {
                // 单击拖选按字符，双击按词，三击按行。
                let kind = match event.click_count {
                    0 | 1 => SelectionType::Simple,
                    2 => SelectionType::Semantic,
                    _ => SelectionType::Lines,
                };
                terminal.selection = Some(Selection::new(kind, point, side));
                pane.selecting = true;
            }
        }
        cx.notify();
    }

    fn drag_selection(
        &mut self,
        position: gpui_kit::Point<Pixels>,
        finish: bool,
        cx: &mut Context<Self>,
    ) {
        let target = self.selection_position(position);
        let Some(pane) = self.pane_mut() else { return };
        if !pane.selecting {
            return;
        }
        if let Some((point, side)) = target
            && let Some(selection) = pane
                .terminal
                .as_mut()
                .and_then(|terminal| terminal.selection.as_mut())
        {
            selection.update(point, side);
            cx.notify();
        }
        if finish {
            pane.selecting = false;
        }
    }

    fn grid_metrics(&self, origin: gpui_kit::Point<Pixels>, cell: CellMetrics) -> GridMetrics {
        GridMetrics {
            origin,
            cell,
            line_height: px(self.theme.metrics.line_height),
            font_size: px(self.theme.metrics.font_size),
        }
    }

    /// 终端光标所在格子的左上角（窗口坐标）；光标不在可见区域时返回 None。
    fn cursor_origin(&self) -> Option<gpui_kit::Point<Pixels>> {
        let bounds = self.grid_bounds?;
        let terminal = self.pane()?.terminal.as_ref()?;
        let cursor = terminal.grid().cursor.point;
        let row = cursor.line.0 + terminal.grid().display_offset() as i32;
        if row < 0 || row as usize >= self.grid_size.rows as usize {
            return None;
        }
        Some(
            bounds.origin
                + point(
                    self.cell.width * cursor.column.0 as f32,
                    px(self.theme.metrics.line_height * row as f32),
                ),
        )
    }
}

/// 平台输入法接口。终端没有可编辑文档，范围只针对组字文字；上屏文本与普通按键一样
/// 写入当前会话。总览打开时上屏文本改为进入筛选文字，组字不显示在终端里。
impl EntityInputHandler for TerminalWindow {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, actual) = self.pane()?.preedit.text_for_range(range_utf16);
        actual_range.replace(actual);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.pane()?.preedit.selected_range_utf16(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.pane()?.preedit.marked_range_utf16()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.pane_mut() {
            pane.preedit.clear();
        }
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane) = self.pane_mut() {
            pane.preedit.clear();
        }
        if let Some(switcher) = &mut self.switcher {
            switcher.query.push_str(text);
            switcher.selected = 0;
        } else if !text.is_empty() {
            self.write_input(text.as_bytes(), cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        text: &str,
        selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composing = self.switcher.is_none();
        if let Some(pane) = self.pane_mut() {
            if composing && pane.is_running() {
                pane.preedit.set(text, selected_range_utf16);
            } else {
                pane.preedit.clear();
            }
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let origin = self.cursor_origin()?;
        let metrics = self.grid_metrics(origin, self.cell);
        let line_height = metrics.line_height;
        let preedit = &self.pane()?.preedit;
        let line = grid::shape_preedit(preedit.text(), &metrics, &self.theme, window);
        let range = preedit.utf8_range(range_utf16);
        Some(Bounds::from_corners(
            origin + point(line.x_for_index(range.start), px(0.)),
            origin + point(line.x_for_index(range.end), line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui_kit::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

// ---------------------------------------------------------------------------
// 界面组合

fn status_color(status: Status, theme: &Theme) -> Rgb {
    let colors = &theme.colors;
    match status {
        Status::Idle | Status::Ended => colors.text_faint,
        Status::Running => colors.accent,
        Status::Finished => colors.success,
        Status::Failed => colors.danger,
    }
}

impl TerminalWindow {
    /// 会话的状态标记：一枚竖着的小签。已结束的会话是空心的，和“空闲”区分开。
    fn status_mark(&self, status: Status) -> Div {
        let mark = div().flex_shrink_0().w(px(3.)).h(px(14.)).rounded_full();
        if status == Status::Ended {
            mark.border_1()
                .border_color(color(status_color(status, &self.theme)))
        } else {
            mark.bg(color(status_color(status, &self.theme)))
        }
    }

    /// 透明标题栏：正中是当前目录，最后一段亮、前面的路径淡；右端是新建会话的加号。
    /// 侧栏收起而会话不止一个时，加号旁显示当前位置。
    fn render_title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        let active = window.is_window_active();
        let counter = (self.panes.len() > 1 && !self.sidebar_shown())
            .then(|| format!("{} / {}", self.active + 1, self.panes.len()));
        let (parent, name) = split_path(&self.window_title);
        div()
            .relative()
            .h(px(metrics.title_height))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .px(px(metrics.title_inset))
            .font(self.theme.mono_font())
            .text_size(px(metrics.ui_text))
            .on_mouse_down(MouseButton::Left, |event: &MouseDownEvent, window, cx| {
                if event.click_count == 2 {
                    window.titlebar_double_click();
                }
                cx.stop_propagation();
            })
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(color(colors.text_faint))
                            .child(parent.to_owned()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(if active {
                                colors.foreground
                            } else {
                                colors.text_muted
                            }))
                            .child(name.to_owned()),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .right(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_color(color(colors.text_faint))
                    .children(
                        counter.map(|counter| div().text_size(px(metrics.ui_small)).child(counter)),
                    )
                    .child(
                        div()
                            .id("new-session-title")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded(px(7.))
                            .cursor_pointer()
                            .font_family(self.theme.ui_family)
                            .text_size(px(16.))
                            .hover(|style| {
                                style
                                    .bg(color(colors.surface_raised))
                                    .text_color(color(colors.foreground))
                            })
                            .child("+")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.new_pane(window, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    ),
            )
    }

    /// 会话侧栏：每行一个会话，小签表示状态，主标题是正在跑的命令或目录名。
    /// 侧栏和标题栏同在深一层的底色上，终端是浮在上面的一张纸。
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        let home = self.home.as_deref();
        let rows: Vec<_> = self
            .panes
            .iter()
            .enumerate()
            .map(|(index, pane)| {
                let active = index == self.active;
                let detail = match (&pane.lifecycle, &pane.agent) {
                    (Lifecycle::Ended(reason), _) => reason.to_string(),
                    // 由其他程序打开的会话标出打开者，和用户自己的会话区分开。
                    (_, Some(agent)) => format!("{agent}  {}", pane.directory(home)),
                    _ => pane.directory(home),
                };
                let from_agent = pane.agent.is_some();
                let title = pane.title(home);
                div()
                    .id(("session", pane.id))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(46.))
                    .pl(px(10.))
                    .pr(px(10.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(active, |row| row.bg(color(colors.surface_raised)))
                    .when(!active, |row| {
                        row.hover(|style| style.bg(tint(colors.surface_raised, 0.45)))
                    })
                    .child(self.status_mark(pane.status()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .truncate()
                                    .font(self.theme.mono_font())
                                    .when(active, |title| title.font_weight(FontWeight::MEDIUM))
                                    .text_color(color(if active {
                                        colors.foreground
                                    } else {
                                        colors.text_muted
                                    }))
                                    .child(title.clone()),
                            )
                            // 目录就是标题时（例如家目录）不再重复一行。
                            .when(detail != title, |column| {
                                column.child(
                                    div()
                                        .truncate()
                                        .text_size(px(metrics.ui_small))
                                        .text_color(color(if from_agent {
                                            colors.accent
                                        } else {
                                            colors.text_faint
                                        }))
                                        .child(detail),
                                )
                            }),
                    )
                    .when(index < 9, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(metrics.ui_small))
                                .text_color(color(colors.text_faint))
                                .child(format!("⌘{}", index + 1)),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.activate(index, window, cx);
                            cx.stop_propagation();
                        }),
                    )
            })
            .collect();
        div()
            .w(px(metrics.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(8.))
            .pt(px(metrics.sheet_top - 2.))
            .pb(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .overflow_hidden()
                    .children(rows),
            )
            .child(self.sidebar_action(
                "new-session",
                "新会话",
                "⌘T",
                cx,
                |this, window, cx| this.new_pane(window, cx),
            ))
            .child(
                self.sidebar_action("overview", "总览", "⌘P", cx, |this, _, cx| {
                    this.toggle_switcher(cx)
                }),
            )
    }

    /// 侧栏底部的动作行：左边是名称，右边是快捷键。
    fn sidebar_action(
        &self,
        id: &'static str,
        label: &'static str,
        shortcut: &'static str,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_between()
            .h(px(28.))
            .px(px(10.))
            .rounded(px(8.))
            .cursor_pointer()
            .text_size(px(metrics.ui_small))
            .text_color(color(colors.text_faint))
            .hover(|style| {
                style
                    .bg(tint(colors.surface_raised, 0.45))
                    .text_color(color(colors.text_muted))
            })
            .child(label)
            .child(shortcut)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    action(this, window, cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    fn render_terminal(&self, cx: &mut Context<Self>) -> AnyElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        let sheet = self.sidebar_shown();
        let area = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .px(px(metrics.padding_x))
            .pb(px(metrics.padding_bottom))
            .bg(color(colors.background))
            // 侧栏出现时终端是一张压在深色底上的纸：左上角圆角，顶部留出一点空。
            .when(sheet, |area| {
                area.pt(px(metrics.sheet_top))
                    .rounded_tl(px(metrics.sheet_radius))
            })
            .overflow_hidden();
        let Some(pane) = self.pane() else {
            return area.into_any_element();
        };
        let ended = match &pane.lifecycle {
            Lifecycle::Ended(reason) => Some(reason.clone()),
            _ => None,
        };
        if pane.terminal.is_none() {
            return area
                .flex()
                .items_center()
                .justify_center()
                .text_color(color(colors.text_muted))
                .children(ended)
                .into_any_element();
        }
        let cell = self.cell;
        let this = cx.weak_entity();
        let (offset, history) = pane.history();
        let rows = self.grid_size.rows as usize;
        let grid = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.grid_bounds = Some(bounds);
                    let overview = this.switcher.is_some();
                    let Some(pane) = this.pane() else { return };
                    let Some(terminal) = &pane.terminal else {
                        return;
                    };
                    let running = pane.is_running();
                    // 窗口接收输入法：组字显示在终端光标处，上屏后写入当前会话或总览的筛选。
                    if running || overview {
                        window.handle_input(
                            &this.focus,
                            ElementInputHandler::new(bounds, cx.entity()),
                            cx,
                        );
                    }
                    // 输入法组字时隐藏终端光标，避免同时出现两个插入点。
                    let cursor = (running && pane.preedit.is_empty()).then(|| {
                        if window.is_window_active() && this.focus.is_focused(window) && !overview {
                            CursorFocus::Focused
                        } else {
                            CursorFocus::Unfocused
                        }
                    });
                    let frame = grid::layout(terminal, &this.theme, cursor);
                    let metrics = this.grid_metrics(bounds.origin, cell);
                    grid::paint(&frame, &metrics, bounds, &this.theme, window, cx);
                    if running
                        && !pane.preedit.is_empty()
                        && let Some(origin) = this.cursor_origin()
                    {
                        grid::paint_preedit(
                            pane.preedit.text(),
                            pane.preedit.caret(),
                            origin,
                            &metrics,
                            &this.theme,
                            window,
                            cx,
                        );
                    }
                    // 回看历史时在右侧画一条细滚动条，回到底部后消失。
                    if offset > 0 {
                        let total = (history + rows) as f32;
                        let track = bounds.size.height;
                        let thumb = (track * (rows as f32 / total)).max(px(24.));
                        let top = (track - thumb)
                            * ((history - offset.min(history)) as f32 / history.max(1) as f32);
                        let x = bounds.origin.x
                            + bounds.size.width
                            + px(this.theme.metrics.padding_x - 7.);
                        window.paint_quad(
                            fill(
                                Bounds::new(point(x, bounds.origin.y + top), size(px(4.), thumb)),
                                tint(this.theme.colors.text_muted, 0.45),
                            )
                            .corner_radii(px(2.)),
                        );
                    }
                });
            },
        )
        // 画布占满可用区域：行列取整后剩下的边缘也属于终端，不留下对不齐的空条。
        .size_full();
        area.child(grid)
            .when(offset > 0, |area| {
                area.child(
                    self.overlay()
                        .top(px(8.))
                        .right(px(metrics.padding_x + 8.))
                        .child(format!("↑ {offset}")),
                )
            })
            .when(self.resized_at.is_some(), |area| {
                area.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            self.overlay()
                                .relative()
                                .px(px(12.))
                                .py(px(6.))
                                .text_size(px(metrics.ui_text))
                                .child(format!(
                                    "{} × {}",
                                    self.grid_size.columns, self.grid_size.rows
                                )),
                        ),
                )
            })
            .when_some(ended, |area, reason| {
                area.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(metrics.padding_bottom + 4.))
                        .flex()
                        .justify_center()
                        .child(
                            self.overlay()
                                .relative()
                                .px(px(12.))
                                .py(px(6.))
                                .text_color(color(colors.danger))
                                .child(reason),
                        ),
                )
            })
            .into_any_element()
    }

    /// 浮在网格上的小标签：回看位置、行列提示和结束原因共用同一种样式。
    fn overlay(&self) -> Div {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        div()
            .absolute()
            .px(px(9.))
            .py(px(3.))
            .rounded(px(7.))
            .bg(color(colors.surface_raised))
            .border_1()
            .border_color(color(colors.border))
            .shadow_lg()
            .font(self.theme.mono_font())
            .text_size(px(metrics.ui_small))
            .text_color(color(colors.text_muted))
    }

    /// 总览：盖在整个窗口上的一层，一行筛选文字加所有会话的卡片。
    fn render_switcher(&self, switcher: &Switcher, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        let home = self.home.as_deref();
        let matches = self.matches(&switcher.query);
        let selected = switcher.selected.min(matches.len().saturating_sub(1));
        let cards: Vec<_> = matches
            .iter()
            .enumerate()
            .map(|(position, &index)| {
                let pane = &self.panes[index];
                let chosen = position == selected;
                let preview = pane.preview(PREVIEW_LINES);
                let title = pane.title(home);
                let directory = pane.directory(home);
                div()
                    .id(("card", pane.id))
                    .w(px(240.))
                    .h(px(136.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(color(colors.background))
                    .border_1()
                    // 选中的卡片用和光标同一枚朱色：它表示“你在这里”。
                    .border_color(color(if chosen { colors.cursor } else { colors.border }))
                    .when(chosen, |card| card.shadow_lg())
                    .cursor_pointer()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(self.status_mark(pane.status()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font(self.theme.mono_font())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(colors.foreground))
                                    .child(title.clone()),
                            )
                            .when(index == self.active, |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(metrics.ui_small))
                                        .text_color(color(colors.text_faint))
                                        .child("当前"),
                                )
                            }),
                    )
                    .when(directory != title, |card| {
                        card.child(
                            div()
                                .truncate()
                                .text_size(px(metrics.ui_small))
                                .text_color(color(colors.text_faint))
                                .child(directory),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .justify_end()
                            .font(self.theme.mono_font())
                            .text_size(px(10.5))
                            .line_height(px(15.))
                            .text_color(color(colors.text_muted))
                            .children(preview.into_iter().map(|line| div().truncate().child(line))),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.switcher = None;
                            this.activate(index, window, cx);
                            cx.stop_propagation();
                        }),
                    )
            })
            .collect();
        let query = if switcher.query.is_empty() {
            div()
                .text_color(color(colors.text_faint))
                .child("输入文字筛选会话")
        } else {
            div()
                .text_color(color(colors.foreground))
                .child(switcher.query.clone())
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .pt(px(metrics.title_height + 28.))
            .px(px(28.))
            .bg(tint(colors.backdrop, 0.9))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.switcher = None;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w_full()
                    .max_w(px(768.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(40.))
                            .px(px(14.))
                            .rounded(px(10.))
                            .bg(color(colors.surface_raised))
                            .border_1()
                            .border_color(color(colors.border))
                            .text_size(px(13.5))
                            .child(query)
                            .child(
                                div()
                                    .text_size(px(metrics.ui_small))
                                    .text_color(color(colors.text_faint))
                                    .child("↵ 切换   ⌘T 新会话   esc 关闭"),
                            ),
                    )
                    .child(div().flex().flex_wrap().gap(px(12.)).children(cards).when(
                        matches.is_empty(),
                        |grid| {
                            grid.child(
                                div()
                                    .px(px(12.))
                                    .text_color(color(colors.text_faint))
                                    .child("没有匹配的会话"),
                            )
                        },
                    )),
            )
    }
}

impl Render for TerminalWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.theme.colors;
        let sidebar = self
            .sidebar_shown()
            .then(|| self.render_sidebar(cx).into_any_element());
        let terminal = self.render_terminal(cx);
        let title_bar = self.render_title_bar(window, cx).into_any_element();
        let switcher = self
            .switcher
            .as_ref()
            .map(|switcher| self.render_switcher(switcher, cx).into_any_element());
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(color(if self.sidebar_shown() {
                colors.backdrop
            } else {
                colors.background
            }))
            .text_color(color(colors.foreground))
            .font_family(self.theme.ui_family)
            .text_size(px(self.theme.metrics.ui_text))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(
                cx.listener(|this, event: &gpui_kit::MouseMoveEvent, _, cx| {
                    if event.dragging() {
                        this.drag_selection(event.position, false, cx);
                    } else if let Some(pane) = this.pane_mut() {
                        pane.selecting = false;
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseUpEvent, _, cx| {
                    this.drag_selection(event.position, true, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseUpEvent, _, cx| {
                    this.drag_selection(event.position, true, cx);
                }),
            )
            .child(title_bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .children(sidebar)
                    .child(terminal),
            )
            .children(switcher)
    }
}

/// 网格可用区域 = 窗口 − 标题栏 − 四周留白 − （显示时的）会话侧栏。
/// 布局与这里的计算共用同一份 Metrics，保证 PTY 行列与实际绘制一致。
fn available_grid_size(
    window: &Window,
    cell_width: Pixels,
    metrics: &Metrics,
    sidebar: bool,
) -> GridSize {
    let viewport = window.viewport_size();
    let (sidebar, top) = if sidebar {
        (metrics.sidebar_width, metrics.sheet_top)
    } else {
        (0.0, 0.0)
    };
    GridSize::from_pixels(
        f32::from(viewport.width) - metrics.padding_x * 2.0 - sidebar,
        f32::from(viewport.height) - metrics.title_height - metrics.padding_bottom - top,
        f32::from(cell_width),
        metrics.line_height,
    )
}
