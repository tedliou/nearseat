//! 操作這台 Mac 需要的系統權限。

use std::{
    io::{ErrorKind, Write},
    net::{Ipv4Addr, UdpSocket},
    process::Command,
};

use anyhow::{Context, Result};
use objc2_app_kit::NSWorkspace;
use objc2_core_graphics::{
    CGPreflightPostEventAccess, CGPreflightScreenCaptureAccess, CGRequestPostEventAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_foundation::{NSBundle, NSString, NSURL};

/// 讓程式只印出權限狀態就結束的參數。
pub const CHECK_ARGUMENT: &str = "--check-permissions";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    ScreenRecording,
    Accessibility,
    LocalNetwork,
}

/// 每項權限是否已經允許，順序和 [`Permission::ALL`] 相同。
pub type Granted = [bool; 3];

impl Permission {
    pub const ALL: [Self; 3] = [
        Self::ScreenRecording,
        Self::Accessibility,
        Self::LocalNetwork,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::ScreenRecording => "螢幕錄製",
            Self::Accessibility => "輔助使用",
            Self::LocalNetwork => "區域網路",
        }
    }

    pub fn purpose(self) -> &'static str {
        match self {
            Self::ScreenRecording => "把畫面和聲音傳到 Windows",
            Self::Accessibility => "接收 Windows 的鍵盤和滑鼠",
            Self::LocalNetwork => "和同一個網路中的 Windows 連線",
        }
    }

    /// 這個程序啟動時的狀態。使用者之後更改時，執行中的程序不一定會更新。
    fn is_granted(self) -> bool {
        match self {
            Self::ScreenRecording => CGPreflightScreenCaptureAccess(),
            Self::Accessibility => CGPreflightPostEventAccess(),
            Self::LocalNetwork => can_reach_local_network(),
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
            // 查詢狀態時已經送出封包，系統會把程式加入清單。
            Self::LocalNetwork => "Privacy_LocalNetwork",
        };
        let url = format!("x-apple.systempreferences:com.apple.preference.security?{page}");
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }
}

pub fn granted() -> Granted {
    Permission::ALL.map(Permission::is_granted)
}

/// 由新的程序查詢目前的狀態，才能反映使用者剛才的更改。
pub fn latest() -> Result<Granted> {
    let output = Command::new(std::env::current_exe()?)
        .arg(CHECK_ARGUMENT)
        .output()
        .context("無法查詢權限")?;
    let states = output.stdout;
    Ok(std::array::from_fn(|index| {
        states.get(index) == Some(&b'1')
    }))
}

/// 以 [`CHECK_ARGUMENT`] 啟動時執行。
pub fn print() -> Result<()> {
    let states = granted().map(|granted| if granted { b'1' } else { b'0' });
    Ok(std::io::stdout().write_all(&states)?)
}

/// 重新打開 Nearseat，讓剛允許的權限生效。呼叫後要立刻結束目前的程式。
pub fn reopen() -> Result<()> {
    let bundle = NSBundle::mainBundle().bundlePath().to_string();
    // 等目前的程式結束並釋放連接埠後再打開。
    Command::new("/bin/sh")
        .args(["-c", "sleep 1; /usr/bin/open \"$0\"", &bundle])
        .spawn()
        .context("無法重新打開 Nearseat")?;
    Ok(())
}

/// macOS 沒有查詢「區域網路」權限的 API。沒有權限時，送往區域網路的封包會立刻失敗。
fn can_reach_local_network() -> bool {
    // mDNS 的多點傳送位址，加上用來丟棄資料的連接埠。
    let target = (Ipv4Addr::new(224, 0, 0, 251), 9);
    let sent =
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| socket.send_to(&[0], target));
    !matches!(sent, Err(error) if error.kind() == ErrorKind::HostUnreachable)
}
