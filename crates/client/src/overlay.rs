//! 疊在 Mac 畫面上的小視窗。獨立的視窗由系統合成，不會增加影像的延遲。

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

use crate::ui::{Area, Canvas, Toolkit};

/// 使用者點按疊加視窗時送給擁有它的視窗。`wparam` 是疊加視窗，`lparam` 是座標。
pub const WM_OVERLAY_CLICK: u32 = WM_APP + 1;

/// 位置與大小，單位是螢幕像素。
#[derive(Clone, Copy, PartialEq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub struct Overlay<A> {
    pub window: HWND,
    targets: Vec<(Area, A)>,
    scale: f32,
}

impl<A: Clone> Overlay<A> {
    pub fn new(owner: HWND) -> Result<Self> {
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hInstance: GetModuleHandleW(None)?.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: w!("NearseatOverlay"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let window = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.lpszClassName,
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                Some(class.hInstance),
                None,
            )?;
            Ok(Self {
                window,
                targets: Vec::new(),
                scale: 1.0,
            })
        }
    }

    pub fn hide(&self) {
        let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
    }

    /// 重新繪製並顯示在指定的位置。
    pub fn show(
        &mut self,
        toolkit: &Toolkit,
        placement: Placement,
        scale: f32,
        draw: impl FnOnce(&mut Canvas<A>) -> Result<()>,
    ) -> Result<()> {
        let Placement {
            x,
            y,
            width,
            height,
        } = placement;
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    // 負值表示由上往下排列。
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = std::ptr::null_mut();
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0)?;
            let previous = SelectObject(dc, bitmap.into());
            let painted = toolkit.paint(dc, (width, height), scale, None, None, draw);
            let result = UpdateLayeredWindow(
                self.window,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE {
                    cx: width,
                    cy: height,
                }),
                Some(dc),
                Some(&POINT::default()),
                Default::default(),
                Some(&BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                    ..Default::default()
                }),
                ULW_ALPHA,
            );
            SelectObject(dc, previous);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            self.targets = painted?;
            result?;
            self.scale = scale;
            let _ = ShowWindow(self.window, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }

    /// 找出點按位置的動作。
    pub fn action_at(&self, lparam: LPARAM) -> Option<A> {
        let x = f32::from(lparam.0 as i16) / self.scale;
        let y = f32::from((lparam.0 >> 16) as i16) / self.scale;
        let hit = self.targets.iter().find(|(area, _)| area.contains((x, y)));
        hit.map(|(_, action)| action.clone())
    }
}

extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // 點按時主視窗要維持在使用中，鍵盤才會繼續送到 Mac。
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            unsafe {
                if let Ok(owner) = GetWindow(window, GW_OWNER) {
                    let source = WPARAM(window.0 as usize);
                    let _ = PostMessageW(Some(owner), WM_OVERLAY_CLICK, source, lparam);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
