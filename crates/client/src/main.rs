// 從檔案總管開啟時不顯示主控台視窗。
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
compile_error!("nearseat 只能在 Windows 編譯");

mod app;
mod audio;
mod clipboard;
mod cursor;
mod decoder;
mod discovery;
mod format;
mod image;
mod keyboard;
mod network;
mod overlay;
mod renderer;
mod screens;
mod stats;
mod ui;
mod video;
mod virtual_files;

use std::{net::IpAddr, time::Duration};

use anyhow::{Context, Result, bail};
use windows::{
    Win32::{
        System::Console::{ATTACH_PARENT_PROCESS, AttachConsole},
        UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW},
    },
    core::{HSTRING, w},
};

/// 正式版本由發布流程在編譯時帶入，本機編譯顯示 dev。
const VERSION: &str = match option_env!("NEARSEAT_VERSION") {
    Some(version) => version,
    None => "dev",
};

const USAGE: &str = "\
用法：nearseat [<IP>] [--seconds <秒數>]

  <IP>              直接連線到這個位址。省略時連線到上次的 Mac
  --seconds <秒數>  連線指定時間後結束，並印出延遲統計
  --version         顯示版本";

fn main() {
    // 從終端機執行時才有主控台可以輸出。
    let console = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok();
    if let Err(error) = run() {
        let message = format!("{error:#}");
        eprintln!("{message}");
        if !console {
            unsafe { MessageBoxW(None, &HSTRING::from(message), w!("Nearseat"), MB_ICONERROR) };
        }
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut host = None;
    let mut limit = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--seconds" => {
                let value = args.next().context("--seconds 需要一個值")?;
                let seconds = value.parse().context("秒數要是整數")?;
                limit = Some(Duration::from_secs(seconds));
            }
            "--version" => {
                println!("nearseat {VERSION}");
                return Ok(());
            }
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ if host.is_none() && !arg.starts_with('-') => {
                host = Some(arg.parse::<IpAddr>().context("IP 位址格式不正確")?);
            }
            _ => bail!("不認得的參數：{arg}\n\n{USAGE}"),
        }
    }
    app::run(host, limit)
}
