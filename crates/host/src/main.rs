/// 正式版本由發布流程在編譯時帶入，本機編譯顯示 dev。
const VERSION: &str = match option_env!("NEARSEAT_VERSION") {
    Some(version) => version,
    None => "dev",
};

fn main() {
    println!("nearseat-host {VERSION}");
}
