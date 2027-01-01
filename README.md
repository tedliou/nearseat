# Nearseat

Nearseat 是區域網路用的遠端桌面，讓 Windows 11 以低延遲操作 Mac。

目前在實驗階段，還不能用來連線。

## 開發

需要 [rustup](https://rustup.rs/)，工具鏈版本會依 `rust-toolchain.toml` 自動安裝。

| 端 | 系統 | 執行 |
| --- | --- | --- |
| host | macOS | `cargo run -p nearseat-host` |
| client | Windows 11 | `cargo run -p nearseat` |

## 授權

[MIT](LICENSE)
