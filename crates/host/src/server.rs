use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use nearseat_protocol::{ALPN, PORT, Ping, Pong, now_ns};
use quinn::{
    Connection, Endpoint, ServerConfig, TransportConfig,
    crypto::rustls::QuicServerConfig,
    rustls::{self, pki_types::PrivateKeyDer},
};
use tokio::{sync::mpsc, task};

use crate::{capture::Capture, encoder::InFlight};

#[tokio::main]
pub async fn run(allow: IpAddr, bitrate: u32) -> Result<()> {
    let endpoint = Endpoint::server(server_config()?, (Ipv4Addr::UNSPECIFIED, PORT).into())
        .with_context(|| format!("無法使用 UDP {PORT}"))?;
    println!("等待 {allow} 連線，按 Control + C 結束");

    // 一次只服務一條連線，結束後才接受下一條。
    while let Some(incoming) = endpoint.accept().await {
        if incoming.remote_address().ip() != allow {
            println!("拒絕 {} 的連線", incoming.remote_address().ip());
            incoming.refuse();
            continue;
        }
        let result = async {
            let connection = incoming.await?;
            let result = serve(&connection, bitrate).await;
            // 回應時鐘量測的工作也持有連線，要明確關閉，client 才會立刻知道。
            connection.close(0u8.into(), b"");
            result
        }
        .await;
        match result {
            Ok(()) => println!("連線結束"),
            Err(error) => println!("連線結束：{error:#}"),
        }
    }
    Ok(())
}

async fn serve(connection: &Connection, bitrate: u32) -> Result<()> {
    println!("{} 已連線", connection.remote_address().ip());
    task::spawn(answer_pings(connection.clone()));

    let (frames_tx, mut frames) = mpsc::unbounded_channel();
    let in_flight = InFlight::default();
    let _capture = task::block_in_place(|| Capture::start(bitrate, frames_tx, in_flight.clone()))?;

    loop {
        let frame = tokio::select! {
            frame = frames.recv() => frame.context("畫面擷取已停止")??,
            _ = connection.closed() => return Ok(()),
        };
        let mut stream = connection.open_uni().await?;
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

async fn answer_pings(connection: Connection) -> Result<()> {
    let (mut send, mut recv) = connection.accept_bi().await?;
    send.set_priority(1)?;
    loop {
        let Ping { client_ns } = Ping::read(&mut recv).await?;
        let host_ns = now_ns();
        Pong { client_ns, host_ns }.write(&mut send).await?;
    }
}

fn server_config() -> Result<ServerConfig> {
    // 還沒有配對流程，憑證每次啟動重新產生，只用來加密。
    let certified = rcgen::generate_simple_self_signed(["nearseat".into()])?;
    let key = PrivateKeyDer::Pkcs8(certified.signing_key.serialize_der().into());
    #[expect(deprecated, reason = "aws-lc-rs 需要額外的 C 編譯環境")]
    let provider = rustls::crypto::ring::default_provider();
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let mut transport = TransportConfig::default();
    transport
        .max_idle_timeout(Some(Duration::from_secs(5).try_into()?))
        .keep_alive_interval(Some(Duration::from_secs(1)))
        .max_concurrent_uni_streams(0u8.into())
        .max_concurrent_bidi_streams(1u8.into());
    let mut config = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    config.transport_config(Arc::new(transport));
    Ok(config)
}
