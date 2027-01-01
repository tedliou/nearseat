# Nearseat

- `crates/host` 在 Mac 執行，`crates/client` 在 Windows 執行。兩端共用的傳輸格式在 `crates/protocol`。host 與 client 各自只在對應的系統編譯：`cargo test -p nearseat-host` 或 `cargo test -p nearseat`。
- main 只接受 PR，`ci` 通過後以 squash 合併。PR 標題使用 Conventional Commits，合併後依標題自動發布版本：`feat:` 升 minor，其餘升 patch。
- 只寫有價值的測試：壞掉會影響使用者，而且編譯器與 clippy 抓不到。
- CI 只跑幾秒內完成的測試。需要實機、權限、網路或長時間執行的測試標記 `#[ignore = "原因"]`，在本機用 `cargo test -p <套件> -- --ignored` 執行。
- 介面、功能種類與操作體感先和維護者確認，再設計與實作。
