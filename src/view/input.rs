//! 键盘、粘贴和输入法：把按键路由到快捷键、总览或当前会话。
use super::TerminalWindow;
use crate::grid;
use crate::keys::{KeyAction, is_text_input, key_bytes, paste_bytes, text_bytes};
use crate::pane::Pane;
use alacritty_terminal::Term;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{ClearMode, Handler};
use gpui_kit::{
    Bounds, ClipboardItem, Context, EntityInputHandler, KeyDownEvent, KeyUpEvent, Pixels,
    UTF16Selection, Window, point, px,
};
use std::ops::Range;

impl TerminalWindow {
    pub(super) fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let bracketed = self.mode().contains(TermMode::BRACKETED_PASTE);
            self.write_input(&paste_bytes(&text, bracketed), cx);
        }
    }

    /// Cmd+K：清空屏幕和回看历史，再让 shell 在顶部重画提示符。
    pub(super) fn clear(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.pane_mut() else { return };
        if pane.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        if let Some(terminal) = &mut pane.terminal {
            terminal.clear_screen(ClearMode::Saved);
        }
        self.write_input(b"\x0c", cx);
    }

    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let action = if event.is_held {
            KeyAction::Repeat
        } else {
            KeyAction::Press
        };
        if let Some(bytes) = key_bytes(key, action, self.mode()) {
            self.write_input(&bytes, cx);
            cx.stop_propagation();
        }
    }

    /// 只有请求了松开事件的程序才会收到；不动选区和回看位置。
    pub(super) fn on_key_up(&mut self, event: &KeyUpEvent, _: &mut Window, _: &mut Context<Self>) {
        let mode = self.mode();
        if self.switcher.is_some() {
            return;
        }
        if let Some(pane) = self.pane_mut()
            && pane.preedit.is_empty()
            && let Some(bytes) = key_bytes(&event.keystroke, KeyAction::Release, mode)
        {
            pane.write(&bytes);
        }
    }

    fn mode(&self) -> TermMode {
        self.pane().map_or(TermMode::empty(), Pane::mode)
    }

    pub(super) fn write_input(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if let Some(pane) = self.pane_mut() {
            pane.write_input(bytes);
            cx.notify();
        }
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
            self.write_input(&text_bytes(text, self.mode()), cx);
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
