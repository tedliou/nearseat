use windows::Win32::{
    Graphics::Gdi::{CreateBitmap, DeleteObject},
    UI::WindowsAndMessaging::{CreateIconIndirect, HCURSOR, ICONINFO},
};

use crate::network::Cursor;

/// 把 Mac 的游標圖片轉成 Windows 游標。Mac 隱藏游標時回傳空的游標。
pub fn create(cursor: &Cursor) -> windows::core::Result<HCURSOR> {
    let header = cursor.header;
    if header.width == 0 || header.height == 0 {
        return Ok(HCURSOR::default());
    }
    let mut pixels = cursor.pixels.clone();
    let (chunks, _) = pixels.as_chunks_mut::<4>();
    for [blue, green, red, alpha] in chunks {
        // Windows 游標使用未預乘的色彩。
        for channel in [blue, green, red] {
            if *alpha != 0 {
                *channel = (u16::from(*channel) * 255 / u16::from(*alpha)).min(255) as u8;
            }
        }
    }
    let (width, height) = (header.width as i32, header.height as i32);
    unsafe {
        let color = CreateBitmap(width, height, 1, 32, Some(pixels.as_ptr().cast()));
        let mask = CreateBitmap(width, height, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: false.into(),
            xHotspot: header.hotspot_x.min(header.width - 1) as u32,
            yHotspot: header.hotspot_y.min(header.height - 1) as u32,
            hbmMask: mask,
            hbmColor: color,
        });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        Ok(HCURSOR(icon?.0))
    }
}
