//! 連線後在控制 stream 交換的第一組訊息。

use anyhow::{Result, ensure};
use quinn::{RecvStream, SendStream};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const MAX_MESSAGE_BYTES: usize = 1024;
const MAX_NAME_CHARS: usize = 64;

/// client 送出的問候。
#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    /// 電腦名稱，只用來顯示。
    pub name: String,
    /// 是否已經和這台 Mac 配對。
    pub knows_host: bool,
}

/// host 的回覆。
#[derive(Debug, Serialize, Deserialize)]
pub struct Welcome {
    pub name: String,
    /// 雙方都認得彼此。`false` 時接著進行配對。
    pub paired: bool,
}

pub async fn write(stream: &mut SendStream, message: &impl Serialize) -> Result<()> {
    let data = postcard::to_stdvec(message)?;
    ensure!(data.len() <= MAX_MESSAGE_BYTES, "訊息太長");
    stream.write_all(&(data.len() as u16).to_le_bytes()).await?;
    stream.write_all(&data).await?;
    Ok(())
}

pub async fn read<T: DeserializeOwned>(stream: &mut RecvStream) -> Result<T> {
    let mut length = [0; 2];
    stream.read_exact(&mut length).await?;
    let length = u16::from_le_bytes(length) as usize;
    ensure!(length <= MAX_MESSAGE_BYTES, "訊息太長");
    let mut data = vec![0; length];
    stream.read_exact(&mut data).await?;
    Ok(postcard::from_bytes(&data)?)
}

/// 對方提供的名稱會顯示在畫面上，去掉控制字元並限制長度。
pub fn display_name(name: &str) -> String {
    let visible = name.chars().filter(|character| !character.is_control());
    let name: String = visible.take(MAX_NAME_CHARS).collect();
    match name.trim() {
        "" => "未命名的電腦".into(),
        name => name.into(),
    }
}
