use std::{
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use nearseat_protocol::{
    Channel, Input, PORT, Ping, Pong,
    handshake::{self, Hello, Welcome, display_name},
    identity::{Fingerprint, Identity, Peer},
    now_ns,
    pairing::{self, Peers},
    tls,
};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use tokio::{sync::mpsc, task, time::timeout};

use crate::{
    advertise::Advertisement,
    capture::Capture,
    clipboard::{self, Clipboard},
    cursor::{self, Cursor},
    encoder::InFlight,
    injector,
    power::{self, Activity, KeepAwake},
};

const GREETING_TIMEOUT: Duration = Duration::from_secs(5);
const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);
/// 連續輸入錯誤達到上限後停止配對，重新啟動才會恢復，避免逐一嘗試所有號碼。
const MAX_PAIRING_FAILURES: u32 = 5;
const DISCONNECTED_BY_USER: &str = "Mac 已中斷連線。";

/// 通知介面更新。會從背景執行緒送出。
pub enum Event {
    PairingStarted {
        name: String,
        pin: String,
    },
    PairingEnded,
    /// 目前的連線或已配對的電腦改變。
    Changed,
}

struct Session {
    connection: Connection,
    peer: Peer,
    started: Instant,
}

/// 目前操作這台 Mac 的電腦。
pub struct Status {
    pub name: String,
    pub started: Instant,
}

pub struct Host {
    identity: Identity,
    name: String,
    bitrate: u32,
    notify: Box<dyn Fn(Event) + Send + Sync>,
    /// 配對連續失敗的次數。鎖住期間代表正在配對，一次只處理一台電腦。
    pairing: tokio::sync::Mutex<u32>,
    /// 正在配對的連線，讓使用者可以拒絕。
    pairing_connection: Mutex<Option<Connection>>,
    session: Mutex<Option<Session>>,
    /// 允許連線時才公告。
    advertisement: Mutex<Option<Advertisement>>,
    /// 接電源而且允許連線時防止自動睡眠。
    keep_awake: Mutex<Option<KeepAwake>>,
}

impl Host {
    pub fn new(
        name: String,
        bitrate: u32,
        notify: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        clipboard::clean_cache()?;
        Ok(Arc::new(Self {
            identity: Identity::load()?,
            name,
            bitrate,
            notify: Box::new(notify),
            pairing: tokio::sync::Mutex::new(0),
            pairing_connection: Mutex::new(None),
            session: Mutex::new(None),
            advertisement: Mutex::new(None),
            keep_awake: Mutex::new(None),
        }))
    }

    pub fn status(&self) -> Option<Status> {
        let session = self.session.lock().unwrap();
        session.as_ref().map(|session| Status {
            name: session.peer.name.clone(),
            started: session.started,
        })
    }

    pub fn peers(&self) -> Vec<Peer> {
        self.identity.peers()
    }

    pub fn is_allowed(&self) -> bool {
        self.advertisement.lock().unwrap().is_some()
    }

    /// 開始或停止接受連線。停止時也會中斷目前的連線。
    pub fn set_allowed(&self, allowed: bool) -> Result<()> {
        let mut advertisement = self.advertisement.lock().unwrap();
        if allowed && advertisement.is_none() {
            *advertisement = Some(Advertisement::start(self.identity.fingerprint())?);
        } else if !allowed {
            *advertisement = None;
            drop(advertisement);
            self.reject_pairing();
            self.disconnect();
        }
        Ok(())
    }

    /// 允許連線而且接著電源時防止自動睡眠。電源或設定改變後呼叫。
    pub fn refresh_keep_awake(&self) -> Result<()> {
        let needed = self.is_allowed() && power::is_plugged_in();
        let mut keep_awake = self.keep_awake.lock().unwrap();
        if !needed {
            *keep_awake = None;
        } else if keep_awake.is_none() {
            *keep_awake = Some(KeepAwake::start()?);
        }
        Ok(())
    }

    /// 公告失敗時重試。使用者允許「區域網路」之後，不必重新啟動就能恢復。
    pub fn retry_advertisement(&self) -> Result<()> {
        let mut advertisement = self.advertisement.lock().unwrap();
        if advertisement
            .as_ref()
            .is_some_and(Advertisement::has_failed)
        {
            *advertisement = Some(Advertisement::start(self.identity.fingerprint())?);
        }
        Ok(())
    }

    pub fn disconnect(&self) {
        if let Some(session) = &*self.session.lock().unwrap() {
            close(&session.connection, DISCONNECTED_BY_USER);
        }
    }

    pub fn reject_pairing(&self) {
        if let Some(connection) = &*self.pairing_connection.lock().unwrap() {
            close(connection, "Mac 拒絕了這次配對。");
        }
    }

    /// 移除已配對的電腦。對方正在操作時立刻中斷。
    pub fn forget(&self, fingerprint: Fingerprint) -> Result<()> {
        self.identity.forget(fingerprint)?;
        if let Some(session) = &*self.session.lock().unwrap()
            && session.peer.fingerprint == fingerprint
        {
            close(&session.connection, DISCONNECTED_BY_USER);
        }
        (self.notify)(Event::Changed);
        Ok(())
    }

    /// 接受連線，直到程式結束。
    #[tokio::main]
    pub async fn run(self: Arc<Self>) -> Result<()> {
        let config = tls::server_config(&self.identity)?;
        let endpoint = Endpoint::server(config, (Ipv4Addr::UNSPECIFIED, PORT).into())
            .with_context(|| format!("無法使用 UDP {PORT}"))?;
        while let Some(incoming) = endpoint.accept().await {
            if !self.is_allowed() {
                incoming.refuse();
                continue;
            }
            let host = self.clone();
            task::spawn(async move {
                let Ok(connection) = incoming.await else {
                    return;
                };
                let reason = match host.serve(&connection).await {
                    Ok(()) => String::new(),
                    Err(error) => format!("{error:#}"),
                };
                eprintln!("{} 連線結束 {reason}", connection.remote_address().ip());
                // 其他工作也持有連線，要明確關閉，client 才會立刻知道原因。
                close(&connection, &reason);
                let mut session = host.session.lock().unwrap();
                // 已經由新的連線取代時，不能清除對方的紀錄。
                session.take_if(|session| session.connection.stable_id() == connection.stable_id());
                drop(session);
                (host.notify)(Event::Changed);
            });
        }
        Ok(())
    }

    async fn serve(&self, connection: &Connection) -> Result<()> {
        let (mut send, mut recv) = timeout(GREETING_TIMEOUT, connection.accept_bi())
            .await
            .context("對方沒有回應")??;
        let peer = self.authorize(connection, &mut send, &mut recv).await?;
        self.identity.remember(peer.clone())?;

        // 新的連線取代舊的，網路中斷後重新連線時不必等舊連線逾時。
        let previous = self.session.lock().unwrap().replace(Session {
            connection: connection.clone(),
            peer,
            started: Instant::now(),
        });
        if let Some(previous) = previous {
            close(&previous.connection, "另一台電腦開始操作這台 Mac。");
        }
        (self.notify)(Event::Changed);

        task::spawn(send_cursors(connection.clone()));
        send.set_priority(1)?;
        task::spawn(answer_pings(send, recv));
        task::spawn(receive(connection.clone(), Clipboard::start(connection)));
        self.send_screen(connection).await
    }

    /// 確認對方已經配對，還沒配對時顯示 PIN。
    async fn authorize(
        &self,
        connection: &Connection,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<Peer> {
        let hello: Hello = timeout(GREETING_TIMEOUT, handshake::read(recv))
            .await
            .context("對方沒有回應")??;
        let fingerprint = Fingerprint::of_peer(connection)?;
        let peer = Peer::connected(fingerprint, display_name(&hello.name), None);
        let paired = hello.knows_host && self.identity.is_paired(peer.fingerprint);
        let welcome = Welcome {
            name: self.name.clone(),
            paired,
        };
        handshake::write(send, &welcome).await?;
        if !paired {
            self.pair(connection, send, recv, &peer).await?;
        }
        Ok(peer)
    }

    async fn pair(
        &self,
        connection: &Connection,
        send: &mut SendStream,
        recv: &mut RecvStream,
        peer: &Peer,
    ) -> Result<()> {
        let Ok(mut failures) = self.pairing.try_lock() else {
            bail!("另一台電腦正在配對，請稍後再試。");
        };
        ensure!(
            *failures < MAX_PAIRING_FAILURES,
            "號碼錯誤次數過多，請在 Mac 重新打開 Nearseat。"
        );
        let pin = pairing::random_pin()?;
        *self.pairing_connection.lock().unwrap() = Some(connection.clone());
        (self.notify)(Event::PairingStarted {
            name: peer.name.clone(),
            pin: pin.clone(),
        });
        let peers = Peers {
            host: self.identity.fingerprint(),
            client: peer.fingerprint,
        };
        let accepted = timeout(PAIRING_TIMEOUT, pairing::accept(send, recv, &pin, peers)).await;
        self.pairing_connection.lock().unwrap().take();
        (self.notify)(Event::PairingEnded);
        if !accepted.context("沒有在時限內輸入號碼。")?? {
            *failures += 1;
            bail!(pairing::WRONG_PIN);
        }
        *failures = 0;
        Ok(())
    }

    async fn send_screen(&self, connection: &Connection) -> Result<()> {
        // 螢幕關閉時沒有畫面可以擷取。
        Activity::default().declare();
        let (frames_tx, mut frames) = mpsc::unbounded_channel();
        let in_flight = InFlight::default();
        let (sounds_tx, sounds) = mpsc::unbounded_channel();
        task::spawn(send_sounds(connection.clone(), sounds));
        let _capture = task::block_in_place(|| {
            Capture::start(self.bitrate, frames_tx, sounds_tx, in_flight.clone())
        })?;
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

/// 關閉連線並附上顯示給對方的原因。
fn close(connection: &Connection, reason: &str) {
    let code = u8::from(!reason.is_empty());
    connection.close(code.into(), reason.as_bytes());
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
    let mut activity = Activity::default();
    loop {
        let input = Input::read(&mut stream).await?;
        // 失去焦點時也會送出放開按鍵，那不是操作。
        if input != Input::ReleaseAll {
            activity.declare();
        }
        injector.send(input)?;
    }
}

async fn send_sounds(
    connection: Connection,
    mut sounds: mpsc::UnboundedReceiver<Vec<u8>>,
) -> Result<()> {
    let mut stream = Channel::Audio.open(&connection).await?;
    // 資料量很小，但晚到就會聽到中斷，所以優先於影像。
    stream.set_priority(1)?;
    while let Some(sound) = sounds.recv().await {
        stream.write_all(&sound).await?;
    }
    Ok(())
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
