//! 网格以外的外框：标题栏和会话侧栏。
use super::TerminalWindow;
use crate::chrome::split_path;
use crate::pane::{Pane, Status};
use crate::theme::{Rgb, Theme, color, mix, tint};
use gpui_kit::{Context, Div, MouseButton, MouseDownEvent, Stateful, Window, div, prelude::*, px};

fn status_color(status: Status, theme: &Theme) -> Rgb {
    let colors = &theme.colors;
    match status {
        Status::Idle | Status::Ended => colors.text_faint,
        Status::Running => colors.accent,
        Status::Finished => colors.success,
        Status::Failed => colors.danger,
    }
}

/// 双击标题区域按系统设置缩放或最小化窗口；单击不落到终端里。
fn title_click(event: &MouseDownEvent, window: &mut Window, cx: &mut gpui_kit::App) {
    if event.click_count == 2 {
        window.titlebar_double_click();
    }
    cx.stop_propagation();
}

impl TerminalWindow {
    /// 会话的状态标记：一道竖着的细签。已结束的会话没有签。
    pub(super) fn status_mark(&self, status: Status) -> Div {
        let mark = div().flex_shrink_0().w(px(2.)).h(px(10.)).rounded_full();
        if status == Status::Ended {
            mark
        } else {
            mark.bg(color(status_color(status, &self.theme)))
        }
    }

    /// 标题栏的小按钮。图形用细线画，不依赖字体里的符号。
    fn icon_button(&self, id: &'static str, lines: Vec<Div>) -> Stateful<Div> {
        let hover = tint(self.theme.colors.foreground, 0.08);
        div()
            .id(id)
            .relative()
            .flex_shrink_0()
            .size(px(18.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .children(lines)
    }

    /// 图形里的一段细线：位置和大小以 18px 的按钮为准。
    fn icon_line(&self, x: f32, y: f32, width: f32, height: f32) -> Div {
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(width))
            .h(px(height))
            .bg(color(self.theme.colors.text_muted))
    }

    /// 总览和新建会话两个按钮：侧栏显示时在侧栏顶端，否则在标题栏右端。
    fn window_actions(&self, cx: &mut Context<Self>) -> Div {
        let overview = (0..3)
            .map(|row| self.icon_line(4., 5.5 + 3. * row as f32, 10., 1.))
            .collect();
        let plus = vec![
            self.icon_line(4., 8.5, 10., 1.),
            self.icon_line(8.5, 4., 1., 10.),
        ];
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .when(self.panes.len() > 1, |row| {
                row.child(self.icon_button("overview", overview).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_switcher(cx);
                        cx.stop_propagation();
                    }),
                ))
            })
            .child(self.icon_button("new-session", plus).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.new_pane(window, cx);
                    cx.stop_propagation();
                }),
            ))
    }

    /// 透明标题栏：正中是当前目录，最后一段亮、前面的路径淡。
    /// 侧栏收起而会话不止一个时，右端显示当前位置。
    pub(super) fn render_title_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        let sidebar = self.sidebar_shown();
        let counter = (self.panes.len() > 1 && !sidebar)
            .then(|| format!("{}/{}", self.active + 1, self.panes.len()));
        let (parent, name) = split_path(&self.window_title);
        div()
            .relative()
            .h(px(metrics.title_height))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .px(px(if sidebar {
                metrics.padding_x
            } else {
                metrics.title_inset
            }))
            .font(self.theme.mono_font())
            .text_size(px(metrics.ui_small))
            .text_color(color(colors.text_faint))
            .on_mouse_down(MouseButton::Left, title_click)
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .overflow_hidden()
                    .child(div().min_w_0().truncate().child(parent.to_owned()))
                    .child(
                        div()
                            .flex_shrink_0()
                            .when(window.is_window_active(), |name| {
                                name.text_color(color(colors.text_muted))
                            })
                            .child(name.to_owned()),
                    ),
            )
            .when(!sidebar, |bar| {
                bar.child(
                    div()
                        .absolute()
                        .right(px(5.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .children(counter)
                        .child(self.window_actions(cx)),
                )
            })
    }

    /// 侧栏里一个会话的补充说明：打开它的 agent，或正在跑命令时所在的目录。
    /// 空闲会话的标题本身就是目录名，不再重复。
    fn session_detail(&self, pane: &Pane, title: &str) -> Option<String> {
        if let Some(agent) = &pane.agent {
            return Some(agent.clone());
        }
        let directory = pane.directory(self.home.as_deref());
        let (_, name) = split_path(&directory);
        (name != title).then(|| name.trim_end_matches('/').to_owned())
    }

    /// 会话侧栏：每个会话一行。细签表示状态，随后是正在跑的命令或目录名，
    /// 右边是补充说明和 ⌘1…9 对应的数字。
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.theme.metrics;
        let colors = self.theme.colors;
        let rows: Vec<_> = self
            .panes
            .iter()
            .enumerate()
            .map(|(index, pane)| {
                let active = index == self.active;
                let title = pane.title(self.home.as_deref());
                let detail = self.session_detail(pane, &title);
                let from_agent = pane.agent.is_some();
                div()
                    .id(("session", pane.id))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(22.))
                    .px(px(6.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_color(color(if active {
                        colors.foreground
                    } else {
                        colors.text_muted
                    }))
                    .when(active, |row| row.bg(tint(colors.foreground, 0.07)))
                    .when(!active, |row| {
                        row.hover(|style| style.bg(tint(colors.foreground, 0.035)))
                    })
                    .child(self.status_mark(pane.status()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font(self.theme.mono_font())
                            .child(title),
                    )
                    .children(detail.map(|detail| {
                        div()
                            .flex_shrink_0()
                            .max_w(px(56.))
                            .truncate()
                            .text_size(px(metrics.ui_small))
                            // agent 的名字略带一点蓝，和目录名区分开，但不抢状态色。
                            .text_color(color(if from_agent {
                                mix(colors.accent, colors.text_faint, 0.35)
                            } else {
                                colors.text_faint
                            }))
                            .child(detail)
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(7.))
                            .text_right()
                            .text_size(px(metrics.ui_small))
                            .text_color(color(colors.text_faint))
                            .children((index < 9).then(|| (index + 1).to_string())),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.activate(index, window, cx);
                            cx.stop_propagation();
                        }),
                    )
            })
            .collect();
        div()
            .w(px(metrics.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(color(colors.border))
            .child(
                div()
                    .h(px(metrics.title_height))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .pr(px(5.))
                    .on_mouse_down(MouseButton::Left, title_click)
                    .child(self.window_actions(cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .px(px(5.))
                    .overflow_hidden()
                    .children(rows),
            )
    }
}
