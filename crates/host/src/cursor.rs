//! 追蹤系統游標的形狀，讓 Windows 在本機繪製。

use std::{thread, time::Duration};

use nearseat_protocol::CursorHeader;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSCursor;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapInfo, CGColorSpace, CGContext, CGImageAlphaInfo,
    CGImageByteOrderInfo,
};
use tokio::sync::mpsc::{self, UnboundedReceiver};

const POLL_INTERVAL: Duration = Duration::from_millis(33);

#[derive(Clone, PartialEq)]
pub struct Cursor {
    pub header: CursorHeader,
    /// 預乘透明度的 BGRA 像素。
    pub pixels: Vec<u8>,
}

/// 形狀改變時送出新的游標。捨棄接收端時結束。
pub fn watch() -> UnboundedReceiver<Cursor> {
    let (sender, cursors) = mpsc::unbounded_channel();
    thread::spawn(move || {
        let mut last = None;
        while !sender.is_closed() {
            // macOS 沒有游標改變的公開通知，只能定期查詢。
            let current = autoreleasepool(|_| current()).unwrap_or(Cursor {
                header: CursorHeader {
                    width: 0,
                    height: 0,
                    hotspot_x: 0,
                    hotspot_y: 0,
                },
                pixels: Vec::new(),
            });
            if last.as_ref() != Some(&current) {
                let _ = sender.send(current.clone());
                last = Some(current);
            }
            thread::sleep(POLL_INTERVAL);
        }
    });
    cursors
}

fn current() -> Option<Cursor> {
    #[expect(deprecated, reason = "沒有其他公開 API 能取得別的 App 設定的游標")]
    let cursor = NSCursor::currentSystemCursor()?;
    let image = cursor.image();
    let size = image.size();
    let (width, height) = (size.width.ceil() as usize, size.height.ceil() as usize);
    if width == 0 || height == 0 {
        return None;
    }
    let mut area = CGRect {
        origin: CGPoint::default(),
        size: CGSize {
            width: width as f64,
            height: height as f64,
        },
    };
    let mut pixels = vec![0; width * height * 4];
    unsafe {
        let image = image.CGImageForProposedRect_context_hints(&mut area, None, None)?;
        let space = CGColorSpace::new_device_rgb()?;
        let format = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
        let context = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(&space),
            CGBitmapInfo(format).0,
        )?;
        CGContext::draw_image(Some(&context), area, Some(&image));
    }
    let hotspot = cursor.hotSpot();
    Some(Cursor {
        header: CursorHeader {
            width: width as u64,
            height: height as u64,
            hotspot_x: hotspot.x.max(0.0) as u64,
            hotspot_y: hotspot.y.max(0.0) as u64,
        },
        pixels,
    })
}
