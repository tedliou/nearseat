//! 每台電腦第一次執行時產生一組憑證，之後以憑證的 SHA-256 指紋辨識彼此。

use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use quinn::{
    Connection,
    rustls::pki_types::{CertificateDer, PrivateKeyDer},
};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};

/// 憑證的 SHA-256 指紋。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn of(certificate: &CertificateDer) -> Self {
        let digest = digest(&SHA256, certificate);
        Self(digest.as_ref().try_into().expect("SHA-256 是 32 個位元組"))
    }

    /// 對方在 TLS 交握時已經證明持有這張憑證的私鑰。
    pub fn of_peer(connection: &Connection) -> Result<Self> {
        let identity = connection.peer_identity().context("對方沒有提供憑證")?;
        let certificates = identity
            .downcast::<Vec<CertificateDer>>()
            .ok()
            .context("對方的憑證格式不正確")?;
        Ok(Self::of(certificates.first().context("對方沒有提供憑證")?))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// 在區域網路公告的簡短代號，只用來找到同一台電腦。是否信任仍由完整的指紋決定。
    pub fn short_id(&self) -> String {
        self.0[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// 已配對的電腦。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub fingerprint: Fingerprint,
    pub name: String,
    /// 最近一次連線成功的位址，只有 client 會記錄。
    pub address: Option<IpAddr>,
    /// 最近一次連線的時間，從 1970 年起的秒數。
    pub connected_at: u64,
}

impl Peer {
    /// 剛連線成功的電腦。
    pub fn connected(fingerprint: Fingerprint, name: String, address: Option<IpAddr>) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        Self {
            fingerprint,
            name,
            address,
            connected_at: now.map_or(0, |now| now.as_secs()),
        }
    }
}

/// 本機的憑證與已配對的電腦，存放在使用者的應用程式資料夾。
pub struct Identity {
    pub certificate: CertificateDer<'static>,
    key: Vec<u8>,
    directory: PathBuf,
    /// 最近連線的排在最前面。
    peers: Mutex<Vec<Peer>>,
}

impl Identity {
    pub fn load() -> Result<Self> {
        let directory = data_directory()?;
        fs::create_dir_all(&directory)
            .with_context(|| format!("無法建立 {}", directory.display()))?;
        let (certificate_path, key_path) =
            (directory.join("certificate.der"), directory.join("key.der"));
        let (certificate, key) = match fs::read(&key_path) {
            Ok(key) => (fs::read(certificate_path)?, key),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let new = rcgen::generate_simple_self_signed(["nearseat".into()])?;
                let (certificate, key) = (new.cert.der().to_vec(), new.signing_key.serialize_der());
                fs::write(certificate_path, &certificate)?;
                // 私鑰最後寫入。中途失敗時下次會重新產生一組。
                create_private(&key_path)?.write_all(&key)?;
                (certificate, key)
            }
            Err(error) => return Err(error).context("無法讀取本機憑證"),
        };
        let peers = match fs::read(directory.join("peers")) {
            Ok(bytes) => postcard::from_bytes(&bytes).context("已配對的電腦清單毀損")?,
            Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error).context("無法讀取已配對的電腦"),
        };
        Ok(Self {
            certificate: certificate.into(),
            key,
            directory,
            peers: Mutex::new(peers),
        })
    }

    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone().into())
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.certificate)
    }

    /// 已配對的電腦，最近連線的排在最前面。
    pub fn peers(&self) -> Vec<Peer> {
        self.peers.lock().unwrap().clone()
    }

    pub fn is_paired(&self, fingerprint: Fingerprint) -> bool {
        let peers = self.peers.lock().unwrap();
        peers.iter().any(|peer| peer.fingerprint == fingerprint)
    }

    /// 新增或更新已配對的電腦，並移到最前面。
    pub fn remember(&self, peer: Peer) -> Result<()> {
        self.update(|peers| {
            peers.retain(|known| known.fingerprint != peer.fingerprint);
            peers.insert(0, peer);
        })
    }

    pub fn forget(&self, fingerprint: Fingerprint) -> Result<()> {
        self.update(|peers| peers.retain(|known| known.fingerprint != fingerprint))
    }

    fn update(&self, change: impl FnOnce(&mut Vec<Peer>)) -> Result<()> {
        let mut peers = self.peers.lock().unwrap();
        let before = peers.clone();
        change(&mut peers);
        if *peers == before {
            return Ok(());
        }
        // 先寫入暫存檔再取代，中途斷電也不會留下毀損的清單。
        let temporary = self.directory.join("peers.new");
        fs::write(&temporary, postcard::to_stdvec(&*peers)?)?;
        fs::rename(temporary, self.directory.join("peers")).context("無法儲存已配對的電腦")
    }
}

fn data_directory() -> Result<PathBuf> {
    let (variable, folder) = if cfg!(windows) {
        ("LOCALAPPDATA", "Nearseat")
    } else {
        ("HOME", "Library/Application Support/Nearseat")
    };
    let base = std::env::var_os(variable).with_context(|| format!("沒有設定 {variable}"))?;
    Ok(PathBuf::from(base).join(folder))
}

/// 建立只有目前使用者能讀取的檔案。Windows 會沿用使用者資料夾的權限。
fn create_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok(options.open(path)?)
}
