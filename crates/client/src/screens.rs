//! 各畫面的排列方式。尺寸與文字依定案的設計稿。

use anyhow::Result;

use crate::{
    app::{Action, PIN_LENGTH, Row, Transfer},
    format::byte_size,
    ui::{self, Align, Area, Canvas, TITLE_BAR, Text, icon},
};

/// 錯誤訊息的文字寬度。
pub const NOTICE_WIDTH: f32 = 720.0 - 80.0 - 32.0;

pub fn draw_small_bar(canvas: &mut Canvas<Action>) -> Result<()> {
    let width = canvas.width;
    canvas.fill(Area::new(0.0, 0.0, width, TITLE_BAR), ui::BAR);
    canvas.text(
        "Nearseat",
        Area::new(16.0, 0.0, 200.0, TITLE_BAR),
        Text::BODY,
    )?;
    let button = |index: f32| Area::new(width - 46.0 * index, 0.0, 46.0, TITLE_BAR);
    canvas.icon_button(icon::MINIMIZE, button(2.0), ui::LINE, Action::Minimize)?;
    canvas.icon_button(icon::CLOSE, button(1.0), ui::CLOSE_HOVER, Action::Close)
}

pub fn draw_session_bar(
    canvas: &mut Canvas<Action>,
    name: &str,
    latency: Option<f64>,
    muted: bool,
    zoomed: bool,
) -> Result<()> {
    let width = canvas.width;
    canvas.fill(Area::new(0.0, 0.0, width, TITLE_BAR), ui::BAR);
    canvas.icon(
        icon::COMPUTER,
        Area::new(12.0, 0.0, 24.0, TITLE_BAR),
        16.0,
        ui::INK,
    )?;
    let name_style = Text {
        size: 14.0,
        ..Text::STRONG
    };
    let name_width = canvas.measure(name, name_style)?.min(width * 0.4);
    canvas.text(
        name,
        Area::new(44.0, 0.0, name_width, TITLE_BAR),
        name_style,
    )?;
    if let Some(latency) = latency {
        let area = Area::new(54.0 + name_width, 0.0, 120.0, TITLE_BAR);
        canvas.text(&format!("{latency:.0} ms"), area, Text::SOFT)?;
    }

    let button = |index: f32| Area::new(width - 46.0 * index, 0.0, 46.0, TITLE_BAR);
    let separator = width - 46.0 * 3.0 - 7.0;
    let disconnect = Area::new(separator - 7.0 - 88.0, 0.0, 88.0, TITLE_BAR);
    let fullscreen = Area::new(disconnect.x - 46.0, 0.0, 46.0, TITLE_BAR);
    let sound = Area::new(fullscreen.x - 46.0, 0.0, 46.0, TITLE_BAR);
    let sound_icon = if muted { icon::MUTED } else { icon::SOUND };
    canvas.icon_button(sound_icon, sound, ui::LINE, Action::ToggleSound)?;
    canvas.icon_button(
        icon::FULL_SCREEN,
        fullscreen,
        ui::LINE,
        Action::ToggleFullscreen,
    )?;
    if canvas.target(disconnect, Action::Disconnect) {
        canvas.fill(disconnect, ui::LINE);
    }
    let label = Text {
        size: 14.0,
        align: Align::Center,
        ..Text::BODY
    };
    canvas.text("中斷連線", disconnect, label)?;
    canvas.fill(Area::new(separator, 12.0, 1.0, 20.0), ui::BORDER);
    let maximize = if zoomed {
        icon::RESTORE
    } else {
        icon::MAXIMIZE
    };
    canvas.icon_button(icon::MINIMIZE, button(3.0), ui::LINE, Action::Minimize)?;
    canvas.icon_button(maximize, button(2.0), ui::LINE, Action::Maximize)?;
    canvas.icon_button(icon::CLOSE, button(1.0), ui::CLOSE_HOVER, Action::Close)
}

fn background(canvas: &Canvas<Action>) {
    canvas.fill(Area::new(0.0, 0.0, canvas.width, canvas.height), ui::WHITE);
}

pub fn draw_connecting(canvas: &mut Canvas<Action>, name: &str) -> Result<()> {
    background(canvas);
    let width = canvas.width - 128.0;
    canvas.text(
        &format!("正在連線到 {name}"),
        Area::new(64.0, 196.0, width, 40.0),
        Text::TITLE,
    )?;
    canvas.round(Area::new(64.0, 260.0, width, 4.0), 2.0, ui::LINE);
    canvas.round(Area::new(64.0, 260.0, width * 0.4, 4.0), 2.0, ui::ACCENT);
    canvas.secondary("選擇其他 Mac", 64.0, 288.0, Action::ChooseOther)?;
    Ok(())
}

pub fn draw_picker(
    canvas: &mut Canvas<Action>,
    notice: Option<(&str, f32)>,
    rows: &[Row],
    input: &str,
) -> Result<()> {
    background(canvas);
    let (left, width) = (40.0, canvas.width - 80.0);
    let mut y = TITLE_BAR + 28.0;
    if let Some((notice, height)) = notice {
        canvas.round(
            Area::new(left, y, width, height + 28.0),
            8.0,
            ui::ERROR_BACKGROUND,
        );
        let area = Area::new(left + 16.0, y + 14.0, NOTICE_WIDTH, height);
        canvas.paragraph(notice, area, Text::BODY.color(ui::ERROR_TEXT))?;
        y += height + 28.0 + 28.0;
    }
    canvas.text(
        "區域網路中的 Mac",
        Area::new(left, y, width, 30.0),
        Text::HEADING,
    )?;
    y += 36.0;
    if rows.is_empty() {
        let area = Area::new(left, y, width, 68.0);
        canvas.text("正在尋找已經打開 Nearseat 的 Mac", area, Text::SOFT)?;
        y += 68.0;
    }
    for (index, row) in rows.iter().enumerate() {
        canvas.icon(
            icon::COMPUTER,
            Area::new(left, y, 24.0, 68.0),
            22.0,
            ui::INK,
        )?;
        let text_width = width - 38.0 - 120.0;
        let name = Area::new(left + 38.0, y + 11.0, text_width, 24.0);
        canvas.text(&row.target.name, name, Text::STRONG)?;
        let detail = Area::new(left + 38.0, y + 35.0, text_width, 22.0);
        canvas.text(&row.detail, detail, Text::SOFT)?;
        let button_width = canvas.measure(row.label, Text::STRONG)? + 44.0;
        let x = left + width - button_width;
        if row.primary {
            canvas.primary(row.label, x, y + 12.0, Action::Connect(index))?;
        } else {
            canvas.secondary(row.label, x, y + 12.0, Action::Connect(index))?;
        }
        canvas.fill(Area::new(left, y + 67.0, width, 1.0), ui::LINE);
        y += 68.0;
    }
    y += 28.0;
    canvas.text(
        "用 IP 位址連線",
        Area::new(left, y, width, 30.0),
        Text::HEADING,
    )?;
    y += 38.0;
    let field = Area::new(left, y, width - 84.0, 44.0);
    canvas.target(field, Action::FocusInput);
    canvas.outline(field, 6.0, 1.0, ui::FIELD);
    let text = Area::new(field.x + 12.0, y, field.width - 24.0, 44.0);
    let style = Text {
        size: 16.0,
        ..Text::BODY
    };
    if input.is_empty() {
        canvas.text("192.168.1.20", text, style.color(ui::SOFT))?;
    } else {
        canvas.text(input, text, style)?;
    }
    // 沒有內容時放在提示文字前面，避免重疊。
    let caret = match input {
        "" => text.x - 3.0,
        input => text.x + canvas.measure(input, style)? + 1.0,
    };
    canvas.fill(Area::new(caret, y + 12.0, 1.0, 20.0), ui::INK);
    canvas.secondary("連線", left + width - 72.0, y, Action::ConnectAddress)?;
    Ok(())
}

pub fn draw_pairing(
    canvas: &mut Canvas<Action>,
    name: &str,
    error: Option<&str>,
    input: &str,
    waiting: bool,
) -> Result<()> {
    background(canvas);
    let width = canvas.width - 128.0;
    canvas.text(
        &format!("輸入 {name} 顯示的號碼"),
        Area::new(64.0, 150.0, width, 40.0),
        Text::TITLE,
    )?;
    let (message, style) = match error {
        Some(error) => (error, Text::BODY.color(ui::ERROR_TEXT)),
        None if waiting => ("正在確認號碼", Text::BODY.color(ui::SOFT)),
        None => ("配對一次後，下次會直接連線。", Text::BODY.color(ui::SOFT)),
    };
    canvas.text(message, Area::new(64.0, 196.0, width, 24.0), style)?;
    for index in 0..PIN_LENGTH {
        let area = Area::new(64.0 + 68.0 * index as f32, 248.0, 56.0, 64.0);
        let current = index == input.len().min(PIN_LENGTH - 1) && !waiting;
        let (line, color) = if current {
            (2.0, ui::ACCENT)
        } else {
            (1.0, ui::FIELD)
        };
        canvas.outline(area, 6.0, line, color);
        if let Some(digit) = input.get(index..=index) {
            let style = Text {
                size: 28.0,
                align: Align::Center,
                ..Text::BODY
            };
            canvas.text(digit, area, style)?;
        }
    }
    let used = canvas.primary("配對", 64.0, 340.0, Action::SubmitPin)?;
    canvas.secondary("取消", 64.0 + used + 12.0, 340.0, Action::CancelPairing)?;
    Ok(())
}

pub fn draw_cover(canvas: &mut Canvas<Action>, name: &str) -> Result<()> {
    canvas.fill(Area::new(0.0, 0.0, canvas.width, canvas.height), ui::SHADE);
    let (width, height) = (400.0, 166.0);
    let (x, y) = ((canvas.width - width) / 2.0, (canvas.height - height) / 2.0);
    canvas.round(Area::new(x, y, width, height), 8.0, ui::WHITE);
    let text = width - 48.0;
    canvas.text(
        "正在重新連線",
        Area::new(x + 24.0, y + 20.0, text, 30.0),
        Text::HEADING,
    )?;
    let detail = format!("和 {name} 的連線中斷了。");
    let area = Area::new(x + 24.0, y + 54.0, text, 24.0);
    canvas.text(&detail, area, Text::BODY.color(ui::SOFT))?;
    canvas.secondary("中斷連線", x + 24.0, y + 98.0, Action::Disconnect)?;
    Ok(())
}

pub fn draw_hint(canvas: &mut Canvas<Action>) -> Result<()> {
    canvas.round(
        Area::new(0.0, 0.0, canvas.width, canvas.height),
        8.0,
        ui::INK,
    );
    let style = Text::BODY.color(ui::WHITE).align(Align::Center);
    let mut x = 16.0;
    for key in ["Ctrl", "Alt", "Enter"] {
        let area = Area::new(x, 11.0, canvas.measure(key, style)? + 16.0, 26.0);
        canvas.outline(area, 4.0, 1.0, ui::FIELD);
        canvas.text(key, area, style)?;
        x += area.width + 8.0;
    }
    let area = Area::new(x + 2.0, 0.0, canvas.width - x - 2.0, canvas.height);
    canvas.text("回到視窗", area, style.align(Align::Left))
}

pub fn draw_transfer(canvas: &mut Canvas<Action>, transfer: &Transfer) -> Result<()> {
    let Transfer { progress, started } = transfer;
    let panel = Area::new(0.0, 0.0, canvas.width, canvas.height);
    canvas.round(panel, 8.0, ui::WHITE);
    canvas.outline(panel, 8.0, 1.0, ui::BORDER);
    let width = canvas.width - 32.0;
    let done = progress.sent >= progress.total;
    let title = if done {
        "可以在 Mac 貼上了"
    } else {
        "正在傳到 Mac"
    };
    canvas.text(
        title,
        Area::new(16.0, 12.0, width - 44.0, 28.0),
        Text::STRONG,
    )?;
    if !done {
        let close = Area::new(canvas.width - 50.0, 6.0, 44.0, 40.0);
        canvas.icon_button(icon::CLOSE, close, ui::BAR, Action::CancelTransfer)?;
    }
    let name = match progress.items {
        0 | 1 => progress.name.clone(),
        items => format!("{} 等 {items} 個項目", progress.name),
    };
    canvas.text(&name, Area::new(16.0, 42.0, width, 24.0), Text::BODY)?;
    let ratio = progress.sent as f32 / progress.total.max(1) as f32;
    canvas.round(Area::new(16.0, 76.0, width, 6.0), 3.0, ui::LINE);
    canvas.round(
        Area::new(16.0, 76.0, width * ratio.min(1.0), 6.0),
        3.0,
        ui::ACCENT,
    );
    let area = Area::new(16.0, 90.0, width, 22.0);
    let total = byte_size(progress.total);
    if done {
        return canvas.text(&total, area, Text::SOFT);
    }
    let sent = format!("{}，共 {total}", byte_size(progress.sent));
    canvas.text(&sent, area, Text::SOFT)?;
    let elapsed = started.elapsed().as_secs_f32();
    // 剛開始時速度還不穩定，先不估計。
    if elapsed > 1.0 && ratio > 0.0 {
        let left = (elapsed / ratio * (1.0 - ratio)).ceil();
        let left = format!("剩餘 {left:.0} 秒");
        canvas.text(&left, area, Text::SOFT.align(Align::Right))?;
    }
    Ok(())
}
