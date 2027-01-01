# Nearseat

Nearseat 是區域網路用的遠端桌面，讓 Windows 11 以低延遲操作 Mac。

目前在實驗階段，可以觀看並操作 Mac，也能雙向複製貼上。聲音與自動探索還沒完成。

## 使用

兩台電腦要在同一個區域網路。先在 Mac 啟動 host：

```sh
nearseat-host
```

第一次執行時，在「系統設定 > 隱私權與安全性」的「螢幕錄製」與「輔助使用」允許執行它的終端機程式，再重新啟動 host。接著在 Windows 輸入 Mac 的 IP 位址：

```powershell
nearseat 192.168.1.20
```

第一次連線時，Mac 會顯示 6 位數號碼，在 Windows 輸入後完成配對，之後會直接連線。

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

### 剪貼簿

文字、圖片、檔案與資料夾都可以雙向複製貼上。

- Mac 到 Windows：複製後就能在 Windows 貼上。檔案在貼上時才下載，由檔案總管顯示進度。
- Windows 到 Mac：切換到 Nearseat 視窗時才會送出。檔案要先傳完才能在 Mac 貼上，進度顯示在標題列。
- 文字與圖片的上限是 64 MB，檔案沒有上限。符號連結與執行權限不會保留。
- 密碼管理程式標記為機密的內容不會同步。
- 連線結束後，還沒貼上的 Mac 檔案會從 Windows 剪貼簿移除。

macOS 可能會詢問是否允許讀取剪貼簿，要選擇允許。

關閉視窗時會印出各階段的延遲。

## 開發

需要 [rustup](https://rustup.rs/)，Windows 另外需要 Visual Studio 的 C++ 建置工具。工具鏈版本會依 `rust-toolchain.toml` 自動安裝。

| 端 | 系統 | 執行 |
| --- | --- | --- |
| host | macOS | `cargo run --release -p nearseat-host` |
| client | Windows 11 | `cargo run --release -p nearseat -- <Mac 的 IP>` |

## 授權

[MIT](LICENSE)
