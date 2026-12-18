//! 界面设计令牌：颜色、字体与尺寸的唯一来源。视图和网格绘制都从这里取值，
//! 不在组件里散落十六进制颜色或像素常量。以后接入设置页或浅色主题时只替换 Theme。
use gpui_kit::{App, Font, FontFallbacks, Global, Hsla, Rgba, font, rgb, rgba};

/// 终端网格颜色使用 0xRRGGBB，便于纯函数测试；只在绘制时转换为 GPUI 颜色。
pub type Rgb = u32;

#[derive(Clone, Debug)]
pub struct Theme {
    pub mono_family: &'static str,
    pub ui_family: &'static str,
    pub metrics: Metrics,
    pub colors: Colors,
    pub ansi: [Rgb; 16],
}

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub font_size: f32,
    pub line_height: f32,
    /// 终端网格四周的留白；顶部留白由标题栏负责。
    pub padding_x: f32,
    pub padding_bottom: f32,
    pub title_height: f32,
    /// macOS 透明标题栏左侧为红绿灯按钮预留的宽度。
    pub title_inset: f32,
    /// 侧栏出现时，终端所在的“纸面”左上角的圆角。
    pub sheet_radius: f32,
    /// 侧栏出现时纸面顶部的留白；没有侧栏时标题栏本身就是留白。
    pub sheet_top: f32,
    /// 会话侧栏的宽度；只有一个会话时侧栏不出现。
    pub sidebar_width: f32,
    pub ui_text: f32,
    pub ui_small: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub background: Rgb,
    /// 侧栏和它上方标题栏的底色，比终端所在的纸面更深一层。
    pub backdrop: Rgb,
    pub foreground: Rgb,
    /// 浮层（尺寸提示、回看位置、输入法组字）的底色。
    pub surface_raised: Rgb,
    pub border: Rgb,
    pub text_muted: Rgb,
    pub text_faint: Rgb,
    pub selection: Rgb,
    pub cursor: Rgb,
    pub cursor_text: Rgb,
    /// 会话状态色：运行中、成功结束、失败。
    pub accent: Rgb,
    pub success: Rgb,
    pub danger: Rgb,
}

impl Global for Theme {}

impl Theme {
    pub fn global(cx: &App) -> &Theme {
        cx.global::<Theme>()
    }

    /// 默认主题“藍染”：底色取自最深的靛染（褐色，かちいろ），文字是未漂白的
    /// 纸白（生成り），光标是一枚朱印。其余颜色只表达状态，或来自终端输出。
    pub fn aizome() -> Self {
        Self {
            mono_family: MONO_FAMILY,
            ui_family: UI_FAMILY,
            metrics: Metrics {
                font_size: 13.0,
                line_height: 20.0,
                padding_x: 16.0,
                padding_bottom: 12.0,
                title_height: 40.0,
                title_inset: if cfg!(target_os = "macos") {
                    78.0
                } else {
                    12.0
                },
                sheet_radius: 10.0,
                sheet_top: 8.0,
                sidebar_width: 216.0,
                ui_text: 12.5,
                ui_small: 11.0,
            },
            colors: Colors {
                background: 0x161a30,
                backdrop: 0x0f1224,
                foreground: 0xe3ded1,
                surface_raised: 0x222746,
                border: 0x2a3054,
                text_muted: 0x9297b6,
                text_faint: 0x5b6187,
                selection: 0x30407a,
                cursor: 0xf2603f,
                cursor_text: 0x161a30,
                accent: 0x7fb4f0,
                success: 0x82cba0,
                danger: 0xf2603f,
            },
            // 紅、若竹、山吹、露草、藤、浅葱，在靛底上调到相近的明度。
            ansi: [
                0x262b4a, 0xef7180, 0x82cba0, 0xecc46c, 0x7fb4f0, 0xc0a5ea, 0x66c6cf, 0xcdc9bf,
                0x5b6187, 0xf7939e, 0xa3dcb9, 0xf5d893, 0xa5cbf7, 0xd5c1f3, 0x92dbe2, 0xf6f2e7,
            ],
        }
    }

    /// 终端文字的字体：等宽字体加中文回退。回退里靠前的字体没装时自动用下一个。
    pub fn mono_font(&self) -> Font {
        let mut face = font(self.mono_family);
        face.fallbacks = Some(FontFallbacks::from_fonts(
            MONO_FALLBACKS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        ));
        face
    }

    /// Alacritty 颜色索引：0–15 ANSI、16–231 色立方、232–255 灰阶，
    /// 256 起为前景、背景、光标及暗色变体（见 vte NamedColor）。
    pub fn indexed(&self, index: usize) -> Rgb {
        match index {
            0..=15 => self.ansi[index],
            16..=231 => {
                let value = index - 16;
                let level = |x: usize| if x == 0 { 0 } else { 55 + 40 * x as u32 };
                level(value / 36) << 16 | level((value / 6) % 6) << 8 | level(value % 6)
            }
            232..=255 => {
                let value = 8 + 10 * (index - 232) as u32;
                value << 16 | value << 8 | value
            }
            257 => self.colors.background,
            258 => self.colors.cursor,
            // DimBlack..DimWhite：向背景混合，而不是简单减半，避免暗色发脏。
            259..=266 => mix(self.ansi[index - 259], self.colors.background, 0.66),
            268 => mix(self.colors.foreground, self.colors.background, 0.66),
            _ => self.colors.foreground,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::aizome()
    }
}

// SF Mono 随系统的“终端”应用附带但没有注册为系统字体，启动时从那里载入（见 main）；
// 载入失败时 GPUI 会退回系统默认字体。
#[cfg(target_os = "macos")]
const MONO_FAMILY: &str = "SF Mono";
#[cfg(not(target_os = "macos"))]
const MONO_FAMILY: &str = "DejaVu Sans Mono";

/// 中文优先用霞鹜文楷等宽（装了的话），楷体笔画和靛底纸白的调子一致；否则是苹方。
const MONO_FALLBACKS: &[&str] = &["LXGW WenKai Mono", "PingFang SC", "Menlo"];

/// “终端”应用里 SF Mono 字体文件所在的目录。
pub const SF_MONO_DIRECTORY: &str =
    "/System/Applications/Utilities/Terminal.app/Contents/Resources/Fonts";
pub const SF_MONO_FILES: &[&str] = &[
    "SF-Mono-Regular.otf",
    "SF-Mono-RegularItalic.otf",
    "SF-Mono-Medium.otf",
    "SF-Mono-Semibold.otf",
    "SF-Mono-Bold.otf",
    "SF-Mono-BoldItalic.otf",
];

// 界面文字用系统字体，中文自动回退到苹方，比等宽字体里的中文回退更整齐。
#[cfg(target_os = "macos")]
const UI_FAMILY: &str = ".SystemUIFont";
#[cfg(not(target_os = "macos"))]
const UI_FAMILY: &str = "Noto Sans CJK SC";

/// 按比例混合两种颜色；`amount` 为前者所占比例。
pub fn mix(a: Rgb, b: Rgb, amount: f32) -> Rgb {
    let channel = |shift: u32| {
        let x = ((a >> shift) & 0xff) as f32;
        let y = ((b >> shift) & 0xff) as f32;
        ((x * amount + y * (1.0 - amount)).round() as u32).min(255) << shift
    };
    channel(16) | channel(8) | channel(0)
}

pub fn color(value: Rgb) -> Hsla {
    rgb(value).into()
}

/// 半透明颜色，例如浮层底色和滚动条。
pub fn tint(value: Rgb, alpha: f32) -> Rgba {
    rgba(value << 8 | (alpha.clamp(0.0, 1.0) * 255.0).round() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_covers_named_and_cube_indices() {
        let theme = Theme::aizome();
        assert_eq!(theme.indexed(1), theme.ansi[1]);
        assert_eq!(theme.indexed(16), 0x000000);
        assert_eq!(theme.indexed(231), 0xffffff);
        assert_eq!(theme.indexed(232), 0x080808);
        assert_eq!(theme.indexed(256), theme.colors.foreground);
        assert_eq!(theme.indexed(257), theme.colors.background);
        assert_eq!(theme.indexed(258), theme.colors.cursor);
        assert_eq!(theme.indexed(267), theme.colors.foreground);
        // 暗色在原色与背景之间。
        let dim_red = theme.indexed(260);
        assert!(dim_red >> 16 < theme.ansi[1] >> 16);
        assert!(dim_red >> 16 > theme.colors.background >> 16);
    }

    #[test]
    fn mix_and_tint_keep_channels_separate() {
        assert_eq!(mix(0xff0000, 0x0000ff, 1.0), 0xff0000);
        assert_eq!(mix(0xff0000, 0x0000ff, 0.0), 0x0000ff);
        assert_eq!(mix(0xffffff, 0x000000, 0.5), 0x808080);
        let tinted = tint(0xe6b75d, 0.5);
        assert!((tinted.a - 128.0 / 255.0).abs() < 1e-6);
        assert!((tinted.r - 0xe6 as f32 / 255.0).abs() < 1e-6);
    }
}
