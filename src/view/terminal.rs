//! 当前会话的网格区域，以及浮在网格上的小标签。
use super::TerminalWindow;
use crate::grid::{self, CellMetrics, CursorFocus, GridMetrics};
use crate::pane::Lifecycle;
use crate::theme::{color, tint};
use gpui_kit::{
    AnyElement, Bounds, Context, Div, ElementInputHandler, Pixels, canvas, div, fill, point,
    prelude::*, px, size,
};

impl TerminalWindow {
    pub(super) fn grid_metrics(
        &self,
        origin: gpui_kit::Point<Pixels>,
        cell: CellMetrics,
    ) -> GridMetrics {
        GridMetrics {
            origin,
            cell,
            line_height: px(self.theme.metrics.line_height),
            font_size: px(self.theme.metrics.font_size),
        }
    }

    /// 终端光标所在格子的左上角（窗口坐标）；光标不在可见区域时返回 None。
    pub(super) fn cursor_origin(&self) -> Option<gpui_kit::Point<Pixels>> {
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

    pub(super) fn render_terminal(&self, cx: &mut Context<Self>) -> AnyElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        let area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .px(px(metrics.padding_x))
            .pb(px(metrics.padding_bottom))
            .bg(color(colors.background))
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
                            + px(this.theme.metrics.padding_x - 5.);
                        window.paint_quad(
                            fill(
                                Bounds::new(point(x, bounds.origin.y + top), size(px(2.), thumb)),
                                tint(this.theme.colors.text_muted, 0.45),
                            )
                            .corner_radii(px(1.)),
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
                        .top(px(2.))
                        .right(px(metrics.padding_x + 4.))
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
                                .px(px(8.))
                                .py(px(3.))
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
                                .px(px(8.))
                                .py(px(3.))
                                .text_color(color(colors.danger))
                                .child(reason),
                        ),
                )
            })
            .into_any_element()
    }

    /// 浮在网格上的小标签：回看位置、行列提示和结束原因共用同一种样式。
    pub(super) fn overlay(&self) -> Div {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        div()
            .absolute()
            .px(px(6.))
            .py(px(1.))
            .rounded(px(4.))
            .bg(color(colors.surface_raised))
            .border_1()
            .border_color(color(colors.border))
            .font(self.theme.mono_font())
            .text_size(px(metrics.ui_small))
            .text_color(color(colors.text_muted))
    }
}
