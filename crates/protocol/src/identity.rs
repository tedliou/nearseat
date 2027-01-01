//! 每台電腦第一次執行時產生一組憑證，之後以憑證的 SHA-256 指紋辨識彼此。

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::PathBuf,
    sync::Mutex,
};

use anyhow::{Context, Result, ensure};
use quinn::{
    Connection,
    rustls::pki_types::{CertificateDer, PrivateKeyDer},
};
use ring::digest::{SHA256, digest};

/// 憑證的 SHA-256 指紋。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
}

/// 本機的憑證與已配對的電腦，存放在使用者的應用程式資料夾。
pub struct Identity {
    pub certificate: CertificateDer<'static>,
    key: Vec<u8>,
    directory: PathBuf,
    paired: Mutex<HashSet<Fingerprint>>,
}

impl Identity {
    pub fn load() -> Result<Self> {
        Self::load_from(data_directory()?)
    }

    fn load_from(directory: PathBuf) -> Result<Self> {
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
        let paired = match fs::read(directory.join("paired")) {
            Ok(bytes) => {
                ensure!(bytes.len() % 32 == 0, "已配對的電腦清單毀損");
                let (chunks, _) = bytes.as_chunks::<32>();
                chunks.iter().map(|chunk| Fingerprint(*chunk)).collect()
            }
            Err(error) if error.kind() == ErrorKind::NotFound => HashSet::new(),
            Err(error) => return Err(error).context("無法讀取已配對的電腦"),
        };
        Ok(Self {
            certificate: certificate.into(),
            key,
            directory,
            paired: Mutex::new(paired),
        })
    }

    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone().into())
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.certificate)
    }

    pub fn is_paired(&self, peer: Fingerprint) -> bool {
        self.paired.lock().unwrap().contains(&peer)
    }

    pub fn add_paired(&self, peer: Fingerprint) -> Result<()> {
        if self.paired.lock().unwrap().insert(peer) {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.directory.join("paired"))?
                .write_all(&peer.0)?;
        }
        Ok(())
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
fn create_private(path: &PathBuf) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok(options.open(path)?)
}
