#[cfg(not(target_os = "macos"))]
compile_error!("nearseat-host 只能在 macOS 編譯");

mod annexb;
mod capture;
mod encoder;
mod server;

use std::net::IpAddr;

use anyhow::{Context, Result, bail};

/// 正式版本由發布流程在編譯時帶入，本機編譯顯示 dev。
const VERSION: &str = match option_env!("NEARSEAT_VERSION") {
    Some(version) => version,
    None => "dev",
};

const USAGE: &str = "\
用法：nearseat-host --allow <IP> [--bitrate <Mbps>]

  --allow <IP>      允許連線的 Windows IP 位址，其他來源一律拒絕
  --bitrate <Mbps>  影像位元率，預設 80
  --version         顯示版本";

fn main() -> Result<()> {
    let mut allow = None;
    let mut megabits = 80;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} 需要一個值"));
        match arg.as_str() {
            "--allow" => allow = Some(value()?.parse::<IpAddr>().context("IP 位址格式不正確")?),
            "--bitrate" => megabits = value()?.parse::<u32>().context("位元率要是整數")?,
            "--version" => {
                println!("nearseat-host {VERSION}");
                return Ok(());
            }
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => bail!("不認得的參數：{arg}\n\n{USAGE}"),
        }
    }
    let allow = allow.with_context(|| format!("缺少 --allow\n\n{USAGE}"))?;
    if !(1..=300).contains(&megabits) {
        bail!("位元率要在 1 到 300 Mbps 之間");
    }
    server::run(allow, megabits * 1_000_000)
}
