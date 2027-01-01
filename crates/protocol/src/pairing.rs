//! 以 Mac 顯示的 6 位數 PIN 配對。
//!
//! 使用 SPAKE2：雙方各自用 PIN 算出共同金鑰，網路上看不到可以離線猜測的資料，每次連線只能猜一次。
//! 雙方的憑證指紋也納入計算，中間人的憑證不同，就算知道協定內容也無法通過。

use anyhow::{Result, bail};
use quinn::{RecvStream, SendStream};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use spake2::{Ed25519Group, Identity as Name, Password, Spake2};

use crate::identity::Fingerprint;

/// PIN 不正確時關閉連線的原因。client 收到後可以重新輸入。
pub const WRONG_PIN: &str = "號碼不正確。";

const MESSAGE_SIZE: usize = 33;
const PROOF_SIZE: usize = 32;
const HOST: &[u8] = b"nearseat host";
const CLIENT: &[u8] = b"nearseat client";

/// 雙方的憑證指紋。
#[derive(Clone, Copy)]
pub struct Peers {
    pub host: Fingerprint,
    pub client: Fingerprint,
}

/// 產生均勻分布的 6 位數 PIN。
pub fn random_pin() -> Result<String> {
    const COUNT: u32 = 1_000_000;
    loop {
        let mut bytes = [0; 4];
        if SystemRandom::new().fill(&mut bytes).is_err() {
            bail!("系統無法產生隨機數");
        }
        let value = u32::from_le_bytes(bytes);
        // 捨棄尾端不足一輪的數值，避免部分 PIN 出現機率較高。
        if value < u32::MAX / COUNT * COUNT {
            return Ok(format!("{:06}", value % COUNT));
        }
    }
}

/// 在 host 端執行。PIN 不正確時回傳 `false`。
pub async fn accept(
    send: &mut SendStream,
    recv: &mut RecvStream,
    pin: &str,
    peers: Peers,
) -> Result<bool> {
    let (state, message) = Spake2::<Ed25519Group>::start_b(
        &Password::new(pin),
        &Name::new(peers.client.as_bytes()),
        &Name::new(peers.host.as_bytes()),
    );
    send.write_all(&message).await?;
    let mut message = [0; MESSAGE_SIZE];
    let mut proof = [0; PROOF_SIZE];
    recv.read_exact(&mut message).await?;
    recv.read_exact(&mut proof).await?;
    let Some(key) = finish(state, &message) else {
        return Ok(false);
    };
    if hmac::verify(&key, CLIENT, &proof).is_err() {
        return Ok(false);
    }
    send.write_all(hmac::sign(&key, HOST).as_ref()).await?;
    Ok(true)
}

/// 在 client 端執行。PIN 不正確時 host 會關閉連線，或回傳 `false`。
pub async fn request(
    send: &mut SendStream,
    recv: &mut RecvStream,
    pin: &str,
    peers: Peers,
) -> Result<bool> {
    let (state, message) = Spake2::<Ed25519Group>::start_a(
        &Password::new(pin),
        &Name::new(peers.client.as_bytes()),
        &Name::new(peers.host.as_bytes()),
    );
    let mut theirs = [0; MESSAGE_SIZE];
    recv.read_exact(&mut theirs).await?;
    let Some(key) = finish(state, &theirs) else {
        return Ok(false);
    };
    send.write_all(&message).await?;
    send.write_all(hmac::sign(&key, CLIENT).as_ref()).await?;
    let mut proof = [0; PROOF_SIZE];
    recv.read_exact(&mut proof).await?;
    Ok(hmac::verify(&key, HOST, &proof).is_ok())
}

fn finish(state: Spake2<Ed25519Group>, message: &[u8]) -> Option<hmac::Key> {
    let shared = state.finish(message).ok()?;
    Some(hmac::Key::new(hmac::HMAC_SHA256, &shared))
}
