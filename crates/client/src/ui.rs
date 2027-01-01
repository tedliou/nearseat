//! 以 Direct2D 繪製的介面元件。座標單位是 96 DPI 的像素，由繪圖目標換算成實際大小。

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::HDC,
        },
    },
    core::{HSTRING, w},
};

pub const TITLE_BAR: f32 = 44.0;

#[derive(Clone, Copy)]
pub struct Color(u32, f32);

pub const INK: Color = Color(0x1b1f1e, 1.0);
pub const SOFT: Color = Color(0x515856, 1.0);
pub const WHITE: Color = Color(0xffffff, 1.0);
pub const BAR: Color = Color(0xeceeed, 1.0);
pub const LINE: Color = Color(0xd9dddb, 1.0);
pub const BORDER: Color = Color(0xa9adab, 1.0);
pub const FIELD: Color = Color(0x8d9391, 1.0);
pub const ACCENT: Color = Color(0x0b5f5a, 1.0);
pub const ACCENT_HOVER: Color = Color(0x094c48, 1.0);
pub const ERROR_BACKGROUND: Color = Color(0xfbe9e4, 1.0);
pub const ERROR_TEXT: Color = Color(0x7c2413, 1.0);
pub const SHADE: Color = Color(0x1b1f1e, 0.55);
pub const CLOSE_HOVER: Color = Color(0xc42b1c, 1.0);

/// Segoe Fluent Icons 的字元。
pub mod icon {
    pub const MINIMIZE: &str = "\u{E921}";
    pub const MAXIMIZE: &str = "\u{E922}";
    pub const RESTORE: &str = "\u{E923}";
    pub const CLOSE: &str = "\u{E8BB}";
    pub const FULL_SCREEN: &str = "\u{E740}";
    pub const SOUND: &str = "\u{E767}";
    pub const MUTED: &str = "\u{E74F}";
    pub const COMPUTER: &str = "\u{E7F4}";
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Area {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn contains(&self, (x, y): (f32, f32)) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    fn rect(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.width,
            bottom: self.y + self.height,
        }
    }

    /// 框線畫在像素中央才會清晰。
    fn inset(self, amount: f32) -> Self {
        Self::new(
            self.x + amount,
            self.y + amount,
            self.width - amount * 2.0,
            self.height - amount * 2.0,
        )
    }
}

#[derive(Clone, Copy)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
pub struct Text {
    pub size: f32,
    pub color: Color,
    pub bold: bool,
    pub align: Align,
}

impl Text {
    pub const BODY: Self = Self {
        size: 15.0,
        color: INK,
        bold: false,
        align: Align::Left,
    };
    pub const SOFT: Self = Self {
        size: 14.0,
        color: SOFT,
        ..Self::BODY
    };
    pub const STRONG: Self = Self {
        bold: true,
        ..Self::BODY
    };
    pub const HEADING: Self = Self {
        size: 20.0,
        bold: true,
        ..Self::BODY
    };
    pub const TITLE: Self = Self {
        size: 28.0,
        bold: true,
        ..Self::BODY
    };

    pub const fn color(self, color: Color) -> Self {
        Self { color, ..self }
    }

    pub const fn align(self, align: Align) -> Self {
        Self { align, ..self }
    }
}

/// 建立繪圖資源的工廠，整個程式共用一份。
pub struct Toolkit {
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    write: IDWriteFactory,
}

impl Toolkit {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let target = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                ..Default::default()
            })?;
            // 疊加視窗是透明背景，不能使用 ClearType。
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = target.CreateSolidColorBrush(&INK.value(), None)?;
            Ok(Self {
                target,
                brush,
                write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
            })
        }
    }

    /// 文字在指定寬度內換行後的高度。
    pub fn text_height(&self, text: &str, width: f32, style: Text) -> Result<f32> {
        let layout = self.layout(text, width, f32::MAX, style, true)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { layout.GetMetrics(&mut metrics)? };
        Ok(metrics.height.ceil())
    }

    fn layout(
        &self,
        text: &str,
        width: f32,
        height: f32,
        style: Text,
        wrap: bool,
    ) -> Result<IDWriteTextLayout> {
        unsafe {
            let write = &self.write;
            let weight = if style.bold {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            let format = write.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size,
                // 決定中文字使用的備援字型。
                w!("zh-TW"),
            )?;
            format.SetTextAlignment(match style.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            if !wrap {
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let ellipsis = write.CreateEllipsisTrimmingSign(&format)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                format.SetTrimming(&trimming, &ellipsis)?;
            }
            let text = HSTRING::from(text);
            write
                .CreateTextLayout(&text, &format, width, height)
                .context("無法排列文字")
        }
    }

    /// 在 `dc` 上繪製一個畫面，回傳可以點按的區域。
    pub fn paint<A>(
        &self,
        dc: HDC,
        size: (i32, i32),
        scale: f32,
        pointer: Option<(f32, f32)>,
        focus: Option<usize>,
        draw: impl FnOnce(&mut Canvas<A>) -> Result<()>,
    ) -> Result<Vec<(Area, A)>> {
        let mut canvas = Canvas {
            toolkit: self,
            pointer,
            focus,
            targets: Vec::new(),
            width: size.0 as f32 / scale,
            height: size.1 as f32 / scale,
        };
        unsafe {
            let bounds = RECT {
                left: 0,
                top: 0,
                right: size.0,
                bottom: size.1,
            };
            self.target.BindDC(dc, &bounds)?;
            self.target.SetDpi(scale * 96.0, scale * 96.0);
            self.target.BeginDraw();
            self.target.Clear(None);
            let result = draw(&mut canvas);
            self.target.EndDraw(None, None)?;
            result?;
        }
        Ok(canvas.targets)
    }
}

impl Color {
    fn value(self) -> D2D1_COLOR_F {
        let channel = |shift: u32| (self.0 >> shift & 0xFF) as f32 / 255.0;
        D2D1_COLOR_F {
            r: channel(16),
            g: channel(8),
            b: channel(0),
            a: self.1,
        }
    }
}

/// 一次繪製。`A` 是點按後執行的動作。
pub struct Canvas<'a, A> {
    toolkit: &'a Toolkit,
    pointer: Option<(f32, f32)>,
    /// 以鍵盤選取的元件，依加入的順序編號。
    focus: Option<usize>,
    targets: Vec<(Area, A)>,
    pub width: f32,
    pub height: f32,
}

impl<A> Canvas<'_, A> {
    pub fn fill(&self, area: Area, color: Color) {
        unsafe {
            self.toolkit
                .target
                .FillRectangle(&area.rect(), self.brush(color));
        }
    }

    pub fn round(&self, area: Area, radius: f32, color: Color) {
        let shape = rounded(area, radius);
        unsafe {
            self.toolkit
                .target
                .FillRoundedRectangle(&shape, self.brush(color));
        }
    }

    pub fn outline(&self, area: Area, radius: f32, width: f32, color: Color) {
        let shape = rounded(area.inset(width / 2.0), radius);
        unsafe {
            self.toolkit
                .target
                .DrawRoundedRectangle(&shape, self.brush(color), width, None);
        }
    }

    /// 在範圍內垂直置中繪製一行，太長時以省略號結尾。
    pub fn text(&self, text: &str, area: Area, style: Text) -> Result<()> {
        let layout = self
            .toolkit
            .layout(text, area.width, area.height, style, false)?;
        unsafe { layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)? };
        self.draw(&layout, area, style.color);
        Ok(())
    }

    /// 從範圍上方開始繪製，會自動換行。
    pub fn paragraph(&self, text: &str, area: Area, style: Text) -> Result<()> {
        let layout = self
            .toolkit
            .layout(text, area.width, f32::MAX, style, true)?;
        self.draw(&layout, area, style.color);
        Ok(())
    }

    /// 單行文字的寬度。
    pub fn measure(&self, text: &str, style: Text) -> Result<f32> {
        // 寬度沒有限制，只有靠左對齊時量測結果才正確。
        let style = style.align(Align::Left);
        let layout = self
            .toolkit
            .layout(text, f32::MAX, f32::MAX, style, false)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { layout.GetMetrics(&mut metrics)? };
        Ok(metrics.widthIncludingTrailingWhitespace.ceil())
    }

    pub fn icon(&self, glyph: &str, area: Area, size: f32, color: Color) -> Result<()> {
        unsafe {
            let format = self.toolkit.write.CreateTextFormat(
                w!("Segoe Fluent Icons"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-US"),
            )?;
            let glyph: Vec<u16> = glyph.encode_utf16().collect();
            let layout =
                self.toolkit
                    .write
                    .CreateTextLayout(&glyph, &format, area.width, area.height)?;
            layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            self.draw(&layout, area, color);
        }
        Ok(())
    }

    /// 登記可以點按的範圍，回傳滑鼠是否在上面。
    pub fn target(&mut self, area: Area, action: A) -> bool {
        if self.focus == Some(self.targets.len()) {
            self.outline(area.inset(-3.0), 8.0, 2.0, INK);
        }
        self.targets.push((area, action));
        self.pointer.is_some_and(|pointer| area.contains(pointer))
    }

    /// 主要按鈕，回傳寬度。
    pub fn primary(&mut self, label: &str, x: f32, y: f32, action: A) -> Result<f32> {
        let style = Text::STRONG.color(WHITE).align(Align::Center);
        let area = Area::new(x, y, self.measure(label, style)? + 44.0, 44.0);
        let hovered = self.target(area, action);
        self.round(area, 6.0, if hovered { ACCENT_HOVER } else { ACCENT });
        self.text(label, area, style)?;
        Ok(area.width)
    }

    /// 次要按鈕，回傳寬度。
    pub fn secondary(&mut self, label: &str, x: f32, y: f32, action: A) -> Result<f32> {
        let style = Text::BODY.align(Align::Center);
        let area = Area::new(x, y, self.measure(label, style)? + 40.0, 44.0);
        let hovered = self.target(area, action);
        self.round(area, 6.0, if hovered { BAR } else { WHITE });
        self.outline(area, 6.0, 1.0, BORDER);
        self.text(label, area, style)?;
        Ok(area.width)
    }

    /// 只有圖示的按鈕。
    pub fn icon_button(&mut self, glyph: &str, area: Area, hover: Color, action: A) -> Result<()> {
        let hovered = self.target(area, action);
        if hovered {
            self.fill(area, hover);
        }
        let color = if hovered && hover.0 == CLOSE_HOVER.0 {
            WHITE
        } else {
            INK
        };
        self.icon(glyph, area, 11.0, color)
    }

    fn draw(&self, layout: &IDWriteTextLayout, area: Area, color: Color) {
        let origin = windows_numerics::Vector2 {
            x: area.x,
            y: area.y,
        };
        unsafe {
            self.toolkit.target.DrawTextLayout(
                origin,
                layout,
                self.brush(color),
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }

    fn brush(&self, color: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.toolkit.brush.SetColor(&color.value()) };
        &self.toolkit.brush
    }
}

fn rounded(area: Area, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: area.rect(),
        radiusX: radius,
        radiusY: radius,
    }
}
