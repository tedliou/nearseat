use std::{
    fmt,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, mpsc::Sender},
    time::Duration,
};

use anyhow::{Context, Error, Result, bail, ensure};
use nearseat_protocol::{
    AudioFrame, Channel, CursorHeader, FrameHeader, Input, MAX_CURSOR_SIZE, MAX_FRAME_BYTES, Ping,
    Pong,
    clipboard::{Content, Outbox, Progress},
    handshake::{self, Hello, Welcome, display_name},
    identity::{Fingerprint, Identity, Peer},
    now_ns,
    pairing::{self, Peers},
    tls,
};
use quinn::{Connection, ConnectionError, Endpoint, RecvStream, SendStream, TransportErrorCode};
use tokio::{
    sync::{mpsc::UnboundedReceiver, oneshot},
    task, time,
};

use crate::{audio::Audio, clipboard::Clipboard, video::Event};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const PING_INTERVAL: Duration = Duration::from_millis(200);
/// TLS 的 `no_application_protocol`，兩端的協定版本不同時出現。
const WRONG_PROTOCOL: u8 = 120;

pub struct Frame {
    pub header: FrameHeader,
    pub received_ns: u64,
    pub data: Vec<u8>,
}

pub struct Cursor {
    pub header: CursorHeader,
    /// 預乘透明度的 BGRA 像素。
    pub pixels: Vec<u8>,
}

/// Mac 主動結束連線，內容是可以直接顯示的原因。重新連線也不會成功。
#[derive(Debug)]
pub struct Rejected(pub String);

impl fmt::Display for Rejected {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Rejected {}

pub fn endpoint(identity: &Identity) -> Result<Endpoint> {
    let mut endpoint = Endpoint::client((Ipv4Addr::UNSPECIFIED, 0).into())?;
    endpoint.set_default_client_config(tls::client_config(identity)?);
    Ok(endpoint)
}

/// 已確認身分的連線，捨棄時關閉。
pub struct Link {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
    /// Mac 的名稱。
    pub name: String,
}

impl Drop for Link {
    fn drop(&mut self) {
        // Mac 收到後會立刻停止擷取，不必等逾時。
        self.connection.close(0u8.into(), b"");
    }
}

/// 一條連線使用的本機資源。
pub struct Local {
    pub video: Sender<Event>,
    pub inputs: UnboundedReceiver<Input>,
    pub copies: UnboundedReceiver<Content>,
    pub clipboard: Clipboard,
    pub audio: Audio,
    pub outbox: Arc<Outbox>,
}

impl Link {
    /// 連線到 Mac。還沒配對時以 `ask_pin` 要求使用者輸入 Mac 顯示的號碼。
    pub async fn open(
        endpoint: &Endpoint,
        identity: &Identity,
        address: SocketAddr,
        ask_pin: impl FnOnce(&str) -> oneshot::Receiver<String>,
    ) -> Result<Self> {
        let connecting = endpoint.connect(address, "nearseat")?;
        let connection = time::timeout(CONNECT_TIMEOUT, connecting)
            .await
            .context("對方沒有回應")?
            .map_err(explain_failure)?;
        let (send, recv) = connection.open_bi().await?;
        let mut link = Self {
            connection,
            send,
            recv,
            name: String::new(),
        };
        match link.authorize(identity, ask_pin).await {
            Ok(fingerprint) => {
                let peer = Peer::connected(fingerprint, link.name.clone(), Some(address.ip()));
                identity.remember(peer)?;
                Ok(link)
            }
            Err(error) => Err(link.explain(error).await),
        }
    }

    async fn authorize(
        &mut self,
        identity: &Identity,
        ask_pin: impl FnOnce(&str) -> oneshot::Receiver<String>,
    ) -> Result<Fingerprint> {
        let host = Fingerprint::of_peer(&self.connection)?;
        let known = identity.is_paired(host);
        let hello = Hello {
            name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into()),
            knows_host: known,
        };
        handshake::write(&mut self.send, &hello).await?;
        let welcome: Welcome = handshake::read(&mut self.recv).await?;
        self.name = display_name(&welcome.name);
        if welcome.paired {
            // 沒有配對過的 Mac 不能自行宣稱已經配對。
            ensure!(known, "對方不是已配對的 Mac");
            return Ok(host);
        }
        let pin = tokio::select! {
            pin = ask_pin(&self.name) => pin.context("已取消配對")?,
            error = self.connection.closed() => return Err(error.into()),
        };
        let peers = Peers {
            host,
            client: identity.fingerprint(),
        };
        if !pairing::request(&mut self.send, &mut self.recv, &pin, peers).await? {
            bail!(Rejected(pairing::WRONG_PIN.into()));
        }
        Ok(host)
    }

    /// host 關閉連線時會附上原因，比讀寫失敗的訊息更有幫助。
    async fn explain(&self, error: Error) -> Error {
        // stream 可能比關閉訊息早一點結束。
        let closed = time::timeout(Duration::from_millis(500), self.connection.closed());
        match closed.await {
            Ok(ConnectionError::ApplicationClosed(close)) if !close.reason.is_empty() => {
                Rejected(String::from_utf8_lossy(&close.reason).into_owned()).into()
            }
            _ => error,
        }
    }

    /// 接收影像並送出輸入，直到連線中斷。
    pub async fn run(
        mut self,
        local: Local,
        progress: impl Fn(Progress) + Clone + Send + Sync + 'static,
    ) -> Error {
        let connection = self.connection.clone();
        let error = tokio::select! {
            error = receive(&connection, &local.video, &local.clipboard, &local.audio) => error,
            error = send_copies(&connection, local.copies) => error,
            error = local.outbox.serve(connection.clone(), progress) => error,
            error = measure_clock(&mut self.send, &mut self.recv, &local.video) => error,
            error = send_inputs(&connection, local.inputs) => error,
        };
        let error = error.err().unwrap_or_else(|| Error::msg("連線已結束"));
        self.explain(error).await
    }
}

fn explain_failure(error: ConnectionError) -> Error {
    if let ConnectionError::ConnectionClosed(close) = &error
        && close.error_code == TransportErrorCode::crypto(WRONG_PROTOCOL)
    {
        return Rejected("兩台電腦的 Nearseat 版本不同，請都更新到最新版。".into()).into();
    }
    error.into()
}

async fn receive(
    connection: &Connection,
    video: &Sender<Event>,
    clipboard: &Clipboard,
    audio: &Audio,
) -> Result<()> {
    loop {
        let (channel, mut stream) = Channel::accept(connection).await?;
        match channel {
            Channel::Frame => {}
            Channel::Cursor => {
                task::spawn(receive_cursors(stream, video.clone()));
                continue;
            }
            Channel::Clipboard => {
                let (connection, clipboard) = (connection.clone(), clipboard.clone());
                task::spawn(async move {
                    match Content::receive(stream).await {
                        Ok(content) => clipboard.write(content, connection),
                        Err(error) => eprintln!("無法接收剪貼簿：{error:#}"),
                    }
                });
                continue;
            }
            Channel::Audio => {
                task::spawn(receive_audio(stream, audio.clone()));
                continue;
            }
            Channel::Input => bail!("host 不應該送出輸入"),
        }
        let header = FrameHeader::read(&mut stream).await?;
        let data = stream.read_to_end(MAX_FRAME_BYTES).await?;
        let received_ns = now_ns();
        video.send(Event::Frame(Frame {
            header,
            received_ns,
            data,
        }))?;
    }
}

async fn receive_cursors(mut stream: RecvStream, video: Sender<Event>) -> Result<()> {
    loop {
        let header = CursorHeader::read(&mut stream).await?;
        ensure!(header.width <= MAX_CURSOR_SIZE && header.height <= MAX_CURSOR_SIZE);
        let mut pixels = vec![0; (header.width * header.height * 4) as usize];
        stream.read_exact(&mut pixels).await?;
        video.send(Event::Cursor(Cursor { header, pixels }))?;
    }
}

async fn receive_audio(mut stream: RecvStream, audio: Audio) -> Result<()> {
    const FRAME_BYTES: usize = size_of::<AudioFrame>();
    let mut pending = Vec::new();
    while let Some(chunk) = stream.read_chunk(64 * 1024, true).await? {
        pending.extend_from_slice(&chunk.bytes);
        let (frames, rest) = pending.as_chunks::<FRAME_BYTES>();
        let frames = frames
            .iter()
            .map(|[a, b, c, d]| [i16::from_le_bytes([*a, *b]), i16::from_le_bytes([*c, *d])]);
        audio.play(frames.collect());
        pending.drain(..pending.len() - rest.len());
    }
    Ok(())
}

async fn send_copies(
    connection: &Connection,
    mut copies: UnboundedReceiver<Content>,
) -> Result<()> {
    while let Some(content) = copies.recv().await {
        content.send(connection).await?;
    }
    Ok(())
}

async fn measure_clock(
    send: &mut SendStream,
    recv: &mut RecvStream,
    video: &Sender<Event>,
) -> Result<()> {
    let mut interval = time::interval(PING_INTERVAL);
    loop {
        interval.tick().await;
        let client_ns = now_ns();
        Ping { client_ns }.write(send).await?;
        let pong = Pong::read(recv).await?;
        video.send(Event::Clock {
            pong,
            received_ns: now_ns(),
        })?;
    }
}

async fn send_inputs(connection: &Connection, mut inputs: UnboundedReceiver<Input>) -> Result<()> {
    let mut stream = Channel::Input.open(connection).await?;
    // 輸入優先於其他資料。
    stream.set_priority(1)?;
    while let Some(input) = inputs.recv().await {
        input.write(&mut stream).await?;
    }
    Ok(())
}
