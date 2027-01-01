# Nearseat

Nearseat 是區域網路用的遠端桌面，讓 Windows 11 以低延遲操作 Mac。

目前在實驗階段，可以觀看並操作 Mac、聽到 Mac 的聲音，也能雙向複製貼上。

## 使用

兩台電腦要在同一個區域網路，並從 [Releases](https://github.com/tedliou/nearseat/releases) 下載相同的版本。

1. 在 Mac 解壓縮 `nearseat-macos-arm64.tar.gz`，把 Nearseat 移到「應用程式」並打開。第一次打開時，依畫面允許「螢幕錄製」與「輔助使用」。之後 Nearseat 會留在選單列。
2. 在 Windows 解壓縮 `nearseat-windows-x64.zip` 並執行 `nearseat.exe`，從清單選擇 Mac。
3. 第一次連線時，在 Windows 輸入 Mac 顯示的 6 位數號碼。之後打開程式就會直接連線。

Mac 接著電源而且「允許連線」打開時，不會自動睡眠，螢幕仍會照常關閉，連線時再喚醒。使用電池時維持原本的睡眠設定。手動選擇睡眠仍然有效。沒有接外接螢幕時，闔上 MacBook 也會睡眠。

清單裡找不到 Mac 時，可以輸入 IP 位址連線。這也適用於 Tailscale 這類不會轉送區域網路公告的網路。

Mac 版還沒有經過 Apple 公證，從瀏覽器下載後第一次打開會被系統擋下，要在「系統設定 > 隱私權與安全性」選擇「強制打開」。每次更新後也要重新允許權限。

### 按鍵

視窗在前景時，所有按鍵都會送到 Mac，包含 Windows 鍵。

| Windows 鍵盤 | Mac |
| --- | --- |
| Ctrl | Command |
| Windows 鍵 | Control |
| Alt | Option |
| Alt + Tab | 切換 App |
| Caps Lock、Win + Space | 切換輸入法（Mac 的 Control + Space 快速鍵要保持啟用） |
| Ctrl + Alt + Enter | 切換全螢幕與視窗，不會送到 Mac |

### 聲音

Mac 的聲音會在 Windows 目前的預設裝置播放，更換裝置時會跟著切換。標題列的喇叭按鈕可以關閉聲音。Mac 本身的喇叭不會因此靜音。

### 剪貼簿

文字、圖片、檔案與資料夾都可以雙向複製貼上。

- Mac 到 Windows：複製後就能在 Windows 貼上。檔案在貼上時才下載，由檔案總管顯示進度。
- Windows 到 Mac：切換到 Nearseat 視窗時才會送出。檔案要先傳完才能在 Mac 貼上，進度顯示在右下角，也可以取消。
- 文字與圖片的上限是 64 MB，檔案沒有上限。符號連結與執行權限不會保留。
- 密碼管理程式標記為機密的內容不會同步。
- 連線結束後，還沒貼上的 Mac 檔案會從 Windows 剪貼簿移除。

macOS 可能會詢問是否允許讀取剪貼簿，要選擇允許。

## 開發

需要 [rustup](https://rustup.rs/)，Windows 另外需要 Visual Studio 的 C++ 建置工具。工具鏈版本會依 `rust-toolchain.toml` 自動安裝。

| 端 | 系統 | 執行 |
| --- | --- | --- |
| host | macOS | `cargo build --release -p nearseat-host && scripts/bundle-macos.sh target/release/nearseat-host target && open target/Nearseat.app` |
| client | Windows 11 | `cargo run --release -p nearseat` |

macOS 依簽署身分記住權限。設定 `SIGN_IDENTITY` 為鑰匙圈裡的簽署憑證名稱，重新編譯後就不必再次允許。

`nearseat <IP> --seconds 20` 會在連線 20 秒後結束，並印出各階段的延遲。

## 授權

[MIT](LICENSE)
