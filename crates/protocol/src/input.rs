use anyhow::{Result, bail};
use quinn::{RecvStream, SendStream};

/// client 送給 host 的輸入，保留 Windows 的原始數值，由 host 轉換成 Mac 的事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// 鍵盤掃描碼，代表實體按鍵位置。延伸鍵（E0 開頭）加上 0x100。
    Key { scan: u16, down: bool },
    /// 在畫面中的位置，0 到 65535 對應左上角到右下角。
    Move { x: u16, y: u16 },
    /// 0 是左鍵，1 是右鍵，2 是中鍵，3 和 4 是側鍵。
    Button { button: u8, down: bool },
    /// 滾輪的原始數值，一格是 120。往前推與往右是正值。
    Scroll { x: i32, y: i32 },
    /// client 失去焦點，放開所有按住的按鍵。
    ReleaseAll,
}

impl Input {
    const SIZE: usize = 9;

    fn to_bytes(self) -> [u8; Self::SIZE] {
        let (kind, a, b) = match self {
            Self::Key { scan, down } => (0, scan.into(), down.into()),
            Self::Move { x, y } => (1, x.into(), y.into()),
            Self::Button { button, down } => (2, button.into(), down.into()),
            Self::Scroll { x, y } => (3, x, y),
            Self::ReleaseAll => (4, 0, 0),
        };
        let mut bytes = [kind; Self::SIZE];
        bytes[1..5].copy_from_slice(&i32::to_le_bytes(a));
        bytes[5..].copy_from_slice(&i32::to_le_bytes(b));
        bytes
    }

    fn from_bytes(bytes: [u8; Self::SIZE]) -> Result<Self> {
        let [kind, a @ .., b0, b1, b2, b3] = bytes;
        let a = i32::from_le_bytes(a);
        let b = i32::from_le_bytes([b0, b1, b2, b3]);
        Ok(match kind {
            0 => Self::Key {
                scan: a.try_into()?,
                down: b != 0,
            },
            1 => Self::Move {
                x: a.try_into()?,
                y: b.try_into()?,
            },
            2 => Self::Button {
                button: a.try_into()?,
                down: b != 0,
            },
            3 => Self::Scroll { x: a, y: b },
            4 => Self::ReleaseAll,
            _ => bail!("不認得的輸入類型 {kind}"),
        })
    }

    pub async fn read(stream: &mut RecvStream) -> Result<Self> {
        let mut bytes = [0; Self::SIZE];
        stream.read_exact(&mut bytes).await?;
        Self::from_bytes(bytes)
    }

    pub async fn write(self, stream: &mut SendStream) -> Result<()> {
        stream.write_all(&self.to_bytes()).await?;
        Ok(())
    }
}
