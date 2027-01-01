use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, mpsc::Sender},
    time::Duration,
};

use anyhow::{Context, Result};
use nearseat_protocol::{ALPN, FrameHeader, MAX_FRAME_BYTES, Ping, Pong, now_ns};
use quinn::{
    ClientConfig, Connection, Endpoint, TransportConfig, crypto::rustls::QuicClientConfig,
};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use tokio::{sync::oneshot, task, time};

use crate::window::Event;

const PING_INTERVAL: Duration = Duration::from_millis(200);

pub struct Frame {
    pub header: FrameHeader,
    pub received_ns: u64,
    pub data: Vec<u8>,
}

/// 接收影像直到連線中斷或 `stop` 收到通知。
#[tokio::main]
pub async fn run(host: SocketAddr, events: Sender<Event>, stop: oneshot::Receiver<()>) {
    let result = tokio::select! {
        result = receive(host, &events) => result,
        _ = stop => return,
    };
    if let Err(error) = result {
        let _ = events.send(Event::Disconnected(error));
    }
}

async fn receive(host: SocketAddr, events: &Sender<Event>) -> Result<()> {
    let endpoint = Endpoint::client((Ipv4Addr::UNSPECIFIED, 0).into())?;
    let connection = endpoint
        .connect_with(client_config()?, host, "nearseat")?
        .await
        .with_context(|| format!("連不上 {host}"))?;
    let connection = CloseOnDrop(connection);
    task::spawn(measure_clock(connection.0.clone(), events.clone()));
    loop {
        let mut stream = connection.0.accept_uni().await.context("連線中斷")?;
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

async fn measure_clock(connection: Connection, events: Sender<Event>) -> Result<()> {
    let (mut send, mut recv) = connection.open_bi().await?;
    let mut interval = time::interval(PING_INTERVAL);
    loop {
        interval.tick().await;
        let client_ns = now_ns();
        Ping { client_ns }.write(&mut send).await?;
        let pong = Pong::read(&mut recv).await?;
        events.send(Event::Clock {
            pong,
            received_ns: now_ns(),
        })?;
    }
}

/// 讓 host 立即停止擷取，不必等逾時。
struct CloseOnDrop(Connection);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close(0u8.into(), b"");
    }
}

fn client_config() -> Result<ClientConfig> {
    #[expect(deprecated, reason = "aws-lc-rs 需要額外的 C 編譯環境")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyHost(provider)))
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let mut transport = TransportConfig::default();
    transport.max_idle_timeout(Some(Duration::from_secs(5).try_into()?));
    let mut config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// 還沒有配對流程，所以接受任何憑證。連線有加密，但無法確認對方就是指定的 Mac。
#[derive(Debug)]
struct AcceptAnyHost(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyHost {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, cert, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
