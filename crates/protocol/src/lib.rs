//! host 與 client 共用的身分、配對與傳輸格式。
//!
//! 一條 QUIC 連線包含這些 stream：
//! - 控制：client 開啟的第一條雙向 stream。先交換 [`handshake`]，需要時進行 [`pairing`]，之後 client 送
//!   [`Ping`]，host 回 [`Pong`]，用來換算兩台電腦的時鐘。
//! - 單向 stream：開頭一個位元組是 [`Channel`]，說明後面的內容。
//! - 其他雙向 stream：向對方要求 [`clipboard`] 裡的檔案內容。

pub mod clipboard;
pub mod handshake;
pub mod identity;
mod input;
pub mod pairing;
pub mod tls;

pub use input::Input;

use std::{sync::LazyLock, time::Instant};

use anyhow::{Result, bail};
use quinn::{Connection, RecvStream, SendStream};

pub const PORT: u16 = 47800;
pub const ALPN: &[u8] = b"nearseat/4";
/// 聲音固定是 48 kHz、16 位元的雙聲道，不壓縮。約 1.5 Mbps，區域網路不需要以延遲換取頻寬。
pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;
/// 同一時間點左右聲道的取樣。
pub type AudioFrame = [i16; AUDIO_CHANNELS as usize];

/// 在區域網路公告的 DNS-SD 服務類型。
pub const SERVICE_TYPE: &str = "_nearseat._udp";
/// 服務的 TXT 紀錄裡，[`identity::Fingerprint::short_id`] 的鍵。
pub const SERVICE_ID_KEY: &str = "id";

/// 單向 stream 的內容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Channel {
    /// client 送出的連續 [`Input`]。
    Input,
    /// host 送出的游標。形狀改變時送出 [`CursorHeader`] 與預乘透明度的 BGRA 像素。
    Cursor,
    /// host 送出的一張畫面，內容是 [`FrameHeader`] 加上 H.264 Annex B 資料。
    /// QUIC 保證 stream 依開啟順序交給接收端，所以不需要另外排序。
    Frame,
    /// 一份新的 [`clipboard::Content`]，雙方都會送出。
    Clipboard,
    /// host 送出的連續 [`AudioFrame`]，小端序。沒有聲音時不送出資料。
    Audio,
}

impl Channel {
    pub async fn open(self, connection: &Connection) -> Result<SendStream> {
        let mut stream = connection.open_uni().await?;
        stream.write_all(&[self as u8]).await?;
        Ok(stream)
    }

    pub async fn accept(connection: &Connection) -> Result<(Self, RecvStream)> {
        let mut stream = connection.accept_uni().await?;
        let mut kind = [0];
        stream.read_exact(&mut kind).await?;
        let channel = match kind[0] {
            0 => Self::Input,
            1 => Self::Cursor,
            2 => Self::Frame,
            3 => Self::Clipboard,
            4 => Self::Audio,
            other => bail!("不認得的 stream 類型 {other}"),
        };
        Ok((channel, stream))
    }
}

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
