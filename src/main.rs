use gpui_kit::{
    App, AppContext, Bounds, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};

mod chrome;
mod grid;
mod ime;
mod keys;
mod pane;
mod theme;
mod view;

use theme::Theme;
use view::TerminalWindow;

fn main() {
    // run 启动原生应用事件循环；窗口事件和绘制由 GPUI 调度。
    gpui_kit::application().run(|cx: &mut App| {
        gpui_kit::init(cx);
        cx.set_global(Theme::ink());
        // macOS 关闭最后一个窗口通常不会退出应用，这里显式结束进程。
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(900.0), px(600.0)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(480.0), px(320.0))),
                // 透明标题栏让终端背景延伸到窗口顶部；红绿灯按钮与自绘标题垂直居中。
                titlebar: Some(TitlebarOptions {
                    title: Some("Next Terminal".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.0), px(13.0))),
                }),
                ..Default::default()
            },
            cx,
            |window, cx| cx.new(|cx| TerminalWindow::new(window, cx)),
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
