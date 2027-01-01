#[cfg(not(windows))]
compile_error!("nearseat 只能在 Windows 編譯");

mod clipboard;
mod cursor;
mod decoder;
mod image;
mod keyboard;
mod network;
mod renderer;
mod stats;
mod virtual_files;
mod window;

use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use nearseat_protocol::PORT;
use tokio::runtime::Runtime;

/// 正式版本由發布流程在編譯時帶入，本機編譯顯示 dev。
const VERSION: &str = match option_env!("NEARSEAT_VERSION") {
    Some(version) => version,
    None => "dev",
};

const USAGE: &str = "\
用法：nearseat <IP> [--seconds <秒數>]

  <IP>              Mac 的 IP 位址
  --seconds <秒數>  執行指定時間後結束，並印出延遲統計
  --version         顯示版本

第一次連線時要輸入 Mac 顯示的號碼。視窗在前景時，所有按鍵都會送到 Mac。
Ctrl + Alt + Enter 切換全螢幕與視窗。關閉視窗時也會印出延遲統計。";

fn main() -> Result<()> {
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
    let host = host.with_context(|| format!("缺少 Mac 的 IP 位址\n\n{USAGE}"))?;
    let runtime = Runtime::new()?;
    let link = runtime.block_on(network::Link::open(SocketAddr::new(host, PORT)))?;
    window::run(&runtime, link, limit)
}
