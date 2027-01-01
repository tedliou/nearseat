#[cfg(not(target_os = "macos"))]
compile_error!("nearseat-host 只能在 macOS 編譯");

mod advertise;
mod annexb;
mod app;
mod audio;
mod capture;
mod clipboard;
mod cursor;
mod encoder;
mod injector;
mod keyboard;
mod permissions;
mod power;
mod server;
mod views;

use anyhow::{Context, Result, bail};

/// 正式版本由發布流程在編譯時帶入，本機編譯顯示 dev。
const VERSION: &str = match option_env!("NEARSEAT_VERSION") {
    Some(version) => version,
    None => "dev",
};

const USAGE: &str = "\
用法：nearseat-host [--bitrate <Mbps>]

  --bitrate <Mbps>  影像位元率，預設 80
  --version         顯示版本";

fn main() -> Result<()> {
    let mut megabits = 80;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} 需要一個值"));
        match arg.as_str() {
            "--bitrate" => megabits = value()?.parse::<u32>().context("位元率要是整數")?,
            "--version" => {
                println!("nearseat-host {VERSION}");
                return Ok(());
            }
            permissions::CHECK_ARGUMENT => return permissions::print(),
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => bail!("不認得的參數：{arg}\n\n{USAGE}"),
        }
    }
    if !(1..=300).contains(&megabits) {
        bail!("位元率要在 1 到 300 Mbps 之間");
    }
    app::run(megabits * 1_000_000)
}
