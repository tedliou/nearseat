use std::{
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use nearseat_protocol::{
    Channel, Input, PORT, Ping, Pong,
    identity::{Fingerprint, Identity},
    now_ns,
    pairing::{self, Peers},
    tls,
};
use objc2_core_graphics::{CGPreflightPostEventAccess, CGRequestPostEventAccess};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use tokio::{sync::mpsc, task, time::timeout};

use crate::{
    capture::Capture,
    clipboard::{self, Clipboard},
    cursor::{self, Cursor},
    encoder::InFlight,
    injector,
};

const GREETING_TIMEOUT: Duration = Duration::from_secs(5);
const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);
/// 連續輸入錯誤達到上限後停止配對，重新啟動 host 才會恢復，避免逐一嘗試所有號碼。
const MAX_PAIRING_FAILURES: u32 = 5;

struct Host {
    identity: Identity,
    bitrate: u32,
    /// 配對連續失敗的次數。鎖住期間代表正在配對，一次只處理一台電腦。
    pairing: tokio::sync::Mutex<u32>,
    /// 目前操作這台 Mac 的連線。
    session: Mutex<Option<Connection>>,
}

#[tokio::main]
pub async fn run(bitrate: u32) -> Result<()> {
    if !CGPreflightPostEventAccess() {
        CGRequestPostEventAccess();
        println!(
            "還不能接收鍵盤與滑鼠。請在「系統設定 > 隱私權與安全性 > 輔助使用」\
             允許執行 nearseat-host 的程式，再重新啟動。"
        );
    }
    clipboard::clean_cache()?;
    let host = Arc::new(Host {
        identity: Identity::load()?,
        bitrate,
        pairing: tokio::sync::Mutex::new(0),
        session: Mutex::new(None),
    });
    let config = tls::server_config(&host.identity)?;
    let endpoint = Endpoint::server(config, (Ipv4Addr::UNSPECIFIED, PORT).into())
        .with_context(|| format!("無法使用 UDP {PORT}"))?;
    println!("等待連線，按 Control + C 結束");

    while let Some(incoming) = endpoint.accept().await {
        let host = host.clone();
        task::spawn(async move {
            let address = incoming.remote_address().ip();
            let Ok(connection) = incoming.await else {
                return;
            };
            let (code, reason) = match host.serve(&connection).await {
                Ok(()) => (0u8, String::new()),
                Err(error) => (1, format!("{error:#}")),
            };
            println!("{address} 連線結束 {reason}");
            // 其他工作也持有連線，要明確關閉，client 才會立刻知道原因。
            connection.close(code.into(), reason.as_bytes());
        });
    }
    Ok(())
}

impl Host {
    async fn serve(&self, connection: &Connection) -> Result<()> {
        let (mut send, mut recv) = timeout(GREETING_TIMEOUT, connection.accept_bi())
            .await
            .context("對方沒有回應")??;
        self.authorize(connection, &mut send, &mut recv).await?;

        // 新的連線取代舊的，網路中斷後重新連線時不必等舊連線逾時。
        let previous = self.session.lock().unwrap().replace(connection.clone());
        if let Some(previous) = previous {
            previous.close(1u8.into(), "已由新的連線取代".as_bytes());
        }
        println!("{} 正在操作", connection.remote_address().ip());

        task::spawn(send_cursors(connection.clone()));
        send.set_priority(1)?;
        task::spawn(answer_pings(send, recv));
        task::spawn(receive(connection.clone(), Clipboard::start(connection)));
        self.send_video(connection).await
    }

    /// 確認對方已經配對，還沒配對時顯示 PIN。
    async fn authorize(
        &self,
        connection: &Connection,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        let peer = Fingerprint::of_peer(connection)?;
        let mut knows_host = [0];
        timeout(GREETING_TIMEOUT, recv.read_exact(&mut knows_host))
            .await
            .context("對方沒有回應")??;
        let paired = knows_host == [1] && self.identity.is_paired(peer);
        send.write_all(&[paired.into()]).await?;
        if paired {
            return Ok(());
        }

        let Ok(mut failures) = self.pairing.try_lock() else {
            bail!("另一台電腦正在配對，請稍後再試");
        };
        if *failures >= MAX_PAIRING_FAILURES {
            bail!("號碼錯誤次數過多，請在 Mac 重新啟動 nearseat-host");
        }
        let pin = pairing::random_pin()?;
        let address = connection.remote_address().ip();
        println!("{address} 想要連線，在 Windows 輸入這組號碼：{pin}");
        let peers = Peers {
            host: self.identity.fingerprint(),
            client: peer,
        };
        let accepted = timeout(PAIRING_TIMEOUT, pairing::accept(send, recv, &pin, peers))
            .await
            .context("沒有在時限內輸入號碼")??;
        if !accepted {
            *failures += 1;
            bail!("號碼不正確");
        }
        *failures = 0;
        self.identity.add_paired(peer)?;
        println!("{address} 已配對");
        Ok(())
    }

    async fn send_video(&self, connection: &Connection) -> Result<()> {
        let (frames_tx, mut frames) = mpsc::unbounded_channel();
        let in_flight = InFlight::default();
        let _capture =
            task::block_in_place(|| Capture::start(self.bitrate, frames_tx, in_flight.clone()))?;
        loop {
            let frame = tokio::select! {
                frame = frames.recv() => frame.context("畫面擷取已停止")??,
                _ = connection.closed() => return Ok(()),
            };
            let mut stream = Channel::Frame.open(connection).await?;
            frame.header.write(&mut stream).await?;
            stream.write_all(&frame.data).await?;
            stream.finish()?;
            // 對方確認收到後才算離開佇列。網路變慢時，擷取端會因此略過新畫面，不會累積延遲。
            let in_flight = in_flight.clone();
            task::spawn(async move {
                let _ = stream.stopped().await;
                in_flight.leave();
            });
        }
    }
}

async fn answer_pings(mut send: SendStream, mut recv: RecvStream) -> Result<()> {
    loop {
        let Ping { client_ns } = Ping::read(&mut recv).await?;
        let host_ns = now_ns();
        Pong { client_ns, host_ns }.write(&mut send).await?;
    }
}

async fn receive(connection: Connection, clipboard: Clipboard) -> Result<()> {
    loop {
        match Channel::accept(&connection).await? {
            (Channel::Input, stream) => {
                task::spawn(receive_inputs(stream));
            }
            (Channel::Clipboard, stream) => clipboard.receive(stream),
            (channel, _) => bail!("client 不應該送出 {channel:?}"),
        }
    }
}

async fn receive_inputs(mut stream: RecvStream) -> Result<()> {
    let injector = injector::spawn();
    loop {
        injector.send(Input::read(&mut stream).await?)?;
    }
}

async fn send_cursors(connection: Connection) -> Result<()> {
    let mut stream = Channel::Cursor.open(&connection).await?;
    let mut cursors = cursor::watch();
    while let Some(Cursor { header, pixels }) = cursors.recv().await {
        header.write(&mut stream).await?;
        stream.write_all(&pixels).await?;
    }
    Ok(())
}
