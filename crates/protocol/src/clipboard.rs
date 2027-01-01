//! 剪貼簿同步。文字與圖片直接傳送內容，檔案先傳清單，需要時才逐一要求內容。

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result, bail, ensure};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use tokio::{fs::File, io::AsyncReadExt};
use unicode_normalization::UnicodeNormalization;

use crate::Channel;

/// 文字與圖片的上限，避免大量資料在沒有貼上時佔用網路與記憶體。
pub const MAX_INLINE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
const CHUNK_SIZE: usize = 128 * 1024;
/// 檔案的優先順序低於影像與輸入。
const FILE_PRIORITY: i32 = -1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Content {
    /// 換行固定是 LF。
    Text(String),
    /// PNG 檔案內容。
    Image(Vec<u8>),
    Files(FileList),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileList {
    /// 送出端每次複製的編號，要求內容時附上，避免拿到之後複製的檔案。
    pub id: u64,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// 從複製的項目開始的路徑，每一層是一個元素。
    pub path: Vec<String>,
    /// 資料夾是 `None`，一定排在它的內容之前。
    pub size: Option<u64>,
    /// 修改時間，從 1970 年起的秒數。
    pub modified: u64,
}

impl Entry {
    /// 對方送來的路徑要先檢查才能用來建立檔案，避免寫到指定資料夾以外的位置。
    pub fn has_safe_path(&self) -> bool {
        !self.path.is_empty()
            && self.path.iter().all(|part| {
                !matches!(part.as_str(), "" | "." | "..") && !part.contains(['/', '\\', '\0'])
            })
    }
}

impl Content {
    pub async fn send(&self, connection: &Connection) -> Result<()> {
        let data = postcard::to_stdvec(self)?;
        let mut stream = Channel::Clipboard.open(connection).await?;
        stream.set_priority(FILE_PRIORITY)?;
        stream.write_all(&data).await?;
        stream.finish()?;
        Ok(())
    }

    pub async fn receive(mut stream: RecvStream) -> Result<Self> {
        let data = stream.read_to_end(MAX_INLINE_BYTES + 1024).await?;
        let content = postcard::from_bytes(&data)?;
        if let Self::Files(list) = &content {
            ensure!(
                list.entries.iter().all(Entry::has_safe_path),
                "檔案清單包含不正確的路徑"
            );
        }
        Ok(content)
    }
}

/// 傳送檔案的進度。
#[derive(Clone, Debug)]
pub struct Progress {
    /// 複製的第一個項目。
    pub name: String,
    /// 一起複製的項目數，不含資料夾裡的內容。
    pub items: usize,
    pub sent: u64,
    pub total: u64,
}

struct Offered {
    id: u64,
    paths: Vec<PathBuf>,
    total: u64,
    sent: AtomicU64,
    name: String,
    items: usize,
    cancelled: AtomicBool,
}

/// 本機最近一次複製的檔案，供對方要求內容。
#[derive(Default)]
pub struct Outbox(Mutex<Option<Arc<Offered>>>);

impl Outbox {
    /// 列出複製的檔案與資料夾內容。會讀取磁碟，不能直接在非同步工作裡呼叫。
    pub fn offer(&self, id: u64, copied: &[PathBuf]) -> Result<FileList> {
        let (mut entries, mut paths) = (Vec::new(), Vec::new());
        for path in copied {
            collect(path, &mut Vec::new(), &mut entries, &mut paths)
                .with_context(|| format!("無法讀取 {}", path.display()))?;
        }
        let total = entries.iter().filter_map(|entry| entry.size).sum();
        *self.0.lock().unwrap() = Some(Arc::new(Offered {
            id,
            paths,
            total,
            sent: AtomicU64::new(0),
            name: entries
                .first()
                .map_or(String::new(), |entry| entry.path[0].clone()),
            items: copied.len(),
            cancelled: AtomicBool::new(false),
        }));
        Ok(FileList { id, entries })
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().take();
    }

    /// 停止傳送目前的檔案，對方會放棄已經收到的部分。
    pub fn cancel(&self) {
        if let Some(offered) = self.0.lock().unwrap().take() {
            offered.cancelled.store(true, Ordering::Relaxed);
        }
    }

    /// 回應對方的檔案要求，直到連線結束。
    pub async fn serve(
        self: Arc<Self>,
        connection: Connection,
        progress: impl Fn(Progress) + Clone + Send + Sync + 'static,
    ) -> Result<()> {
        loop {
            let (send, recv) = connection.accept_bi().await?;
            let (outbox, progress) = (self.clone(), progress.clone());
            tokio::spawn(async move {
                if let Err(error) = outbox.answer(send, recv, progress).await {
                    eprintln!("檔案傳送中斷：{error:#}");
                }
            });
        }
    }

    async fn answer(
        &self,
        mut send: SendStream,
        mut recv: RecvStream,
        progress: impl Fn(Progress),
    ) -> Result<()> {
        let request: (u64, u32) = postcard::from_bytes(&recv.read_to_end(32).await?)?;
        let offered = self.0.lock().unwrap().clone();
        let offered = offered
            .filter(|offered| offered.id == request.0)
            .context("剪貼簿的內容已經改變")?;
        let path = offered
            .paths
            .get(request.1 as usize)
            .context("沒有這個檔案")?;
        let mut file = File::open(path)
            .await
            .with_context(|| format!("無法開啟 {}", path.display()))?;
        send.set_priority(FILE_PRIORITY)?;
        let mut buffer = vec![0; CHUNK_SIZE];
        loop {
            if offered.cancelled.load(Ordering::Relaxed) {
                send.reset(0u8.into())?;
                return Ok(());
            }
            let length = file.read(&mut buffer).await?;
            if length == 0 {
                break;
            }
            send.write_all(&buffer[..length]).await?;
            let sent = offered.sent.fetch_add(length as u64, Ordering::Relaxed) + length as u64;
            progress(Progress {
                name: offered.name.clone(),
                items: offered.items,
                sent,
                total: offered.total,
            });
        }
        send.finish()?;
        // 提早捨棄 stream 會讓還沒送出的資料遺失。
        send.stopped().await?;
        Ok(())
    }
}

/// 向對方要求清單裡第 `index` 個檔案的內容。
pub async fn request(connection: &Connection, id: u64, index: usize) -> Result<RecvStream> {
    let (mut send, recv) = connection.open_bi().await?;
    send.write_all(&postcard::to_stdvec(&(id, index as u32))?)
        .await?;
    send.finish()?;
    Ok(recv)
}

fn collect(
    path: &Path,
    parents: &mut Vec<String>,
    entries: &mut Vec<Entry>,
    paths: &mut Vec<PathBuf>,
) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    // 符號連結在另一台電腦通常沒有意義，跟隨它又可能造成無限迴圈。
    if metadata.is_symlink() {
        return Ok(());
    }
    if entries.len() >= MAX_ENTRIES {
        bail!("一次最多複製 {MAX_ENTRIES} 個檔案");
    }
    let name = path.file_name().context("不能複製整個磁碟")?;
    // macOS 的檔名可能是分解形式，在 Windows 會顯示成分開的字元。
    parents.push(name.to_string_lossy().nfc().collect());
    let modified = metadata.modified().ok();
    let modified = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    entries.push(Entry {
        path: parents.clone(),
        size: metadata.is_file().then_some(metadata.len()),
        modified: modified.map_or(0, |time| time.as_secs()),
    });
    paths.push(path.to_owned());
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            collect(&child?.path(), parents, entries, paths)?;
        }
    }
    parents.pop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_that_escape_the_folder() {
        let entry = |path: &[&str]| Entry {
            path: path.iter().map(ToString::to_string).collect(),
            size: Some(0),
            modified: 0,
        };
        assert!(entry(&["資料夾", "a..b.txt"]).has_safe_path());
        for path in [
            &[][..],
            &[""],
            &["..", "a"],
            &["a", "."],
            &["a/b"],
            &["..\\a"],
        ] {
            assert!(!entry(path).has_safe_path(), "{path:?}");
        }
    }
}
