//! Cmd+P 总览：所有会话的列表，按标题和目录筛选，下方预览选中的会话。
use super::TerminalWindow;
use crate::keys::is_text_input;
use crate::theme::{color, tint};
use gpui_kit::{Context, KeyDownEvent, MouseButton, Window, div, prelude::*, px};

/// 选中会话预览的行数。
const PREVIEW_LINES: usize = 5;
/// 列表最多同时显示的行数，更多时随选中位置滚动。
const VISIBLE_ROWS: usize = 10;

/// Cmd+P 总览：所有会话的列表，输入文字可以筛选。
#[derive(Default)]
pub(super) struct Switcher {
    pub(super) query: String,
    /// 筛选结果中的选中位置。
    pub(super) selected: usize,
}

impl TerminalWindow {
    pub(super) fn toggle_switcher(&mut self, cx: &mut Context<Self>) {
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
    pub(super) fn matches(&self, query: &str) -> Vec<usize> {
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

    pub(super) fn switcher_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    /// 总览：浮在窗口上方的一个小面板，一行筛选文字、会话列表和选中会话的预览。
    pub(super) fn render_switcher(
        &self,
        switcher: &Switcher,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        let home = self.home.as_deref();
        let matches = self.matches(&switcher.query);
        let selected = switcher.selected.min(matches.len().saturating_sub(1));
        let line = || div().h(px(1.)).w_full().bg(color(colors.border));
        let rows: Vec<_> = matches
            .iter()
            .enumerate()
            .skip((selected + 1).saturating_sub(VISIBLE_ROWS))
            .take(VISIBLE_ROWS)
            .map(|(position, &index)| {
                let pane = &self.panes[index];
                let chosen = position == selected;
                let title = pane.title(home);
                let directory = pane.directory(home);
                div()
                    .id(("switch", pane.id))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(22.))
                    .px(px(8.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_color(color(if chosen {
                        colors.foreground
                    } else {
                        colors.text_muted
                    }))
                    .when(chosen, |row| row.bg(tint(colors.foreground, 0.08)))
                    .when(!chosen, |row| {
                        row.hover(|style| style.bg(tint(colors.foreground, 0.035)))
                    })
                    .child(self.status_mark(pane.status()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font(self.theme.mono_font())
                            .child(title.clone()),
                    )
                    .when(directory != title, |row| {
                        row.child(
                            div()
                                .max_w(px(200.))
                                .truncate()
                                .text_size(px(metrics.ui_small))
                                .text_color(color(colors.text_faint))
                                .child(directory),
                        )
                    })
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
        let preview = matches
            .get(selected)
            .map(|&index| self.panes[index].preview(PREVIEW_LINES))
            .filter(|lines| !lines.is_empty());
        let empty = switcher.query.is_empty();
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_start()
            .justify_center()
            .pt(px(metrics.title_height + 24.))
            .px(px(20.))
            .bg(tint(colors.background, 0.6))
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
                    .max_w(px(400.))
                    .flex()
                    .flex_col()
                    .rounded(px(7.))
                    .bg(color(colors.surface_raised))
                    .border_1()
                    .border_color(color(colors.border))
                    .shadow_md()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(28.))
                            .px(px(12.))
                            .child(if empty {
                                div().text_color(color(colors.text_faint)).child("筛选会话")
                            } else {
                                div().child(switcher.query.clone())
                            })
                            .child(
                                div()
                                    .text_size(px(metrics.ui_small))
                                    .text_color(color(colors.text_faint))
                                    .child(matches.len().to_string()),
                            ),
                    )
                    .child(line())
                    .when(!rows.is_empty(), |panel| {
                        panel.child(div().flex().flex_col().gap(px(1.)).p(px(4.)).children(rows))
                    })
                    .when(matches.is_empty(), |panel| {
                        panel.child(
                            div()
                                .px(px(12.))
                                .py(px(6.))
                                .text_color(color(colors.text_faint))
                                .child("没有匹配的会话"),
                        )
                    })
                    .when_some(preview, |panel, preview| {
                        panel.child(line()).child(
                            div()
                                .flex()
                                .flex_col()
                                .px(px(12.))
                                .py(px(6.))
                                .font(self.theme.mono_font())
                                .text_size(px(9.5))
                                .line_height(px(13.))
                                .text_color(color(colors.text_faint))
                                .children(
                                    preview.into_iter().map(|line| div().truncate().child(line)),
                                ),
                        )
                    }),
            )
    }
}
