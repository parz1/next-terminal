//! 鼠标事件到终端字节的转换（xterm 的 1000／1002／1003 模式）。纯函数，不持有窗口或会话状态。
use alacritty_terminal::term::TermMode;
use gpui_kit::{Modifiers, MouseButton};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press(MouseButton),
    Release(MouseButton),
    /// 移动；按着键时带上那个键。
    Move(Option<MouseButton>),
    /// 滚轮的一格。
    Wheel {
        up: bool,
    },
}

fn button_code(button: MouseButton) -> Option<u32> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    }
}

/// 把一次鼠标事件编码为写入 PTY 的字节。`cell` 是从 0 开始的（列，行）。
/// 程序没有请求这类事件，或旧式编码表示不了这个位置时返回 `None`。
pub fn mouse_bytes(
    action: MouseAction,
    cell: (usize, usize),
    modifiers: &Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let sgr = mode.contains(TermMode::SGR_MOUSE);
    let mut code = match action {
        MouseAction::Press(button) => button_code(button)?,
        // 旧式编码不区分松开的是哪个键，统一为 3。
        MouseAction::Release(button) => {
            let code = button_code(button)?;
            if sgr { code } else { 3 }
        }
        MouseAction::Move(button) => {
            let wanted = match button {
                Some(_) => TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION,
                None => TermMode::MOUSE_MOTION,
            };
            if !mode.intersects(wanted) {
                return None;
            }
            32 + button.map_or(Some(3), button_code)?
        }
        MouseAction::Wheel { up } => 64 + u32::from(!up),
    };
    code += 4 * u32::from(modifiers.shift)
        + 8 * u32::from(modifiers.alt)
        + 16 * u32::from(modifiers.control);
    let (column, row) = (cell.0 as u32 + 1, cell.1 as u32 + 1);
    if sgr {
        let end = if matches!(action, MouseAction::Release(_)) {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{column};{row}{end}").into_bytes());
    }
    // 旧式编码每个数加 32 后占一个字节；UTF-8 扩展用两字节字符表示更大的坐标。
    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    let mut bytes = b"\x1b[M".to_vec();
    for value in [code, column, row] {
        let value = value + 32;
        if utf8 {
            let c = char::from_u32(value).filter(|_| value < 0x800)?;
            bytes.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            bytes.push(u8::try_from(value).ok()?);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: MouseButton = MouseButton::Left;

    fn sgr(action: MouseAction, mode: TermMode) -> Option<String> {
        mouse_bytes(
            action,
            (4, 9),
            &Modifiers::default(),
            mode | TermMode::SGR_MOUSE,
        )
        .map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn sgr_reports_carry_button_position_and_release() {
        let mode = TermMode::MOUSE_REPORT_CLICK;
        for (action, expected) in [
            (MouseAction::Press(LEFT), "\x1b[<0;5;10M"),
            (MouseAction::Release(LEFT), "\x1b[<0;5;10m"),
            (MouseAction::Press(MouseButton::Right), "\x1b[<2;5;10M"),
            (MouseAction::Wheel { up: true }, "\x1b[<64;5;10M"),
            (MouseAction::Wheel { up: false }, "\x1b[<65;5;10M"),
        ] {
            assert_eq!(sgr(action, mode).as_deref(), Some(expected));
        }
    }

    #[test]
    fn movement_is_reported_only_when_requested() {
        let drag = MouseAction::Move(Some(LEFT));
        let hover = MouseAction::Move(None);
        assert_eq!(sgr(drag, TermMode::MOUSE_REPORT_CLICK), None);
        assert_eq!(
            sgr(drag, TermMode::MOUSE_DRAG).as_deref(),
            Some("\x1b[<32;5;10M")
        );
        assert_eq!(sgr(hover, TermMode::MOUSE_DRAG), None);
        assert_eq!(
            sgr(hover, TermMode::MOUSE_MOTION).as_deref(),
            Some("\x1b[<35;5;10M")
        );
        assert_eq!(sgr(MouseAction::Press(LEFT), TermMode::empty()), None);
    }

    #[test]
    fn legacy_encodings_offset_bytes_and_drop_unreachable_cells() {
        let mode = TermMode::MOUSE_REPORT_CLICK;
        let plain = Modifiers::default();
        let control = Modifiers {
            control: true,
            ..plain
        };
        let press = MouseAction::Press(LEFT);
        assert_eq!(
            mouse_bytes(press, (0, 0), &control, mode).unwrap(),
            b"\x1b[M\x30\x21\x21"
        );
        assert_eq!(
            mouse_bytes(MouseAction::Release(LEFT), (0, 0), &plain, mode).unwrap(),
            b"\x1b[M\x23\x21\x21"
        );
        assert_eq!(mouse_bytes(press, (300, 0), &plain, mode), None);
        assert_eq!(
            mouse_bytes(press, (300, 0), &plain, mode | TermMode::UTF8_MOUSE).unwrap(),
            "\x1b[M \u{14d}!".as_bytes()
        );
    }
}
