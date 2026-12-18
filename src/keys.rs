//! 键盘、粘贴和滚轮到终端字节／行数的转换。纯函数，不持有窗口或会话状态。
use gpui_kit::Keystroke;

/// 把一次按键编码为写入 PTY 的字节；无法表示的组合返回 `None`。
pub fn key_bytes(key: &Keystroke, application_cursor: bool) -> Option<Vec<u8>> {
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
    // macOS 习惯：Cmd+←／→ 到行首行尾，Cmd+退格删到行首；Option+←／→ 按词移动，
    // Option+退格／Delete 按词删除。其余 Option 组合保留系统的特殊字符输入。
    if key.modifiers.platform {
        let line: &[u8] = match key.key.as_str() {
            "left" => b"\x01",
            "right" => b"\x05",
            "backspace" => b"\x15",
            _ => return None,
        };
        return Some(line.to_vec());
    }
    if key.modifiers.alt {
        let word: Option<&[u8]> = match key.key.as_str() {
            "left" => Some(b"\x1bb"),
            "right" => Some(b"\x1bf"),
            "backspace" => Some(b"\x1b\x7f"),
            "delete" => Some(b"\x1bd"),
            _ => None,
        };
        if let Some(word) = word {
            return Some(word.to_vec());
        }
    }
    let cursor = |normal: &'static [u8], application: &'static [u8]| {
        if application_cursor {
            application
        } else {
            normal
        }
    };
    let special: &[u8] = match key.key.as_str() {
        "enter" => b"\r",
        "backspace" => b"\x7f",
        "tab" if key.modifiers.shift => b"\x1b[Z",
        "tab" => b"\t",
        "pageup" => b"\x1b[5~",
        "pagedown" => b"\x1b[6~",
        "escape" => b"\x1b",
        "space" => b" ",
        "delete" => b"\x1b[3~",
        "up" => cursor(b"\x1b[A", b"\x1bOA"),
        "down" => cursor(b"\x1b[B", b"\x1bOB"),
        "right" => cursor(b"\x1b[C", b"\x1bOC"),
        "left" => cursor(b"\x1b[D", b"\x1bOD"),
        "home" => b"\x1b[H",
        "end" => b"\x1b[F",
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
        assert_eq!(key_bytes(&keystroke("ctrl-c"), false), Some(vec![3]));
        assert_eq!(key_bytes(&keystroke("ctrl-["), false), Some(vec![27]));
        assert_eq!(key_bytes(&keystroke("ctrl-f1"), false), None);
        assert_eq!(key_bytes(&keystroke("up"), false), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(&keystroke("up"), true), Some(b"\x1bOA".to_vec()));
        assert_eq!(key_bytes(&keystroke("backspace"), false), Some(vec![0x7f]));
        assert_eq!(
            key_bytes(&keystroke("shift-tab"), false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            key_bytes(&keystroke("pageup"), false),
            Some(b"\x1b[5~".to_vec())
        );
        assert_eq!(
            key_bytes(&keystroke("delete"), false),
            Some(b"\x1b[3~".to_vec())
        );
    }

    #[test]
    fn mac_line_and_word_shortcuts_map_to_readline_sequences() {
        assert_eq!(key_bytes(&keystroke("cmd-left"), false), Some(vec![1]));
        assert_eq!(key_bytes(&keystroke("cmd-right"), false), Some(vec![5]));
        assert_eq!(
            key_bytes(&keystroke("cmd-backspace"), false),
            Some(vec![0x15])
        );
        assert_eq!(key_bytes(&keystroke("cmd-t"), false), None);
        assert_eq!(
            key_bytes(&keystroke("alt-left"), true),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            key_bytes(&keystroke("alt-right"), false),
            Some(b"\x1bf".to_vec())
        );
        assert_eq!(
            key_bytes(&keystroke("alt-backspace"), false),
            Some(b"\x1b\x7f".to_vec())
        );
        // 其余 Option 组合仍输入系统给出的字符。
        assert_eq!(
            key_bytes(&keystroke("alt-e->é"), false),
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
}
