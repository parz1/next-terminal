//! 键盘、粘贴和滚轮到终端字节／行数的转换。纯函数，不持有窗口或会话状态。
use alacritty_terminal::term::TermMode;
use gpui_kit::{Keystroke, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Press,
    Repeat,
    Release,
}

/// 把一次按键编码为写入 PTY 的字节；无法表示的组合返回 `None`。
/// 程序启用了扩展键盘协议（kitty keyboard protocol）时按协议编码，否则用传统编码。
pub fn key_bytes(key: &Keystroke, action: KeyAction, mode: TermMode) -> Option<Vec<u8>> {
    if action == KeyAction::Release && !mode.contains(TermMode::REPORT_EVENT_TYPES) {
        return None;
    }
    // Cmd 属于应用：只有几个 macOS 行编辑习惯转成 readline 按键，任何模式下都一样。
    if key.modifiers.platform {
        let line: &[u8] = match key.key.as_str() {
            _ if action == KeyAction::Release || key.modifiers.control => return None,
            "left" => b"\x01",
            "right" => b"\x05",
            "backspace" => b"\x15",
            _ => return None,
        };
        return Some(line.to_vec());
    }
    if mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL) {
        protocol_bytes(key, action, mode)
    } else {
        legacy_bytes(key, mode.contains(TermMode::APP_CURSOR))
    }
}

/// 功能键的编号和结尾字符：`CSI 编号 ; 修饰键 结尾`。编号为 1 且没有修饰键时省略。
fn function_key(name: &str) -> Option<(u32, char)> {
    Some(match name {
        "up" => (1, 'A'),
        "down" => (1, 'B'),
        "right" => (1, 'C'),
        "left" => (1, 'D'),
        "end" => (1, 'F'),
        "home" => (1, 'H'),
        "f1" => (1, 'P'),
        "f2" => (1, 'Q'),
        "f3" => (13, '~'),
        "f4" => (1, 'S'),
        "insert" => (2, '~'),
        "delete" => (3, '~'),
        "pageup" => (5, '~'),
        "pagedown" => (6, '~'),
        "f5" => (15, '~'),
        "f6" => (17, '~'),
        "f7" => (18, '~'),
        "f8" => (19, '~'),
        "f9" => (20, '~'),
        "f10" => (21, '~'),
        "f11" => (23, '~'),
        "f12" => (24, '~'),
        _ => return None,
    })
}

/// 协议里的修饰键数值：1 加上各位之和。
fn modifier_value(key: &Keystroke) -> u32 {
    1 + u32::from(key.modifiers.shift)
        + 2 * u32::from(key.modifiers.alt)
        + 4 * u32::from(key.modifiers.control)
}

/// 按键产生的可见文字；回车、Tab 等控制字符不算。
fn printable_text(key: &Keystroke) -> Option<&str> {
    key.key_char
        .as_deref()
        .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
}

/// 扩展键盘协议：https://sw.kovidgoyal.net/kitty/keyboard-protocol/
fn protocol_bytes(key: &Keystroke, action: KeyAction, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = modifier_value(key);
    let release = action == KeyAction::Release;
    let event = match action {
        _ if !mode.contains(TermMode::REPORT_EVENT_TYPES) => "",
        KeyAction::Press => "",
        KeyAction::Repeat => ":2",
        KeyAction::Release => ":3",
    };
    if let Some((number, end)) = function_key(&key.key) {
        let text = match (modifiers, event, number) {
            (1, "", 1) => format!("\x1b[{end}"),
            (1, "", _) => format!("\x1b[{number}{end}"),
            _ => format!("\x1b[{number};{modifiers}{event}{end}"),
        };
        return Some(text.into_bytes());
    }
    let all_keys = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let (code, legacy) = match key.key.as_str() {
        "escape" => (27, None),
        "enter" => (13, Some(b"\r")),
        "tab" => (9, Some(b"\t")),
        "backspace" => (127, Some(b"\x7f")),
        "space" => (32, None),
        name => {
            let mut chars = name.chars();
            let c = chars.next().filter(|_| chars.next().is_none())?;
            (u32::from(c.to_lowercase().next()?), None)
        }
    };
    // 回车、Tab、退格不带修饰键时保持原样，程序崩溃后用户仍能在 shell 里输入 reset。
    if let Some(legacy) = legacy
        && !all_keys
    {
        if release {
            return None;
        }
        if modifiers == 1 {
            return Some(legacy.to_vec());
        }
    }
    if let Some(text) = printable_text(key)
        && !key.modifiers.control
        && !release
    {
        // Option 在 macOS 上用来输入特殊字符（Option+空格除外），其余文字在没有要求
        // “所有按键都用转义序列”时也直接发送。
        let special = key.modifiers.alt && key.key != "space";
        if special || (!all_keys && !key.modifiers.alt) {
            return Some(text.as_bytes().to_vec());
        }
    }
    let mut sequence = format!("\x1b[{code}");
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS)
        && key.modifiers.shift
        && let Some(shifted) = char::from_u32(code).filter(char::is_ascii_lowercase)
    {
        sequence.push_str(&format!(":{}", u32::from(shifted.to_ascii_uppercase())));
    }
    let text = printable_text(key).filter(|_| {
        all_keys
            && mode.contains(TermMode::REPORT_ASSOCIATED_TEXT)
            && !release
            && !key.modifiers.control
            && !key.modifiers.alt
    });
    if modifiers != 1 || !event.is_empty() || text.is_some() {
        sequence.push_str(&format!(";{modifiers}{event}"));
    }
    if let Some(text) = text {
        let codes: Vec<_> = text.chars().map(|c| u32::from(c).to_string()).collect();
        sequence.push_str(&format!(";{}", codes.join(":")));
    }
    sequence.push('u');
    Some(sequence.into_bytes())
}

/// 输入法上屏的文字。通常原样写入；程序要求所有按键都用转义序列时，单个 ASCII 字符
/// 视为一次按键，中文等组字结果仍作为文字发送。
pub fn text_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    let mut chars = text.chars();
    if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC)
        && let (Some(c), None) = (chars.next(), chars.next())
        && (c == ' ' || c.is_ascii_graphic())
    {
        let key = Keystroke {
            modifiers: Modifiers {
                shift: c.is_ascii_uppercase(),
                ..Modifiers::default()
            },
            key: if c == ' ' {
                "space".into()
            } else {
                c.to_ascii_lowercase().to_string()
            },
            key_char: Some(c.to_string()),
        };
        if let Some(bytes) = protocol_bytes(&key, KeyAction::Press, mode) {
            return bytes;
        }
    }
    text.as_bytes().to_vec()
}

fn legacy_bytes(key: &Keystroke, application_cursor: bool) -> Option<Vec<u8>> {
    // macOS 习惯：Option+←／→ 按词移动，Option+退格／Delete 按词删除，Option+回车是
    // 带 Meta 的回车。其余 Option 组合保留系统的特殊字符输入。
    if key.modifiers.alt && !key.modifiers.control && !key.modifiers.shift {
        let word: Option<&[u8]> = match key.key.as_str() {
            "left" => Some(b"\x1bb"),
            "right" => Some(b"\x1bf"),
            "backspace" => Some(b"\x1b\x7f"),
            "delete" => Some(b"\x1bd"),
            "enter" => Some(b"\x1b\r"),
            _ => None,
        };
        if let Some(word) = word {
            return Some(word.to_vec());
        }
    }
    if let Some((number, end)) = function_key(&key.key) {
        let modifiers = modifier_value(key);
        // 传统编码里 F1–F4 自成一组：不带修饰键时用 SS3，F3 的结尾是 R。
        let (number, end) = if key.key == "f3" {
            (1, 'R')
        } else {
            (number, end)
        };
        let arrow = matches!(end, 'A'..='D');
        let text = if modifiers != 1 {
            format!("\x1b[{number};{modifiers}{end}")
        } else if matches!(end, 'P'..='S') || (arrow && application_cursor) {
            format!("\x1bO{end}")
        } else if number == 1 {
            format!("\x1b[{end}")
        } else {
            format!("\x1b[{number}{end}")
        };
        return Some(text.into_bytes());
    }
    if key.modifiers.control {
        let byte = match key.key.as_str() {
            "space" | "@" => 0,
            "[" => 27,
            "\\" => 28,
            "]" => 29,
            "^" => 30,
            "_" => 31,
            name if name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() => {
                name.as_bytes()[0].to_ascii_uppercase() - b'@'
            }
            _ => return None,
        };
        return Some(vec![byte]);
    }
    let special: &[u8] = match key.key.as_str() {
        "enter" => b"\r",
        "backspace" => b"\x7f",
        "tab" if key.modifiers.shift => b"\x1b[Z",
        "tab" => b"\t",
        "escape" => b"\x1b",
        "space" => b" ",
        _ => return key.key_char.as_ref().map(|text| text.as_bytes().to_vec()),
    };
    Some(special.to_vec())
}

/// 只产生可见文本的按键（可带 Shift），交给平台输入法处理，再经输入法上屏写入 PTY。
/// 这样拼音等输入法能先拿到按键开始组字；回车、方向键和 Ctrl／Alt／Cmd 组合仍由
/// `key_bytes` 直接编码。
pub fn is_text_input(key: &Keystroke) -> bool {
    let modifiers = &key.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
        return false;
    }
    key.key_char
        .as_deref()
        .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control))
}

pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if bracketed {
        // ESC 不能从粘贴内容中提前结束 bracketed paste。
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.replace('\n', "\r").into_bytes()
    }
}

/// 全屏程序（less、man、vim 等）没有回看历史：滚轮按行转成方向键，
/// 正数表示向上滚。
pub fn wheel_bytes(lines: i32, application_cursor: bool) -> Vec<u8> {
    let key: &[u8] = match (lines > 0, application_cursor) {
        (true, false) => b"\x1b[A",
        (true, true) => b"\x1bOA",
        (false, false) => b"\x1b[B",
        (false, true) => b"\x1bOB",
    };
    key.repeat(lines.unsigned_abs() as usize)
}

/// 触控板的小位移累计到完整行；反向滚动立即丢弃旧方向的余量。
pub fn scroll_lines(delta: f32, remainder: &mut f32) -> i32 {
    if delta != 0.0 && delta.signum() != remainder.signum() {
        *remainder = 0.0;
    }
    *remainder += delta;
    let lines = remainder.trunc() as i32;
    *remainder -= lines as f32;
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keystroke(source: &'static str) -> Keystroke {
        Keystroke::parse(source).unwrap()
    }

    #[test]
    fn wheel_lines_and_small_trackpad_deltas_scroll_in_both_directions() {
        use gpui_kit::{ScrollDelta, point, px};
        const LINE_HEIGHT: f32 = 22.0;
        let mut remainder = 0.0;
        for (event, expected) in [
            (ScrollDelta::Lines(point(0.0, 3.0)), 3),
            (ScrollDelta::Pixels(point(px(0.0), px(11.0))), 0),
            (ScrollDelta::Pixels(point(px(0.0), px(11.0))), 1),
            (ScrollDelta::Pixels(point(px(0.0), px(17.0))), 0),
            (ScrollDelta::Pixels(point(px(0.0), px(-11.0))), 0),
            (ScrollDelta::Pixels(point(px(0.0), px(-11.0))), -1),
            (ScrollDelta::Lines(point(0.0, -3.0)), -3),
        ] {
            let delta = f32::from(event.pixel_delta(px(LINE_HEIGHT)).y) / LINE_HEIGHT;
            assert_eq!(scroll_lines(delta, &mut remainder), expected);
        }
    }

    #[test]
    fn paste_normalizes_line_endings_for_the_active_mode() {
        assert_eq!(paste_bytes("a\r\nb\rc\nd", false), b"a\rb\rc\rd");
        assert_eq!(
            paste_bytes("中\r\nb\rc\nd", true),
            "\x1b[200~中\nb\nc\nd\x1b[201~".as_bytes()
        );
    }

    #[test]
    fn bracketed_paste_cannot_be_closed_by_clipboard_escape_sequences() {
        assert_eq!(
            paste_bytes("a\x1b[201~b", true),
            b"\x1b[200~a[201~b\x1b[201~"
        );
    }

    #[test]
    fn printable_keys_go_to_the_input_method_and_commands_do_not() {
        for source in ["a->a", "shift-a->A", "space-> ", "1->1", "/->/"] {
            assert!(is_text_input(&keystroke(source)), "{source}");
        }
        for source in [
            "enter",
            "backspace",
            "tab->\t",
            "escape",
            "up",
            "ctrl-c->c",
            "alt-e->é",
            "cmd-v->v",
            "fn-a->a",
        ] {
            assert!(!is_text_input(&keystroke(source)), "{source}");
        }
    }

    #[test]
    fn control_and_cursor_keys_follow_terminal_modes() {
        assert_eq!(legacy_bytes(&keystroke("ctrl-c"), false), Some(vec![3]));
        assert_eq!(legacy_bytes(&keystroke("ctrl-["), false), Some(vec![27]));
        assert_eq!(legacy_bytes(&keystroke("ctrl-1"), false), None);
        assert_eq!(
            legacy_bytes(&keystroke("up"), false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            legacy_bytes(&keystroke("up"), true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            legacy_bytes(&keystroke("backspace"), false),
            Some(vec![0x7f])
        );
        assert_eq!(
            legacy_bytes(&keystroke("shift-tab"), false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            legacy_bytes(&keystroke("pageup"), false),
            Some(b"\x1b[5~".to_vec())
        );
        assert_eq!(
            legacy_bytes(&keystroke("delete"), false),
            Some(b"\x1b[3~".to_vec())
        );
    }

    #[test]
    fn mac_line_and_word_shortcuts_map_to_readline_sequences() {
        assert_eq!(
            key_bytes(&keystroke("cmd-left"), KeyAction::Press, TermMode::empty()),
            Some(vec![1])
        );
        assert_eq!(
            key_bytes(&keystroke("cmd-right"), KeyAction::Press, TermMode::empty()),
            Some(vec![5])
        );
        assert_eq!(
            key_bytes(
                &keystroke("cmd-backspace"),
                KeyAction::Press,
                TermMode::empty()
            ),
            Some(vec![0x15])
        );
        assert_eq!(
            key_bytes(&keystroke("cmd-t"), KeyAction::Press, TermMode::empty()),
            None
        );
        assert_eq!(
            legacy_bytes(&keystroke("alt-left"), true),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            legacy_bytes(&keystroke("alt-right"), false),
            Some(b"\x1bf".to_vec())
        );
        assert_eq!(
            legacy_bytes(&keystroke("alt-backspace"), false),
            Some(b"\x1b\x7f".to_vec())
        );
        // 其余 Option 组合仍输入系统给出的字符。
        assert_eq!(
            legacy_bytes(&keystroke("alt-e->é"), false),
            Some("é".as_bytes().to_vec())
        );
    }

    #[test]
    fn wheel_in_full_screen_programs_becomes_cursor_keys() {
        assert_eq!(wheel_bytes(2, false), b"\x1b[A\x1b[A");
        assert_eq!(wheel_bytes(-1, false), b"\x1b[B");
        assert_eq!(wheel_bytes(1, true), b"\x1bOA");
        assert_eq!(wheel_bytes(-2, true), b"\x1bOB\x1bOB");
    }

    #[test]
    fn legacy_function_keys_and_modified_cursor_keys_use_xterm_sequences() {
        for (source, expected) in [
            ("f1", "\x1bOP"),
            ("f3", "\x1bOR"),
            ("f5", "\x1b[15~"),
            ("f12", "\x1b[24~"),
            ("shift-up", "\x1b[1;2A"),
            ("ctrl-right", "\x1b[1;5C"),
            ("ctrl-f3", "\x1b[1;5R"),
            ("shift-delete", "\x1b[3;2~"),
            ("home", "\x1b[H"),
            ("shift-enter", "\r"),
            ("alt-enter", "\x1b\r"),
        ] {
            let bytes = legacy_bytes(&keystroke(source), false).unwrap();
            assert_eq!(String::from_utf8(bytes).unwrap(), expected, "{source}");
        }
    }

    fn protocol(source: &'static str, action: KeyAction, mode: TermMode) -> Option<String> {
        key_bytes(&keystroke(source), action, mode).map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn protocol_distinguishes_modified_enter_from_enter() {
        // Claude Code 请求 1+4，Codex 请求 1+2+4。
        let mode = TermMode::DISAMBIGUATE_ESC_CODES
            | TermMode::REPORT_ALTERNATE_KEYS
            | TermMode::APP_CURSOR;
        for (source, expected) in [
            ("enter", "\r"),
            ("shift-enter", "\x1b[13;2u"),
            ("alt-enter", "\x1b[13;3u"),
            ("ctrl-enter", "\x1b[13;5u"),
            ("tab", "\t"),
            ("shift-tab", "\x1b[9;2u"),
            ("backspace", "\x7f"),
            ("alt-backspace", "\x1b[127;3u"),
            ("escape", "\x1b[27u"),
            ("ctrl-c", "\x1b[99;5u"),
            ("ctrl-shift-c", "\x1b[99:67;6u"),
            ("ctrl-space", "\x1b[32;5u"),
            ("up", "\x1b[A"),
            ("alt-left", "\x1b[1;3D"),
            ("pageup", "\x1b[5~"),
            ("f3", "\x1b[13~"),
            ("cmd-left", "\x01"),
            ("a->a", "a"),
            ("shift-a->A", "A"),
            ("alt-e->é", "é"),
        ] {
            assert_eq!(
                protocol(source, KeyAction::Press, mode).as_deref(),
                Some(expected),
                "{source}"
            );
        }
        assert_eq!(protocol("a->a", KeyAction::Release, mode), None);
    }

    #[test]
    fn protocol_reports_repeat_and_release_only_when_requested() {
        use KeyAction::{Release, Repeat};
        let mode = TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_EVENT_TYPES;
        let all = mode | TermMode::REPORT_ALL_KEYS_AS_ESC;
        for (source, action, mode, expected) in [
            ("up", Repeat, mode, Some("\x1b[1;1:2A")),
            ("up", Release, mode, Some("\x1b[1;1:3A")),
            ("a->a", Repeat, mode, Some("a")),
            ("a->a", Release, mode, Some("\x1b[97;1:3u")),
            ("enter", Release, mode, None),
            ("shift-enter", Release, mode, None),
            ("cmd-left", Release, mode, None),
            ("enter", Release, all, Some("\x1b[13;1:3u")),
            ("a->a", Repeat, all, Some("\x1b[97;1:2u")),
        ] {
            assert_eq!(
                protocol(source, action, mode).as_deref(),
                expected,
                "{source} {action:?}"
            );
        }
        assert_eq!(protocol("up", Release, TermMode::empty()), None);
    }

    #[test]
    fn committed_text_becomes_keys_only_when_all_keys_are_escaped() {
        let all = TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALL_KEYS_AS_ESC;
        let with_text = all | TermMode::REPORT_ASSOCIATED_TEXT;
        assert_eq!(text_bytes("a", TermMode::DISAMBIGUATE_ESC_CODES), b"a");
        assert_eq!(text_bytes("a", all), b"\x1b[97u");
        assert_eq!(text_bytes("A", with_text), b"\x1b[97;2;65u");
        assert_eq!(text_bytes(" ", all), b"\x1b[32u");
        assert_eq!(text_bytes("中", all), "中".as_bytes());
        assert_eq!(text_bytes("ni", all), b"ni");
    }
}
