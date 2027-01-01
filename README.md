# Nearseat

Nearseat 是區域網路用的遠端桌面，讓 Windows 11 以低延遲操作 Mac。

目前在實驗階段，只能觀看 Mac 的畫面，還不能操作。

## 使用

兩台電腦要在同一個區域網路。先在 Mac 啟動 host，並指定允許連線的 Windows IP 位址：

```sh
nearseat-host --allow 192.168.1.10
```

第一次執行時，在「系統設定 > 隱私權與安全性 > 螢幕錄製」允許執行它的終端機程式，再重新啟動 host。接著在 Windows 輸入 Mac 的 IP 位址：

```powershell
nearseat 192.168.1.20
```

`Ctrl + Alt + Enter` 切換全螢幕與視窗。關閉視窗時會印出各階段的延遲。

目前還沒有配對功能。連線有加密，但 host 只依 IP 位址判斷來源，client 也不會確認 Mac 的身分，所以只適合在信任的網路使用。

## 開發

需要 [rustup](https://rustup.rs/)，Windows 另外需要 Visual Studio 的 C++ 建置工具。工具鏈版本會依 `rust-toolchain.toml` 自動安裝。

| 端 | 系統 | 執行 |
| --- | --- | --- |
| host | macOS | `cargo run --release -p nearseat-host -- --allow <Windows 的 IP>` |
| client | Windows 11 | `cargo run --release -p nearseat -- <Mac 的 IP>` |

## 授權

[MIT](LICENSE)
