use std::{
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, mpsc::Sender},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use nearseat_protocol::{
    Channel, CursorHeader, FrameHeader, Input, MAX_CURSOR_SIZE, MAX_FRAME_BYTES, Ping, Pong,
    clipboard::{Content, Outbox},
    identity::{Fingerprint, Identity},
    now_ns,
    pairing::{self, Peers},
    tls,
};
use quinn::{Connection, Endpoint, RecvStream, SendStream, VarInt};
use tokio::{sync::mpsc::UnboundedReceiver, task, time};

use crate::{clipboard::Clipboard, window::Event};

const PING_INTERVAL: Duration = Duration::from_millis(200);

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

/// 已確認身分的連線。
pub struct Link {
    endpoint: Endpoint,
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
}

impl Link {
    /// 連線到 Mac。第一次連線時會要求輸入 Mac 顯示的號碼。
    pub async fn open(host: SocketAddr) -> Result<Self> {
        let identity = Identity::load()?;
        let endpoint = Endpoint::client((Ipv4Addr::UNSPECIFIED, 0).into())?;
        let connection = endpoint
            .connect_with(tls::client_config(&identity)?, host, "nearseat")?
            .await
            .with_context(|| format!("連不上 {host}"))?;
        let (send, recv) = connection.open_bi().await?;
        let mut link = Self {
            endpoint,
            connection,
            send,
            recv,
        };
        match link.authorize(&identity).await {
            Ok(()) => Ok(link),
            Err(error) => Err(link.explain(error).await),
        }
    }

    async fn authorize(&mut self, identity: &Identity) -> Result<()> {
        let host = Fingerprint::of_peer(&self.connection)?;
        let known = identity.is_paired(host);
        self.send.write_all(&[known.into()]).await?;
        let mut paired = [0];
        self.recv.read_exact(&mut paired).await?;
        if paired == [1] {
            // 沒有配對過的 Mac 不能自行宣稱已經配對。
            ensure!(known, "對方不是已配對的 Mac");
            return Ok(());
        }
        let pin = tokio::select! {
            pin = task::spawn_blocking(ask_pin) => pin??,
            error = self.connection.closed() => return Err(error.into()),
        };
        let peers = Peers {
            host,
            client: identity.fingerprint(),
        };
        if !pairing::request(&mut self.send, &mut self.recv, &pin, peers).await? {
            bail!("號碼不正確");
        }
        identity.add_paired(host)
    }

    /// host 關閉連線時會附上原因，比讀寫失敗的訊息更有幫助。
    async fn explain(&self, error: anyhow::Error) -> anyhow::Error {
        // stream 可能比關閉訊息早一點結束。
        let closed = time::timeout(Duration::from_millis(500), self.connection.closed());
        match closed.await {
            Ok(quinn::ConnectionError::ApplicationClosed(close)) => {
                anyhow::anyhow!("{}", String::from_utf8_lossy(&close.reason))
            }
            _ => error,
        }
    }

    /// 接收影像並送出輸入，直到連線中斷或 `inputs` 的傳送端都捨棄。
    pub async fn run(
        mut self,
        events: Sender<Event>,
        inputs: UnboundedReceiver<Input>,
        copies: UnboundedReceiver<Content>,
        clipboard: Clipboard,
        outbox: Arc<Outbox>,
    ) {
        let progress = {
            let events = events.clone();
            move |progress| {
                let _ = events.send(Event::Transfer(progress));
            }
        };
        let result = tokio::select! {
            result = receive(&self.connection, &events, &clipboard) => result,
            result = send_copies(&self.connection, copies) => result,
            result = outbox.serve(self.connection.clone(), progress) => result,
            result = measure_clock(&mut self.send, &mut self.recv, &events) => result,
            result = send_inputs(&self.connection, inputs) => result,
        };
        if let Err(error) = result {
            let _ = events.send(Event::Disconnected(self.explain(error).await));
        }
        self.connection.close(VarInt::from_u32(0), b"");
        // 等關閉訊息送出，Mac 才會立刻停止擷取。
        let _ = time::timeout(Duration::from_secs(1), self.endpoint.wait_idle()).await;
    }
}

fn ask_pin() -> Result<String> {
    print!("輸入 Mac 顯示的 6 位數號碼：");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    line.retain(|character| character.is_ascii_digit());
    Ok(line)
}

async fn receive(
    connection: &Connection,
    events: &Sender<Event>,
    clipboard: &Clipboard,
) -> Result<()> {
    loop {
        let (channel, mut stream) = Channel::accept(connection).await.context("連線中斷")?;
        match channel {
            Channel::Frame => {}
            Channel::Cursor => {
                task::spawn(receive_cursors(stream, events.clone()));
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
            Channel::Input => bail!("host 不應該送出輸入"),
        }
        let header = FrameHeader::read(&mut stream).await?;
        let data = stream.read_to_end(MAX_FRAME_BYTES).await?;
        let received_ns = now_ns();
        events.send(Event::Frame(Frame {
            header,
            received_ns,
            data,
        }))?;
    }
}

async fn receive_cursors(mut stream: RecvStream, events: Sender<Event>) -> Result<()> {
    loop {
        let header = CursorHeader::read(&mut stream).await?;
        ensure!(header.width <= MAX_CURSOR_SIZE && header.height <= MAX_CURSOR_SIZE);
        let mut pixels = vec![0; (header.width * header.height * 4) as usize];
        stream.read_exact(&mut pixels).await?;
        events.send(Event::Cursor(Cursor { header, pixels }))?;
    }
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
    events: &Sender<Event>,
) -> Result<()> {
    let mut interval = time::interval(PING_INTERVAL);
    loop {
        interval.tick().await;
        let client_ns = now_ns();
        Ping { client_ns }.write(send).await?;
        let pong = Pong::read(recv).await?;
        events.send(Event::Clock {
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
