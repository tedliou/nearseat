//! host 與 client 共用的身分、配對與傳輸格式。
//!
//! 一條 QUIC 連線包含四種 stream：
//! - 控制：client 開啟的雙向 stream。先確認身分，需要時進行 [`pairing`]，之後 client 送
//!   [`Ping`]，host 回 [`Pong`]，用來換算兩台電腦的時鐘。
//! - 輸入：client 開啟的單向 stream，內容是連續的 [`Input`]。
//! - 游標：host 第一條開啟的單向 stream。形狀改變時送出 [`CursorHeader`] 與預乘透明度的 BGRA 像素。
//! - 影像：host 為每張畫面開一條單向 stream，內容是 [`FrameHeader`] 加上 H.264 Annex B 資料。
//!   QUIC 保證 stream 依開啟順序交給接收端，所以不需要另外排序。

pub mod identity;
mod input;
pub mod pairing;
pub mod tls;

pub use input::Input;

use std::{sync::LazyLock, time::Instant};

use anyhow::Result;
use quinn::{RecvStream, SendStream};

pub const PORT: u16 = 47800;
pub const ALPN: &[u8] = b"nearseat/1";
/// 單張畫面的上限，避免異常的對端耗盡記憶體。
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// 本機單調時鐘，單位是奈秒。兩台電腦的起點不同，要用 [`Pong`] 換算後才能比較。
pub fn now_ns() -> u64 {
    START.elapsed().as_nanos() as u64
}

/// 定長的小端序訊息，每個欄位都是 u64。
macro_rules! message {
    ($(#[$meta:meta])* $name:ident { $($(#[$field_meta:meta])* $field:ident),+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct $name { $($(#[$field_meta])* pub $field: u64),+ }

        impl $name {
            pub const SIZE: usize = [$(stringify!($field)),+].len() * 8;

            pub fn to_bytes(self) -> [u8; Self::SIZE] {
                let mut bytes = [0; Self::SIZE];
                let fields = [$(self.$field),+];
                for (chunk, field) in bytes.chunks_exact_mut(8).zip(fields) {
                    chunk.copy_from_slice(&field.to_le_bytes());
                }
                bytes
            }

            pub fn from_bytes(bytes: [u8; Self::SIZE]) -> Self {
                let mut fields = bytes
                    .chunks_exact(8)
                    .map(|chunk| u64::from_le_bytes(chunk.try_into().unwrap()));
                Self { $($field: fields.next().unwrap()),+ }
            }

            pub async fn read(stream: &mut RecvStream) -> Result<Self> {
                let mut bytes = [0; Self::SIZE];
                stream.read_exact(&mut bytes).await?;
                Ok(Self::from_bytes(bytes))
            }

            pub async fn write(self, stream: &mut SendStream) -> Result<()> {
                stream.write_all(&self.to_bytes()).await?;
                Ok(())
            }
        }
    };
}

message!(Ping { client_ns });
message!(Pong { client_ns, host_ns });
message!(FrameHeader {
    /// host 收到擷取畫面的時間。
    captured_ns,
    /// host 完成編碼的時間。
    encoded_ns
});
message!(CursorHeader {
    /// 寬或高是 0 表示隱藏游標。
    width,
    height,
    hotspot_x,
    hotspot_y
});

/// 游標圖片單邊的像素上限。
pub const MAX_CURSOR_SIZE: u64 = 512;
