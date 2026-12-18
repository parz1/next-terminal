//! 一个终端会话：shell 进程、字符网格和围绕它的输入状态。不持有窗口，
//! 界面如何摆放多个会话由 `view` 决定。
use crate::chrome::display_path;
use crate::ime::Preedit;
use alacritty_terminal::Term;
use alacritty_terminal::event::{Event as TerminalEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::Processor;
use gpui_kit::SharedString;
use next_terminal::pty::{Event, Input, Session};
use next_terminal::screen::GridSize;
use next_terminal::shell_observer::{ShellMark, ShellObserver, ShellState};
use std::path::PathBuf;

// 光标位置查询等控制序列的回复必须回到同一个 PTY。
pub struct Replies(Input);
impl EventListener for Replies {
    fn send_event(&self, event: TerminalEvent) {
        if let TerminalEvent::PtyWrite(text) = event {
            let _ = self.0.write(text.as_bytes());
        }
    }
}

pub enum Lifecycle {
    Starting,
    Running,
    /// shell 已结束或出错；保留最后的屏幕并说明原因。
    Ended(SharedString),
}

/// 会话列表里色点表达的状态，按需要用户注意的程度区分。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// 停在提示符，没有需要注意的事。
    Idle,
    /// 有命令正在运行。
    Running,
    /// 在后台跑完且成功，用户还没回来看。
    Finished,
    /// 最近一条命令失败；保持到下一条命令开始。
    Failed,
    /// shell 已结束或出错。
    Ended,
}

pub struct Pane {
    pub id: usize,
    pub session: Option<Session>,
    pub terminal: Option<Term<Replies>>,
    processor: Processor,
    pub observer: ShellObserver,
    pub lifecycle: Lifecycle,
    /// 用户主动关闭的会话在 shell 结束后直接移除，不显示结束原因。
    pub closing: bool,
    pub selecting: bool,
    pub scroll_remainder: f32,
    /// 输入法正在组字的文字；上屏前不写入 PTY。
    pub preedit: Preedit,
    /// 在后台跑完了一条命令，用户还没切回来看过。
    unseen: bool,
    directory: PathBuf,
    /// 由控制接口打开的会话记下打开者的名字；只有这些会话接受来自接口的输入。
    pub agent: Option<String>,
}

impl Pane {
    /// 启动 shell。失败时仍返回一个处于结束状态的会话，由界面说明原因。
    pub fn start(
        id: usize,
        size: GridSize,
        directory: PathBuf,
        environment: Vec<(String, String)>,
        agent: Option<String>,
    ) -> (Self, Option<async_channel::Receiver<Event>>) {
        let mut pane = Self {
            id,
            session: None,
            terminal: None,
            processor: Processor::default(),
            observer: ShellObserver::default(),
            lifecycle: Lifecycle::Starting,
            closing: false,
            selecting: false,
            scroll_remainder: 0.0,
            preedit: Preedit::default(),
            unseen: false,
            directory: directory.clone(),
            agent,
        };
        match Session::start_in(size, directory, environment) {
            Err(error) => {
                pane.lifecycle = Lifecycle::Ended(format!("启动失败：{error:#}").into());
                (pane, None)
            }
            Ok((session, events)) => {
                let mut terminal =
                    next_terminal::screen::with_listener(Replies(session.input.clone()));
                terminal.resize(size);
                pane.terminal = Some(terminal);
                pane.session = Some(session);
                (pane, Some(events))
            }
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.lifecycle, Lifecycle::Running)
    }

    pub fn mode(&self) -> TermMode {
        self.terminal
            .as_ref()
            .map_or(TermMode::empty(), |terminal| *terminal.mode())
    }

    /// 当前目录的完整路径：优先 shell 的 OSC 7 报告，尚未报告时是启动目录。
    pub fn cwd(&self) -> PathBuf {
        self.observer
            .cwd()
            .map_or_else(|| self.directory.clone(), PathBuf::from)
    }

    /// 显示用的目录，家目录缩写为 `~`。
    pub fn directory(&self, home: Option<&str>) -> String {
        display_path(&self.cwd().display().to_string(), home)
    }

    /// 会话列表的主标题：有命令在跑时是命令，否则是目录的最后一段。
    pub fn title(&self, home: Option<&str>) -> String {
        if self.observer.state() == ShellState::Running
            && let Some(command) = self.observer.command()
        {
            return command.to_owned();
        }
        let directory = self.directory(home);
        match directory.trim_end_matches('/').rsplit('/').next() {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => directory,
        }
    }

    pub fn status(&self) -> Status {
        if matches!(self.lifecycle, Lifecycle::Ended(_)) {
            return Status::Ended;
        }
        match self.observer.state() {
            ShellState::Running => Status::Running,
            _ if self.observer.last_status().is_some_and(|code| code != 0) => Status::Failed,
            _ if self.unseen => Status::Finished,
            _ => Status::Idle,
        }
    }

    /// 用户切到这个会话：后台完成的提示已经被看到。
    pub fn mark_seen(&mut self) {
        self.unseen = false;
    }

    /// 处理一条会话事件。`active` 表示用户此刻正看着这个会话。
    /// 返回 true 表示会话应当从窗口移除（shell 正常退出，或用户已要求关闭）。
    pub fn handle_event(&mut self, event: Event, active: bool) -> bool {
        match event {
            Event::Started { .. } => self.lifecycle = Lifecycle::Running,
            Event::Output(bytes) => {
                let mut finished = false;
                self.observer.advance(&bytes, |mark| {
                    finished |= matches!(mark, ShellMark::CommandFinished(_));
                });
                if finished && !active {
                    self.unseen = true;
                }
                if let Some(terminal) = &mut self.terminal {
                    self.processor.advance(terminal, &bytes);
                }
            }
            Event::Exited(status) => {
                self.preedit.clear();
                self.session.take();
                if self.closing || status == "Success" {
                    return true;
                }
                self.lifecycle = Lifecycle::Ended(format!("进程已结束：{status}").into());
            }
            Event::Failed(error) => {
                self.preedit.clear();
                self.lifecycle = Lifecycle::Ended(format!("出错：{error}").into());
            }
        }
        false
    }

    /// 用户输入：写入 PTY，清除选区并回到底部。返回是否写入成功。
    pub fn write_input(&mut self, bytes: &[u8]) -> bool {
        if !self.write(bytes) {
            return false;
        }
        if let Some(terminal) = &mut self.terminal {
            terminal.selection = None;
            terminal.scroll_display(Scroll::Bottom);
        }
        self.selecting = false;
        self.scroll_remainder = 0.0;
        true
    }

    /// 写入 PTY 而不改变视口，例如全屏程序里滚轮转成的方向键。
    pub fn write(&mut self, bytes: &[u8]) -> bool {
        if !self.is_running() {
            return false;
        }
        let Some(session) = &self.session else {
            return false;
        };
        if let Err(error) = session.input.write(bytes) {
            self.lifecycle = Lifecycle::Ended(format!("输入失败：{error}").into());
            return false;
        }
        true
    }

    pub fn resize(&mut self, size: GridSize) {
        if let Some(session) = &self.session
            && self.is_running()
            && let Err(error) = session.input.resize(size)
        {
            self.lifecycle = Lifecycle::Ended(format!("更新终端尺寸失败：{error}").into());
        }
        if let Some(terminal) = &mut self.terminal {
            terminal.selection = None;
            terminal.resize(size);
        }
        self.selecting = false;
        self.scroll_remainder = 0.0;
    }

    /// 回看位置：（距离底部的行数，历史总行数）。
    pub fn history(&self) -> (usize, usize) {
        self.terminal.as_ref().map_or((0, 0), |terminal| {
            (terminal.grid().display_offset(), terminal.history_size())
        })
    }

    /// 当前视口里每一行的文字，去掉行尾空白。
    fn rows(&self) -> Vec<String> {
        let Some(terminal) = &self.terminal else {
            return Vec::new();
        };
        let mut rows: Vec<String> = Vec::new();
        let mut current = None;
        for cell in terminal.grid().display_iter() {
            if current != Some(cell.point.line) {
                current = Some(cell.point.line);
                rows.push(String::new());
            }
            if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                rows.last_mut().unwrap().push(cell.c);
            }
        }
        rows.iter().map(|row| row.trim_end().to_owned()).collect()
    }

    /// 屏幕上最后几行非空文字，供总览卡片预览。
    pub fn preview(&self, lines: usize) -> Vec<String> {
        let mut rows: Vec<String> = self
            .rows()
            .into_iter()
            .filter(|row| !row.is_empty())
            .collect();
        rows.drain(..rows.len().saturating_sub(lines));
        rows
    }

    /// 当前屏幕的文字，保留中间的空行，去掉末尾的空行。供控制接口读取。
    pub fn screen_text(&self) -> String {
        let mut rows = self.rows();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        rows.join("\n")
    }

    /// 控制接口里的状态名。
    pub fn state_name(&self) -> &'static str {
        match (&self.lifecycle, self.observer.state()) {
            (Lifecycle::Starting, _) => "starting",
            (Lifecycle::Ended(_), _) => "ended",
            (_, ShellState::Prompt) => "prompt",
            (_, ShellState::Running) => "running",
            (_, ShellState::Unknown) => "unknown",
        }
    }
}
