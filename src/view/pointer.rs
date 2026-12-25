//! 鼠标和滚轮：程序请求了鼠标事件时转给程序，否则用来选择文字和回看历史。
//! 按住 Shift 始终由终端处理，这样在接管鼠标的程序里也能选择和复制。
use super::TerminalWindow;
use crate::keys::{scroll_lines, wheel_bytes};
use crate::mouse::{MouseAction, mouse_bytes};
use crate::pane::Pane;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::{TermMode, viewport_to_point};
use gpui_kit::{
    Context, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Window,
    px,
};

/// 这次事件是否归程序所有。回看历史时屏幕内容和程序的坐标对不上，仍由终端处理。
fn program_owns_mouse(pane: &Pane, modifiers: &Modifiers) -> bool {
    pane.is_running()
        && !modifiers.shift
        && pane.mode().intersects(TermMode::MOUSE_MODE)
        && pane.history().0 == 0
}

impl TerminalWindow {
    /// 窗口坐标所在的格子（列，行）和左右半边；网格外的位置取最近的格子。
    fn cell_at(&self, position: gpui_kit::Point<Pixels>) -> Option<((usize, usize), Side)> {
        let offset = position - self.grid_bounds?.origin;
        let x = f32::from(offset.x) / f32::from(self.cell.width);
        let row = (f32::from(offset.y) / self.theme.metrics.line_height)
            .floor()
            .clamp(0.0, self.grid_size.rows as f32 - 1.0) as usize;
        let column = x.floor().clamp(0.0, self.grid_size.columns as f32 - 1.0) as usize;
        let side = if x - (column as f32) < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        Some(((column, row), side))
    }

    fn selection_position(&self, position: gpui_kit::Point<Pixels>) -> Option<(GridPoint, Side)> {
        let ((column, row), side) = self.cell_at(position)?;
        let terminal = self.pane()?.terminal.as_ref()?;
        Some((
            viewport_to_point(
                terminal.grid().display_offset(),
                GridPoint::new(row, Column(column)),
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

    pub(super) fn on_scroll(
        &mut self,
        event: &gpui_kit::ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.in_grid(event.position) {
            return;
        }
        let line_height = self.theme.metrics.line_height;
        let cell = self.cell_at(event.position).map(|(cell, _)| cell);
        let Some(pane) = self.pane_mut() else { return };
        if matches!(event.touch_phase, gpui_kit::TouchPhase::Started) {
            pane.scroll_remainder = 0.0;
        }
        let delta = event.delta.pixel_delta(px(line_height));
        // macOS 把 Shift+滚轮变成横向滚动；它在这里表示“由终端处理”，仍按纵向算。
        let delta = if event.modifiers.shift && f32::from(delta.y) == 0.0 {
            delta.x
        } else {
            delta.y
        };
        let delta = f32::from(delta) / line_height;
        let lines = scroll_lines(delta, &mut pane.scroll_remainder);
        cx.stop_propagation();
        if lines == 0 {
            return;
        }
        let mode = pane.mode();
        if program_owns_mouse(pane, &event.modifiers) {
            let action = MouseAction::Wheel { up: lines > 0 };
            if let Some(bytes) =
                cell.and_then(|cell| mouse_bytes(action, cell, &event.modifiers, mode))
            {
                pane.write(&bytes.repeat(lines.unsigned_abs() as usize));
            }
            return;
        }
        if mode.contains(TermMode::ALT_SCREEN) {
            // 全屏程序没有回看历史。程序自己接管鼠标时（按着 Shift）不代为翻页。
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

    pub(super) fn on_mouse_down(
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
        let cell = self.cell_at(event.position).map(|(cell, _)| cell);
        let Some(pane) = self.pane_mut() else { return };
        if program_owns_mouse(pane, &event.modifiers) {
            // 只为激活窗口的那一下点击不转给程序。
            if let Some(cell) = cell.filter(|_| !event.first_mouse) {
                pane.report_mouse(MouseAction::Press(event.button), cell, &event.modifiers);
                cx.notify();
            }
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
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

    pub(super) fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cell = self.cell_at(event.position).map(|(cell, _)| cell);
        let in_grid = self.in_grid(event.position);
        let Some(pane) = self.pane_mut() else { return };
        // 按下时归程序的拖动一直归程序，中途按 Shift 或移出网格也一样。
        let held = pane.reported_button.is_some();
        if held || (in_grid && !pane.selecting && program_owns_mouse(pane, &event.modifiers)) {
            if let Some(cell) = cell {
                let action = MouseAction::Move(pane.reported_button);
                pane.report_mouse(action, cell, &event.modifiers);
            }
        } else if event.dragging() {
            self.drag_selection(event.position, false, cx);
        } else {
            pane.selecting = false;
        }
    }

    pub(super) fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cell = self.cell_at(event.position).map(|(cell, _)| cell);
        let Some(pane) = self.pane_mut() else { return };
        if pane.reported_button == Some(event.button) {
            if let Some(cell) = cell {
                pane.report_mouse(MouseAction::Release(event.button), cell, &event.modifiers);
            }
            pane.reported_button = None;
        } else if event.button == MouseButton::Left {
            self.drag_selection(event.position, true, cx);
        }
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
}
