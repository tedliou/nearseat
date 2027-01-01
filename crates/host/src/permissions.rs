//! 操作這台 Mac 需要的系統權限。

use objc2_app_kit::NSWorkspace;
use objc2_core_graphics::{
    CGPreflightPostEventAccess, CGPreflightScreenCaptureAccess, CGRequestPostEventAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_foundation::{NSString, NSURL};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    ScreenRecording,
    Accessibility,
}

impl Permission {
    pub const ALL: [Self; 2] = [Self::ScreenRecording, Self::Accessibility];

    pub fn title(self) -> &'static str {
        match self {
            Self::ScreenRecording => "螢幕錄製",
            Self::Accessibility => "輔助使用",
        }
    }

    pub fn purpose(self) -> &'static str {
        match self {
            Self::ScreenRecording => "把畫面和聲音傳到 Windows",
            Self::Accessibility => "接收 Windows 的鍵盤和滑鼠",
        }
    }

    pub fn is_granted(self) -> bool {
        match self {
            Self::ScreenRecording => CGPreflightScreenCaptureAccess(),
            Self::Accessibility => CGPreflightPostEventAccess(),
        }
    }

    /// 讓 Nearseat 出現在系統設定的清單，並打開對應的頁面。
    pub fn request(self) {
        let page = match self {
            Self::ScreenRecording => {
                CGRequestScreenCaptureAccess();
                "Privacy_ScreenCapture"
            }
            Self::Accessibility => {
                CGRequestPostEventAccess();
                "Privacy_Accessibility"
            }
        };
        let url = format!("x-apple.systempreferences:com.apple.preference.security?{page}");
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }
}
