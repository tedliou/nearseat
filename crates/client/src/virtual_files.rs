//! 把 Mac 上的檔案放進 Windows 剪貼簿。貼上時才下載，由檔案總管顯示進度。

use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    slice,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Result;
use nearseat_protocol::clipboard::{self, Entry, FileList};
use quinn::{Connection, RecvStream};
use tokio::runtime::Handle;
use windows::{
    Win32::{
        Foundation::{
            DATA_S_SAMEFORMATETC, DV_E_FORMATETC, DV_E_LINDEX, E_NOTIMPL, E_OUTOFMEMORY, FILETIME,
            HGLOBAL, OLE_E_ADVISENOTSUPPORTED, S_FALSE, S_OK, STG_E_INVALIDFUNCTION,
            STG_E_READFAULT,
        },
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
        System::{
            Com::{
                DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject,
                IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream,
                IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGMEDIUM, STGMEDIUM_0,
                STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_SET, TYMED_HGLOBAL,
                TYMED_ISTREAM,
            },
            DataExchange::RegisterClipboardFormatW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::DROPEFFECT_COPY,
        },
        UI::Shell::{
            CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_PREFERREDDROPEFFECT, FD_ATTRIBUTES,
            FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FD_WRITESTIME, FILEDESCRIPTORW,
            IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
        },
    },
    core::{BOOL, HRESULT, Ref, Result as WinResult, implement},
};

/// 1601 年到 1970 年的秒數，Windows 的時間從 1601 年起算。
const UNIX_EPOCH_IN_FILETIME: u64 = 11_644_473_600;

pub fn create(list: FileList, connection: Connection, runtime: Handle) -> IDataObject {
    VirtualFiles {
        formats: Formats::register(),
        source: Source {
            connection,
            runtime,
        },
        list,
        in_operation: AtomicBool::new(false),
    }
    .into()
}

#[derive(Clone)]
struct Source {
    connection: Connection,
    runtime: Handle,
}

struct Formats {
    descriptor: u16,
    contents: u16,
    drop_effect: u16,
}

impl Formats {
    fn register() -> Self {
        // 註冊的格式編號固定在 0xC000 到 0xFFFF 之間。
        let register = |name| unsafe { RegisterClipboardFormatW(name) as u16 };
        Self {
            descriptor: register(CFSTR_FILEDESCRIPTORW),
            contents: register(CFSTR_FILECONTENTS),
            drop_effect: register(CFSTR_PREFERREDDROPEFFECT),
        }
    }

    fn all(&self) -> [FORMATETC; 3] {
        [
            (self.descriptor, TYMED_HGLOBAL.0),
            (self.contents, TYMED_ISTREAM.0),
            (self.drop_effect, TYMED_HGLOBAL.0),
        ]
        .map(|(format, tymed)| FORMATETC {
            cfFormat: format,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: tymed as u32,
        })
    }
}

#[implement(IDataObject, IDataObjectAsyncCapability)]
struct VirtualFiles {
    formats: Formats,
    source: Source,
    list: FileList,
    in_operation: AtomicBool,
}

impl VirtualFiles {
    fn open(&self, index: i32) -> Result<IStream> {
        let index = usize::try_from(index)?;
        let entry = self.list.entries.get(index);
        let size = entry
            .and_then(|entry| entry.size)
            .ok_or(DV_E_LINDEX.ok().unwrap_err())?;
        let Source {
            connection,
            runtime,
        } = &self.source;
        let content = runtime.block_on(clipboard::request(connection, self.list.id, index))?;
        Ok(RemoteFile {
            runtime: runtime.clone(),
            size,
            reader: Mutex::new(Reader {
                content,
                position: 0,
            }),
        }
        .into())
    }
}

impl IDataObject_Impl for VirtualFiles_Impl {
    fn GetData(&self, format: *const FORMATETC) -> WinResult<STGMEDIUM> {
        self.QueryGetData(format).ok()?;
        let format = unsafe { &*format };
        if format.cfFormat == self.formats.contents {
            let stream = self.open(format.lindex).map_err(|error| {
                eprintln!("無法取得 Mac 的檔案：{error:#}");
                windows::core::Error::from(STG_E_READFAULT)
            })?;
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }
        let data = if format.cfFormat == self.formats.descriptor {
            descriptors(&self.list.entries)
        } else {
            DROPEFFECT_COPY.0.to_le_bytes().to_vec()
        };
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 {
                hGlobal: global(&data)?,
            },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(&self, _format: *const FORMATETC, _medium: *mut STGMEDIUM) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        let format = unsafe { &*format };
        let supported = self.formats.all().iter().any(|supported| {
            supported.cfFormat == format.cfFormat && supported.tymed & format.tymed != 0
        });
        if supported { S_OK } else { DV_E_FORMATETC }
    }

    fn GetCanonicalFormatEtc(&self, _input: *const FORMATETC, output: *mut FORMATETC) -> HRESULT {
        unsafe { (*output).ptd = std::ptr::null_mut() };
        DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        _format: *const FORMATETC,
        _medium: *const STGMEDIUM,
        _release: BOOL,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> WinResult<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&self.formats.all()) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> WinResult<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _connection: u32) -> WinResult<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// 讓檔案總管在背景貼上，下載期間視窗仍可操作。
impl IDataObjectAsyncCapability_Impl for VirtualFiles_Impl {
    fn SetAsyncMode(&self, _enabled: BOOL) -> WinResult<()> {
        Ok(())
    }

    fn GetAsyncMode(&self) -> WinResult<BOOL> {
        Ok(true.into())
    }

    fn StartOperation(&self, _reserved: Ref<IBindCtx>) -> WinResult<()> {
        self.in_operation.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn InOperation(&self) -> WinResult<BOOL> {
        Ok(self.in_operation.load(Ordering::Relaxed).into())
    }

    fn EndOperation(&self, _: HRESULT, _: Ref<IBindCtx>, _effects: u32) -> WinResult<()> {
        self.in_operation.store(false, Ordering::Relaxed);
        Ok(())
    }
}

/// 從 Mac 循序讀取的檔案。
#[implement(IStream)]
struct RemoteFile {
    runtime: Handle,
    size: u64,
    reader: Mutex<Reader>,
}

struct Reader {
    content: RecvStream,
    position: u64,
}

impl ISequentialStream_Impl for RemoteFile_Impl {
    fn Read(&self, buffer: *mut c_void, length: u32, read: *mut u32) -> HRESULT {
        let buffer = unsafe { slice::from_raw_parts_mut(buffer.cast::<u8>(), length as usize) };
        let mut reader = self.reader.lock().unwrap();
        let mut filled = 0;
        let result = self.runtime.block_on(async {
            while filled < buffer.len() {
                match reader.content.read(&mut buffer[filled..]).await? {
                    Some(count) => filled += count,
                    None => break,
                }
            }
            anyhow::Ok(())
        });
        reader.position += filled as u64;
        if !read.is_null() {
            unsafe { *read = filled as u32 };
        }
        if let Err(error) = result {
            eprintln!("檔案傳送中斷：{error:#}");
            return STG_E_READFAULT;
        }
        if filled == buffer.len() {
            S_OK
        } else if reader.position == self.size {
            S_FALSE
        } else {
            // 提早結束時回報錯誤，檔案總管才不會留下不完整的檔案。
            STG_E_READFAULT
        }
    }

    fn Write(&self, _data: *const c_void, _length: u32, _written: *mut u32) -> HRESULT {
        STG_E_INVALIDFUNCTION
    }
}

impl IStream_Impl for RemoteFile_Impl {
    fn Seek(&self, offset: i64, origin: STREAM_SEEK, position: *mut u64) -> WinResult<()> {
        // 只能循序讀取，但有些程式會先移動到目前的位置。
        let current = self.reader.lock().unwrap().position;
        let stays = match origin {
            STREAM_SEEK_SET => offset as u64 == current,
            STREAM_SEEK_CUR => offset == 0,
            _ => false,
        };
        if !stays {
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        if !position.is_null() {
            unsafe { *position = current };
        }
        Ok(())
    }

    fn SetSize(&self, _size: u64) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _flags: &STGC) -> WinResult<()> {
        Ok(())
    }

    fn Revert(&self) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn LockRegion(&self, _offset: u64, _length: u64, _kind: &LOCKTYPE) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _offset: u64, _length: u64, _kind: u32) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut STATSTG, _flags: &STATFLAG) -> WinResult<()> {
        unsafe {
            stat.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.size,
                ..Default::default()
            });
        }
        Ok(())
    }

    fn Clone(&self) -> WinResult<IStream> {
        Err(E_NOTIMPL.into())
    }
}

/// 產生 `FILEGROUPDESCRIPTORW`：檔案數量，接著是每個檔案的描述。
fn descriptors(entries: &[Entry]) -> Vec<u8> {
    let mut data = Vec::with_capacity(4 + size_of_val(entries));
    data.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for entry in entries {
        let size = entry.size.unwrap_or(0);
        let seconds = entry.modified.saturating_add(UNIX_EPOCH_IN_FILETIME);
        let time = seconds.saturating_mul(10_000_000);
        let attributes = if entry.size.is_some() {
            FILE_ATTRIBUTE_NORMAL
        } else {
            FILE_ATTRIBUTE_DIRECTORY
        };
        let flags = FD_ATTRIBUTES.0 | FD_FILESIZE.0 | FD_WRITESTIME.0 | FD_PROGRESSUI.0;
        let mut descriptor = FILEDESCRIPTORW {
            dwFlags: flags as u32 | FD_UNICODE.0 as u32,
            dwFileAttributes: attributes.0,
            ftLastWriteTime: FILETIME {
                dwLowDateTime: time as u32,
                dwHighDateTime: (time >> 32) as u32,
            },
            nFileSizeHigh: (size >> 32) as u32,
            nFileSizeLow: size as u32,
            ..Default::default()
        };
        let parts: Vec<String> = entry.path.iter().map(|part| windows_name(part)).collect();
        let name = parts.join("\\");
        // 最後一個字元保留給結尾的 0。
        let mut buffer = [0; 260];
        for (target, unit) in buffer[..259].iter_mut().zip(name.encode_utf16()) {
            *target = unit;
        }
        descriptor.cFileName = buffer;
        let bytes = unsafe {
            slice::from_raw_parts(
                (&raw const descriptor).cast::<u8>(),
                size_of::<FILEDESCRIPTORW>(),
            )
        };
        data.extend_from_slice(bytes);
    }
    data
}

/// 換掉 Windows 檔名不允許的字元與保留名稱。
fn windows_name(name: &str) -> String {
    let mut name: String = name
        .chars()
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1F' => '_',
            other => other,
        })
        .collect();
    if name.ends_with(['.', ' ']) {
        name.pop();
        name.push('_');
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|device| {
        stem.strip_prefix(device)
            .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']))
    });
    if numbered || ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) {
        name.insert(0, '_');
    }
    name
}

/// 配置剪貼簿使用的記憶體，所有權交給接收的一方。
pub fn global(data: &[u8]) -> WinResult<HGLOBAL> {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
        let target = GlobalLock(memory);
        if target.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        target
            .cast::<u8>()
            .copy_from_nonoverlapping(data.as_ptr(), data.len());
        let _ = GlobalUnlock(memory);
        Ok(memory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_names_that_windows_rejects() {
        for (name, expected) in [
            ("報告 v1.2.pdf", "報告 v1.2.pdf"),
            ("12:30 會議?.txt", "12_30 會議_.txt"),
            ("結尾.", "結尾_"),
            ("con.txt", "_con.txt"),
            ("COM1", "_COM1"),
            ("COMPANY", "COMPANY"),
        ] {
            assert_eq!(windows_name(name), expected);
        }
    }
}
