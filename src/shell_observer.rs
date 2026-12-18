//! 被动观察 shell 集成发出的 OSC 133（命令生命周期）和 OSC 7（当前目录）。
//! 前台程序也能输出这些序列，因此只用于展示。
use alacritty_terminal::vte::{Parser, Perform};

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
}

impl ShellObserver {
    pub fn advance(&mut self, bytes: &[u8], mut on_mark: impl FnMut(ShellMark)) {
        struct Marks<'a, F>(&'a mut ShellObserver, F);
        impl<F: FnMut(ShellMark)> Perform for Marks<'_, F> {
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
                    ShellMark::CommandStarted => self.0.state = ShellState::Running,
                    ShellMark::CommandFinished(code) => self.0.last_status = code,
                }
                (self.1)(mark);
            }
        }
        // 解析器在借用期间移出，结束后放回，保留跨块的未完成序列。
        let mut parser = std::mem::take(&mut self.parser);
        parser.advance(&mut Marks(self, &mut on_mark), bytes);
        self.parser = parser;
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
