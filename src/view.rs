//! 终端窗口：会话的新建、切换与关闭，行列尺寸，以及各部分界面的组合。
//! 输入、鼠标、总览、外框和控制接口分别在 `view/` 下的子模块；会话本身在 `pane`。
mod frame;
mod input;
mod pointer;
mod remote;
mod switcher;
mod terminal;

use crate::grid::CellMetrics;
use crate::pane::Pane;
use crate::theme::{Metrics, Theme, color};
use gpui_kit::{
    Bounds, ClipboardItem, Context, FocusHandle, MouseButton, Pixels, Render, Window, div,
    prelude::*, px,
};
use kototerm::control;
use kototerm::screen::GridSize;
use remote::start_control;
use std::time::{Duration, Instant};
use switcher::Switcher;

/// 调整窗口时行列提示停留的时间。
const SIZE_HINT: Duration = Duration::from_millis(900);

pub struct TerminalWindow {
    panes: Vec<Pane>,
    active: usize,
    next_pane_id: usize,
    /// 用户是否允许显示侧栏；只有一个会话时无论如何都不显示。
    sidebar_enabled: bool,
    switcher: Option<Switcher>,
    focus: FocusHandle,
    grid_size: GridSize,
    cell: CellMetrics,
    grid_bounds: Option<Bounds<Pixels>>,
    home: Option<String>,
    window_title: String,
    theme: Theme,
    /// 最近一次因调整窗口改变行列的时间，用于短暂显示行列提示。
    resized_at: Option<Instant>,
    /// 供其他程序使用的本地控制接口；窗口关闭时随之移除。
    control: Option<control::Server>,
}

impl TerminalWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let theme = Theme::global(cx).clone();
        let focus = cx.focus_handle();
        // 主题是全局令牌；设置页替换主题时，视图重新测量格宽并重排。
        cx.observe_global_in::<Theme>(window, |this, window, cx| {
            this.theme = Theme::global(cx).clone();
            this.sync_size(window, cx);
        })
        .detach();
        focus.focus(window, cx);
        let cell = CellMetrics::measure(window, &theme);
        let grid_size = available_grid_size(window, cell.width, &theme.metrics, false);
        let (control, calls) = start_control();
        let mut view = Self {
            panes: Vec::new(),
            active: 0,
            next_pane_id: 0,
            sidebar_enabled: true,
            switcher: None,
            focus,
            grid_size,
            cell,
            grid_bounds: None,
            home: std::env::var("HOME").ok(),
            window_title: String::new(),
            theme,
            resized_at: None,
            control,
        };
        view.open_pane(kototerm::pty::launch_directory(), None, true, window, cx);
        if let Some(calls) = calls {
            view.serve_control(calls, window, cx);
        }
        // 启动时的初始尺寸不算“调整窗口”，不显示行列提示。
        view.resized_at = None;
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = this.update(cx, |this, cx| this.close_window(window, cx));
            false
        });
        cx.observe_window_bounds(window, |this, window, cx| {
            this.sync_size(window, cx);
        })
        .detach();
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        view
    }

    // -----------------------------------------------------------------------
    // 会话管理

    fn pane(&self) -> Option<&Pane> {
        self.panes.get(self.active)
    }

    fn pane_mut(&mut self) -> Option<&mut Pane> {
        self.panes.get_mut(self.active)
    }

    fn sidebar_shown(&self) -> bool {
        self.sidebar_enabled && self.panes.len() > 1
    }

    /// 新开一个会话，返回它的编号；会话各自的事件循环把输出送回这里。
    /// `agent` 是通过控制接口打开时打开者的名字；`activate` 决定是否切过去。
    fn open_pane(
        &mut self,
        directory: std::path::PathBuf,
        agent: Option<String>,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        // 侧栏可能因为这个会话而出现，先按新布局算好行列再启动 shell。
        let sidebar = self.sidebar_enabled && !self.panes.is_empty();
        let size = available_grid_size(window, self.cell.width, &self.theme.metrics, sidebar);
        let mut environment = vec![(control::SESSION_ENV.to_owned(), id.to_string())];
        if let Some(server) = &self.control {
            environment.push((
                control::SOCKET_ENV.to_owned(),
                server.path().display().to_string(),
            ));
        }
        let (pane, events) = Pane::start(id, size, directory, environment, agent);
        if let Some(session) = &pane.session {
            let shutdown = session.shutdown.clone();
            cx.on_app_quit(move |_, _| {
                let shutdown = shutdown.clone();
                shutdown.request();
                async move {
                    shutdown.wait().await;
                }
            })
            .detach();
        }
        self.panes.push(pane);
        if activate {
            self.active = self.panes.len() - 1;
        }
        if let Some(events) = events {
            let executor = cx.background_executor().clone();
            let window_handle = window.window_handle();
            cx.spawn(async move |this, cx| {
                while let Ok(first) = events.recv().await {
                    let mut batch = vec![first];
                    // 有界通道 + 每帧合并，既限制积压，又避免逐字节触发重绘。
                    while batch.len() < 64 {
                        match events.try_recv() {
                            Ok(event) => batch.push(event),
                            Err(_) => break,
                        }
                    }
                    if window_handle
                        .update(cx, |_, window, cx| {
                            this.update(cx, |this, cx| this.handle_events(id, batch, window, cx))
                        })
                        .is_err()
                    {
                        break;
                    }
                    executor.timer(Duration::from_millis(16)).await;
                }
            })
            .detach();
        }
        self.sync_size(window, cx);
        self.update_window_title(window);
        id
    }

    fn handle_events(
        &mut self,
        id: usize,
        batch: Vec<kototerm::pty::Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.panes.iter().position(|pane| pane.id == id) else {
            return;
        };
        // 总览打开时用户看不到网格，后台完成的提示照常保留。
        let active = index == self.active && self.switcher.is_none();
        let mut remove = false;
        for event in batch {
            remove |= self.panes[index].handle_event(event, active);
        }
        // OSC 52：只有用户正看着的会话能写系统剪贴板，后台会话不能悄悄替换它。
        if let Some(text) = self.panes[index].take_clipboard()
            && active
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if remove {
            self.remove_pane(index, window, cx);
            return;
        }
        self.update_window_title(window);
        cx.notify();
    }

    /// shell 正常退出或用户关闭会话后把它移出窗口；最后一个会话结束时关窗。
    fn remove_pane(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.panes.remove(index);
        if self.panes.is_empty() {
            window.remove_window();
            return;
        }
        if self.active > index || self.active >= self.panes.len() {
            self.active -= 1;
        }
        self.activate(self.active, window, cx);
        self.sync_size(window, cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.panes.len() {
            return;
        }
        if let Some(pane) = self.pane_mut() {
            pane.preedit.clear();
            pane.selecting = false;
            pane.reported_button = None;
        }
        self.active = index;
        self.panes[index].mark_seen();
        self.update_window_title(window);
        cx.notify();
    }

    fn activate_relative(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.panes.len() as isize;
        if count > 1 {
            let index = (self.active as isize + delta).rem_euclid(count) as usize;
            self.activate(index, window, cx);
        }
    }

    fn new_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 新会话沿用当前会话所在的目录。
        let directory = self
            .pane()
            .map_or_else(kototerm::pty::launch_directory, Pane::cwd);
        self.switcher = None;
        self.open_pane(directory, None, true, window, cx);
    }

    /// Cmd+W：关闭当前会话。已经结束的会话直接移除，仍在运行的先回收 shell。
    fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_pane_at(self.active, window, cx);
    }

    fn close_pane_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get_mut(index) else {
            window.remove_window();
            return;
        };
        match &pane.session {
            Some(session) => {
                pane.closing = true;
                session.shutdown.request();
            }
            None => self.remove_pane(index, window, cx),
        }
    }

    /// 关闭按钮／Cmd+Q：回收所有会话的 shell 后再关窗。
    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shutdowns: Vec<_> = self
            .panes
            .iter_mut()
            .filter_map(|pane| {
                pane.preedit.clear();
                pane.session
                    .as_ref()
                    .map(|session| session.shutdown.clone())
            })
            .collect();
        for shutdown in &shutdowns {
            shutdown.request();
        }
        let handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            for shutdown in shutdowns {
                shutdown.wait().await;
            }
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        })
        .detach();
    }

    fn update_window_title(&mut self, window: &mut Window) {
        let title = self
            .pane()
            .map(|pane| pane.directory(self.home.as_deref()))
            .unwrap_or_default();
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }

    fn sync_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cell = CellMetrics::measure(window, &self.theme);
        let size = available_grid_size(
            window,
            cell.width,
            &self.theme.metrics,
            self.sidebar_shown(),
        );
        if size != self.grid_size {
            // 所有会话保持同一尺寸，切换时不需要重排。
            for pane in &mut self.panes {
                pane.resize(size);
            }
            self.grid_size = size;
            self.show_size_hint(cx);
        }
        self.cell = cell;
        cx.notify();
    }

    fn show_size_hint(&mut self, cx: &mut Context<Self>) {
        self.resized_at = Some(Instant::now());
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(SIZE_HINT).await;
            let _ = this.update(cx, |this, cx| {
                // 连续拖动时只有最后一次到期才收起提示。
                if this.resized_at.is_some_and(|at| at.elapsed() >= SIZE_HINT) {
                    this.resized_at = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for TerminalWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.theme.colors;
        let sidebar = self
            .sidebar_shown()
            .then(|| self.render_sidebar(cx).into_any_element());
        let terminal = self.render_terminal(cx);
        let title_bar = self.render_title_bar(window, cx).into_any_element();
        let switcher = self
            .switcher
            .as_ref()
            .map(|switcher| self.render_switcher(switcher, cx).into_any_element());
        div()
            .relative()
            .size_full()
            .flex()
            .overflow_hidden()
            .bg(color(colors.background))
            .text_color(color(colors.foreground))
            .font_family(self.theme.ui_family)
            .text_size(px(self.theme.metrics.ui_text))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_any_mouse_down(cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            // 按着键拖出窗口后松开也要收到，否则程序会以为键还按着。
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_mouse_up))
            // 侧栏从窗口顶端开始，红绿灯落在它的留白里；标题只属于右边的终端。
            .children(sidebar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(title_bar)
                    .child(terminal),
            )
            .children(switcher)
    }
}

/// 网格可用区域 = 窗口 − 标题栏 − 四周留白 − （显示时的）会话侧栏。
/// 布局与这里的计算共用同一份 Metrics，保证 PTY 行列与实际绘制一致。
fn available_grid_size(
    window: &Window,
    cell_width: Pixels,
    metrics: &Metrics,
    sidebar: bool,
) -> GridSize {
    let viewport = window.viewport_size();
    let sidebar = if sidebar { metrics.sidebar_width } else { 0.0 };
    GridSize::from_pixels(
        f32::from(viewport.width) - metrics.padding_x * 2.0 - sidebar,
        f32::from(viewport.height) - metrics.title_height - metrics.padding_bottom,
        f32::from(cell_width),
        metrics.line_height,
    )
}
