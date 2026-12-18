//! 被动观察 shell 集成发出的 OSC 133（命令生命周期）和 OSC 7（当前目录），
//! 并把每条命令的文字、输出和退出码整理成记录。前台程序也能输出这些序列，
//! 因此记录只用于展示和供外部读取，不参与任何输入决策。
use alacritty_terminal::vte::{Params, Parser, Perform};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

/// 每个会话保留的命令记录条数。
const MAX_RECORDS: usize = 200;
/// 单条命令保留的输出上限；超出时丢弃较早的部分。
const MAX_OUTPUT: usize = 256 * 1024;

/// 一条命令的结构化记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRecord {
    /// 会话内递增的序号，从 1 开始。
    pub sequence: u64,
    pub command: String,
    /// 命令开始时的目录。
    pub cwd: Option<String>,
    /// 去掉控制序列后的输出文字；命令还在运行时是到目前为止的输出。
    pub output: String,
    /// 输出超过上限，开头部分已被丢弃。
    pub truncated: bool,
    /// 运行过程中进入过全屏程序（备用屏幕），其间的画面不计入输出。
    pub fullscreen: bool,
    /// 退出码；命令还在运行或 shell 没有报告时为 None。
    pub exit_code: Option<u8>,
    pub running: bool,
    /// Unix 毫秒时间戳。
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
}

/// 把输出流整理成纯文字：回车回到行首覆盖（进度条只留最后一次），退格删除一个字符。
#[derive(Default)]
struct Capture {
    text: String,
    line_start: usize,
    pending_return: bool,
    truncated: bool,
    fullscreen: bool,
    /// 备用屏幕里的内容是全屏程序的画面，不是输出。
    in_alternate: bool,
}

impl Capture {
    fn push(&mut self, c: char) {
        if self.in_alternate {
            return;
        }
        if std::mem::take(&mut self.pending_return) {
            self.text.truncate(self.line_start);
        }
        self.text.push(c);
        if self.text.len() > MAX_OUTPUT {
            let mut cut = self.text.len() - MAX_OUTPUT / 2;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.line_start = self.line_start.saturating_sub(cut);
            self.truncated = true;
        }
    }

    fn control(&mut self, byte: u8) {
        if self.in_alternate {
            return;
        }
        match byte {
            b'\n' => {
                self.pending_return = false;
                self.text.push('\n');
                self.line_start = self.text.len();
            }
            b'\r' => self.pending_return = true,
            0x08 if self.text.len() > self.line_start => {
                self.text.pop();
            }
            b'\t' => self.push('\t'),
            _ => {}
        }
    }

    /// 末尾的空白一并去掉：主题的 precmd 常在提示符前打印空行，那不是命令的输出。
    fn text(&self) -> String {
        self.text.trim_end().to_owned()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellMark {
    PromptStarted,
    CommandStarted,
    CommandFinished(Option<u8>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShellState {
    /// 没有集成的 shell，或尚未收到任何通知。
    #[default]
    Unknown,
    Prompt,
    Running,
}

#[derive(Default)]
pub struct ShellObserver {
    parser: Parser,
    state: ShellState,
    last_status: Option<u8>,
    cwd: Option<String>,
    command: Option<String>,
    records: VecDeque<CommandRecord>,
    capture: Capture,
    next_sequence: u64,
}

impl ShellObserver {
    pub fn advance(&mut self, bytes: &[u8], mut on_mark: impl FnMut(ShellMark)) {
        struct Marks<'a, F>(&'a mut ShellObserver, F);
        impl<F: FnMut(ShellMark)> Perform for Marks<'_, F> {
            fn print(&mut self, c: char) {
                if self.0.state == ShellState::Running {
                    self.0.capture.push(c);
                }
            }

            fn execute(&mut self, byte: u8) {
                if self.0.state == ShellState::Running {
                    self.0.capture.control(byte);
                }
            }

            fn csi_dispatch(
                &mut self,
                params: &Params,
                intermediates: &[u8],
                _: bool,
                action: char,
            ) {
                // 进入／离开备用屏幕（vim、less 等全屏程序）。
                let alternate = intermediates == b"?"
                    && params
                        .iter()
                        .any(|param| matches!(param, [47] | [1047] | [1049]));
                if alternate && self.0.state == ShellState::Running {
                    match action {
                        'h' => {
                            self.0.capture.in_alternate = true;
                            self.0.capture.fullscreen = true;
                        }
                        'l' => self.0.capture.in_alternate = false,
                        _ => {}
                    }
                }
            }

            fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
                // VTE 按分号切分参数，这里拼回 OSC 7 的原值。
                if let [b"7", rest @ ..] = params {
                    if let Some(path) = parse_osc7(&rest.join(&b';')) {
                        self.0.cwd = Some(path);
                    }
                    return;
                }
                // 集成脚本在命令开始前报告命令文字；只用于会话列表显示。
                if let [b"777", b"next-terminal", b"cmd", text] = params {
                    self.0.command = percent_decode(text)
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                        .filter(|text| !text.trim().is_empty());
                    return;
                }
                let mark = match params {
                    [b"133", b"A"] => ShellMark::PromptStarted,
                    [b"133", b"C"] => ShellMark::CommandStarted,
                    [b"133", b"D"] => ShellMark::CommandFinished(None),
                    [b"133", b"D", code] => {
                        let Ok(code) = std::str::from_utf8(code).unwrap_or("").parse::<u8>() else {
                            return;
                        };
                        ShellMark::CommandFinished(Some(code))
                    }
                    _ => return,
                };
                match mark {
                    ShellMark::PromptStarted => {
                        self.0.state = ShellState::Prompt;
                        self.0.command = None;
                    }
                    ShellMark::CommandStarted => {
                        self.0.state = ShellState::Running;
                        self.0.start_record();
                    }
                    ShellMark::CommandFinished(code) => {
                        self.0.last_status = code;
                        self.0.finish_record(code);
                    }
                }
                (self.1)(mark);
            }
        }
        // 解析器在借用期间移出，结束后放回，保留跨块的未完成序列。
        let mut parser = std::mem::take(&mut self.parser);
        parser.advance(&mut Marks(self, &mut on_mark), bytes);
        self.parser = parser;
    }

    fn start_record(&mut self) {
        self.finish_record(None);
        self.capture = Capture::default();
        self.next_sequence += 1;
        if self.records.len() == MAX_RECORDS {
            self.records.pop_front();
        }
        self.records.push_back(CommandRecord {
            sequence: self.next_sequence,
            command: self.command.clone().unwrap_or_default(),
            cwd: self.cwd.clone(),
            output: String::new(),
            truncated: false,
            fullscreen: false,
            exit_code: None,
            running: true,
            started_ms: now_ms(),
            finished_ms: None,
        });
    }

    /// 结束仍在运行的那条记录；没有正在运行的记录时什么也不做。
    fn finish_record(&mut self, code: Option<u8>) {
        if let Some(record) = self.records.back_mut().filter(|record| record.running) {
            record.output = self.capture.text();
            record.truncated = self.capture.truncated;
            record.fullscreen = self.capture.fullscreen;
            record.exit_code = code;
            record.running = false;
            record.finished_ms = Some(now_ms());
        }
    }

    /// 最近一条命令记录的序号；还没有执行过命令时为 0。
    pub fn last_sequence(&self) -> u64 {
        self.next_sequence
    }

    /// 按序号取一条记录；已被丢弃或尚未产生时为 None。
    pub fn record(&self, sequence: u64) -> Option<CommandRecord> {
        let first = self.records.front()?.sequence;
        let index = usize::try_from(sequence.checked_sub(first)?).ok()?;
        self.records.get(index).map(|record| self.snapshot(record))
    }

    /// 正在运行的记录补上到目前为止的输出。
    fn snapshot(&self, record: &CommandRecord) -> CommandRecord {
        let mut record = record.clone();
        if record.running {
            record.output = self.capture.text();
            record.truncated = self.capture.truncated;
            record.fullscreen = self.capture.fullscreen;
        }
        record
    }

    /// 最近的命令记录，从旧到新，最多 `limit` 条。正在运行的命令带有到目前为止的输出。
    pub fn records(&self, limit: usize) -> Vec<CommandRecord> {
        let skip = self.records.len().saturating_sub(limit);
        self.records
            .iter()
            .skip(skip)
            .map(|record| self.snapshot(record))
            .collect()
    }

    /// shell 最近一次通过 OSC 7 报告的目录。
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    pub fn state(&self) -> ShellState {
        self.state
    }

    /// 正在运行的命令文字；回到提示符后清空。
    pub fn command(&self) -> Option<&str> {
        self.command.as_deref()
    }

    /// 最近一条命令的退出码；尚未执行过命令或 shell 未报告时为 None。
    pub fn last_status(&self) -> Option<u8> {
        self.last_status
    }
}

/// 解析 `file://host/path`，路径按字节百分号解码；不是合法 UTF-8 或缺少路径时忽略。
fn parse_osc7(uri: &[u8]) -> Option<String> {
    let rest = uri.strip_prefix(b"file://")?;
    let path = &rest[rest.iter().position(|&byte| byte == b'/')?..];
    String::from_utf8(percent_decode(path)?).ok()
}

fn percent_decode(text: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        if text[index] == b'%' {
            let hex = std::str::from_utf8(text.get(index + 1..index + 3)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            bytes.push(text[index]);
            index += 1;
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc7_reports_decoded_directory_without_touching_shell_state() {
        let mut observer = ShellObserver::default();
        let mut marks = Vec::new();
        observer.advance(
            b"\x1b]7;file://mac.local/Users/me/d%20ir/%E4%B8%AD;x%25y\x07",
            |mark| marks.push(mark),
        );
        assert_eq!(observer.cwd(), Some("/Users/me/d ir/中;x%y"));
        assert!(marks.is_empty());
        assert_eq!(observer.state(), ShellState::Unknown);
        // 非法编码、非 UTF-8、其他协议和缺少路径都不覆盖已知目录。
        for bad in [
            &b"\x1b]7;file://host/bad%zz\x07"[..],
            b"\x1b]7;file://host/%FF\x07",
            b"\x1b]7;kitty-shell-cwd://host/tmp\x07",
            b"\x1b]7;file://host\x07",
        ] {
            observer.advance(bad, |_| {});
        }
        assert_eq!(observer.cwd(), Some("/Users/me/d ir/中;x%y"));
    }

    #[test]
    fn lifecycle_marks_update_state_and_last_status() {
        let mut observer = ShellObserver::default();
        assert_eq!(observer.last_status(), None);
        observer.advance(b"\x1b]133;A\x07", |_| {});
        assert_eq!(observer.state(), ShellState::Prompt);
        observer.advance(b"\x1b]133;C\x07", |_| {});
        assert_eq!(observer.state(), ShellState::Running);
        observer.advance(b"\x1b]133;D;1\x07", |_| {});
        assert_eq!(observer.state(), ShellState::Running);
        assert_eq!(observer.last_status(), Some(1));
        observer.advance(b"\x1b]133;A\x07", |_| {});
        assert_eq!(observer.state(), ShellState::Prompt);
        assert_eq!(observer.last_status(), Some(1));
    }

    #[test]
    fn running_command_text_is_reported_until_the_next_prompt() {
        let mut observer = ShellObserver::default();
        observer.advance(
            b"\x1b]777;next-terminal;cmd;tail%20-f%20%E6%97%A5%E5%BF%97.log\x07\x1b]133;C\x07",
            |_| {},
        );
        assert_eq!(observer.state(), ShellState::Running);
        assert_eq!(observer.command(), Some("tail -f 日志.log"));
        // 被截断的多字节字符不让整条命令丢失；空命令和非法编码不显示。
        observer.advance(b"\x1b]777;next-terminal;cmd;ab%E6\x07", |_| {});
        assert_eq!(observer.command(), Some("ab\u{fffd}"));
        observer.advance(b"\x1b]777;next-terminal;cmd;%20\x07", |_| {});
        assert_eq!(observer.command(), None);
        observer.advance(b"\x1b]777;next-terminal;cmd;ls\x07", |_| {});
        observer.advance(b"\x1b]777;next-terminal;cmd;%zz\x07", |_| {});
        assert_eq!(observer.command(), None);
        observer.advance(
            b"\x1b]777;next-terminal;cmd;ls\x07\x1b]133;D;0\x07\x1b]133;A\x07",
            |_| {},
        );
        assert_eq!(observer.command(), None);
    }

    fn command(observer: &mut ShellObserver, text: &str, output: &[u8], exit: u8) {
        observer.advance(
            format!("\x1b]777;next-terminal;cmd;{text}\x07\x1b]133;C\x07").as_bytes(),
            |_| {},
        );
        observer.advance(output, |_| {});
        observer.advance(
            format!("\x1b]133;D;{exit}\x07\x1b]133;A\x07").as_bytes(),
            |_| {},
        );
    }

    #[test]
    fn each_command_becomes_a_record_with_plain_text_output() {
        let mut observer = ShellObserver::default();
        // 提示符和回显在命令开始之前，不属于输出。
        observer.advance(b"\x1b]133;A\x07$ ls\r\n", |_| {});
        observer.advance(b"\x1b]7;file://host/work\x07", |_| {});
        command(
            &mut observer,
            "ls",
            b"\x1b[1;34msrc\x1b[0m\r\nREADME.md\r\n\r\n ",
            0,
        );
        command(&mut observer, "false", b"", 1);
        let records = observer.records(10);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].sequence, 1);
        assert_eq!(records[0].command, "ls");
        assert_eq!(records[0].cwd.as_deref(), Some("/work"));
        assert_eq!(records[0].output, "src\nREADME.md");
        assert_eq!(records[0].exit_code, Some(0));
        assert!(!records[0].running);
        assert!(records[0].finished_ms.is_some());
        assert_eq!(records[1].command, "false");
        assert_eq!(records[1].output, "");
        assert_eq!(records[1].exit_code, Some(1));
        assert_eq!(observer.records(1)[0].sequence, 2);
    }

    #[test]
    fn running_command_exposes_output_so_far_and_progress_lines_collapse() {
        let mut observer = ShellObserver::default();
        observer.advance(
            b"\x1b]777;next-terminal;cmd;build\x07\x1b]133;C\x07",
            |_| {},
        );
        observer.advance(b"10%\r50%\r100%\r\nab\x08c\r\nlast", |_| {});
        let running = &observer.records(10)[0];
        assert!(running.running);
        assert_eq!(running.exit_code, None);
        assert_eq!(running.output, "100%\nac\nlast");
        observer.advance(b"\x1b]133;D;0\x07", |_| {});
        let finished = &observer.records(10)[0];
        assert!(!finished.running);
        assert_eq!(finished.output, "100%\nac\nlast");
    }

    #[test]
    fn full_screen_programs_are_flagged_and_their_screen_is_not_output() {
        let mut observer = ShellObserver::default();
        command(
            &mut observer,
            "vim",
            b"before\r\n\x1b[?1049hSCREEN CONTENT\x1b[?1049lafter\r\n",
            0,
        );
        let record = &observer.records(1)[0];
        assert!(record.fullscreen);
        assert_eq!(record.output, "before\nafter");
    }

    #[test]
    fn long_output_keeps_the_tail_and_old_records_are_dropped() {
        let mut observer = ShellObserver::default();
        let mut output = "x".repeat(MAX_OUTPUT + 10).into_bytes();
        output.extend(b"\r\nTAIL");
        command(&mut observer, "big", &output, 0);
        let record = &observer.records(1)[0];
        assert!(record.truncated);
        assert!(record.output.len() <= MAX_OUTPUT);
        assert!(record.output.ends_with("\nTAIL"));
        for _ in 0..MAX_RECORDS + 5 {
            command(&mut observer, "true", b"", 0);
        }
        let records = observer.records(usize::MAX);
        assert_eq!(records.len(), MAX_RECORDS);
        // 按序号取记录：被丢弃的、最新的和还没产生的。
        assert_eq!(observer.last_sequence(), MAX_RECORDS as u64 + 6);
        assert!(observer.record(1).is_none());
        assert_eq!(observer.record(7).unwrap().sequence, 7);
        assert_eq!(
            observer.record(observer.last_sequence()).unwrap().command,
            "true"
        );
        assert!(observer.record(observer.last_sequence() + 1).is_none());
        assert!(observer.record(0).is_none());
        assert_eq!(records.last().unwrap().sequence, MAX_RECORDS as u64 + 6);
    }

    #[test]
    fn marks_survive_every_possible_chunk_boundary_and_keep_order() {
        let bytes = b"text\x1b]133;A\x07prompt\x1b]133;C\x1b\\output\x1b]133;D;1\x07";
        let expected = [
            ShellMark::PromptStarted,
            ShellMark::CommandStarted,
            ShellMark::CommandFinished(Some(1)),
        ];
        for split in 0..=bytes.len() {
            let mut observer = ShellObserver::default();
            let mut marks = Vec::new();
            observer.advance(&bytes[..split], |mark| marks.push(mark));
            observer.advance(&bytes[split..], |mark| marks.push(mark));
            assert_eq!(marks, expected);
        }
    }

    #[test]
    fn ordinary_output_and_unrelated_or_invalid_osc_do_not_create_marks() {
        let mut observer = ShellObserver::default();
        let mut marks = Vec::new();
        observer.advance(b"133;A hello\x1b]0;title\x07\x1b]133;B\x07\x1b]133;D;no\x07\x1b]133;D;256\x07\x1b]133;A;extra\x07\x1b]777;next-terminal;zle;1;start;1\x07", |mark| marks.push(mark));
        assert!(marks.is_empty());
        assert_eq!(observer.state(), ShellState::Unknown);
        observer.advance(b"\x1b]133;D\x1b\\", |mark| marks.push(mark));
        assert_eq!(marks, [ShellMark::CommandFinished(None)]);
    }
}
