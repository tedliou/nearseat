//! 同步 Windows 的剪貼簿。切換到 Nearseat 視窗時才把內容送到 Mac。

use std::{
    cell::RefCell,
    path::PathBuf,
    slice,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use nearseat_protocol::clipboard::{Content, MAX_INLINE_BYTES, Outbox};
use quinn::Connection;
use tokio::{runtime::Handle, sync::mpsc::UnboundedSender};
use windows::{
    Win32::{
        Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::*,
            LibraryLoader::GetModuleHandleW,
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{
                CF_DIB, CF_HDROP, CF_UNICODETEXT, OleInitialize, OleSetClipboard, OleUninitialize,
            },
        },
        UI::{
            Shell::{DragQueryFileW, HDROP},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use crate::{
    image,
    virtual_files::{self, global},
};

const WM_COMMAND_READY: u32 = WM_APP;
/// 密碼管理程式用這些格式要求不要記錄內容。
const PRIVATE_FORMATS: [PCWSTR; 2] = [
    w!("ExcludeClipboardContentFromMonitorProcessing"),
    w!("Clipboard Viewer Ignore"),
];

enum Command {
    /// 開始新的連線，之後送出的內容交給這個傳送端。
    Attach(UnboundedSender<Content>),
    /// 連線結束。
    Detach,
    /// 視窗取得焦點，送出改變過的內容。
    Send,
    Write(Content, Connection),
    Quit,
}

/// 專用執行緒的控制端。讀寫剪貼簿可能等待其他程式或網路，不能影響視窗與鍵盤攔截。
#[derive(Clone)]
pub struct Clipboard {
    commands: Sender<Command>,
    window: usize,
}

impl Clipboard {
    pub fn start(outbox: Arc<Outbox>, runtime: Handle) -> Result<(Self, JoinHandle<()>)> {
        let (commands, received) = mpsc::channel();
        let (ready, window) = mpsc::channel();
        let thread = thread::spawn(move || {
            let worker = Worker {
                window: HWND::default(),
                commands: received,
                outbox,
                copies: None,
                runtime,
                seen: 0,
                offered: None,
                png: unsafe { RegisterClipboardFormatW(w!("PNG")) },
            };
            run(worker, &ready);
        });
        let window = window.recv().context("剪貼簿執行緒沒有啟動")??;
        Ok((Self { commands, window }, thread))
    }

    pub fn attach(&self, copies: UnboundedSender<Content>) {
        self.command(Command::Attach(copies));
    }

    pub fn detach(&self) {
        self.command(Command::Detach);
    }

    pub fn send(&self) {
        self.command(Command::Send);
    }

    pub fn write(&self, content: Content, connection: Connection) {
        self.command(Command::Write(content, connection));
    }

    pub fn quit(&self) {
        self.command(Command::Quit);
    }

    fn command(&self, command: Command) {
        let _ = self.commands.send(command);
        let window = HWND(self.window as *mut _);
        let _ = unsafe { PostMessageW(Some(window), WM_COMMAND_READY, WPARAM(0), LPARAM(0)) };
    }
}

thread_local! {
    static WORKER: RefCell<Option<Worker>> = const { RefCell::new(None) };
}

struct Worker {
    window: HWND,
    commands: Receiver<Command>,
    outbox: Arc<Outbox>,
    copies: Option<UnboundedSender<Content>>,
    runtime: Handle,
    /// 最近一次送出或寫入時的剪貼簿編號。
    seen: u32,
    /// 放入 Mac 檔案時的剪貼簿編號。
    offered: Option<u32>,
    png: u32,
}

fn run(mut worker: Worker, ready: &Sender<Result<usize>>) {
    let window = unsafe { OleInitialize(None) }
        .map_err(Into::into)
        .and_then(|()| create_window());
    let window = match window {
        Ok(window) => window,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    worker.window = window;
    WORKER.set(Some(worker));
    let _ = ready.send(Ok(window.0 as usize));
    let mut message = MSG::default();
    // 其他程式貼上檔案時，也靠這個訊息迴圈處理要求。
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        unsafe { DispatchMessageW(&message) };
    }
    drop(WORKER.take());
    unsafe { OleUninitialize() };
}

fn create_window() -> Result<HWND> {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: w!("NearseatClipboard"),
            ..Default::default()
        };
        RegisterClassW(&class);
        Ok(CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            None,
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(class.hInstance),
            None,
        )?)
    }
}

extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message != WM_COMMAND_READY {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    // OLE 呼叫期間可能重新進入這裡，這時留給外層處理。
    WORKER.with(|worker| {
        let Ok(mut worker) = worker.try_borrow_mut() else {
            return;
        };
        let Some(worker) = worker.as_mut() else {
            return;
        };
        while let Ok(command) = worker.commands.try_recv() {
            if let Err(error) = worker.handle(command) {
                eprintln!("剪貼簿：{error:#}");
            }
        }
    });
    LRESULT(0)
}

impl Worker {
    fn handle(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Attach(copies) => self.copies = Some(copies),
            Command::Send => {
                let Some(copies) = self.copies.clone() else {
                    return Ok(());
                };
                let sequence = unsafe { GetClipboardSequenceNumber() };
                if sequence == self.seen {
                    return Ok(());
                }
                self.seen = sequence;
                self.outbox.clear();
                if let Some(content) = self.read(sequence)? {
                    let _ = copies.send(content);
                }
            }
            Command::Write(content, connection) => {
                self.write(content, connection)?;
                // 自己寫入的內容不必傳回去。
                self.seen = unsafe { GetClipboardSequenceNumber() };
            }
            Command::Quit => {
                self.detach()?;
                unsafe { PostQuitMessage(0) };
            }
            Command::Detach => self.detach()?,
        }
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        self.copies = None;
        // 無法再提供還沒貼上的檔案，所以從剪貼簿移除。文字與圖片會留著。
        // 編號改變表示剪貼簿已經是其他內容，不能清除。
        if self.offered.take() == Some(unsafe { GetClipboardSequenceNumber() }) {
            unsafe { OleSetClipboard(None)? };
        }
        Ok(())
    }

    fn read(&self, sequence: u32) -> Result<Option<Content>> {
        let has = |format: u32| unsafe { IsClipboardFormatAvailable(format) }.is_ok();
        let private = PRIVATE_FORMATS
            .iter()
            .any(|name| has(unsafe { RegisterClipboardFormatW(*name) }));
        if private {
            return Ok(None);
        }
        let opened = Opened::new(self.window)?;
        if has(CF_HDROP.0.into()) {
            let paths = opened.paths()?;
            // 列出資料夾內容可能很久，先讓其他程式可以使用剪貼簿。
            drop(opened);
            return Ok(Some(Content::Files(
                self.outbox.offer(sequence.into(), &paths)?,
            )));
        }
        if has(CF_UNICODETEXT.0.into()) {
            let text = opened.text()?;
            ensure!(text.len() <= MAX_INLINE_BYTES, "文字太長，沒有傳到 Mac");
            return Ok(Some(Content::Text(text)));
        }
        let png = if has(self.png) {
            opened.data(self.png)?
        } else if has(CF_DIB.0.into()) {
            let dib = opened.data(CF_DIB.0.into())?;
            drop(opened);
            image::dib_to_png(&dib)?
        } else {
            return Ok(None);
        };
        ensure!(png.len() <= MAX_INLINE_BYTES, "圖片太大，沒有傳到 Mac");
        Ok(Some(Content::Image(png)))
    }

    fn write(&mut self, content: Content, connection: Connection) -> Result<()> {
        match content {
            Content::Text(text) => {
                // Mac 的內容可能本來就有 CRLF，先統一再轉換。
                let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
                let units = text.encode_utf16().chain([0]);
                let bytes: Vec<u8> = units.flat_map(u16::to_le_bytes).collect();
                Opened::new(self.window)?.replace(&[(CF_UNICODETEXT.0.into(), &bytes)])
            }
            Content::Image(png) => {
                let dib = image::png_to_dib(&png)?;
                Opened::new(self.window)?.replace(&[(self.png, &png), (CF_DIB.0.into(), &dib)])
            }
            Content::Files(list) => {
                let files = virtual_files::create(list, connection, self.runtime.clone());
                unsafe { OleSetClipboard(&files)? };
                self.offered = Some(unsafe { GetClipboardSequenceNumber() });
                Ok(())
            }
        }
    }
}

/// 讀取目前的文字，用來貼到連線與配對畫面。
pub fn read_text(window: HWND) -> Result<String> {
    Opened::new(window)?.text()
}

/// 開啟中的剪貼簿，捨棄時關閉。
struct Opened;

impl Opened {
    fn new(window: HWND) -> Result<Self> {
        let mut attempts = 0;
        loop {
            match unsafe { OpenClipboard(Some(window)) } {
                Ok(()) => return Ok(Self),
                // 其他程式正在使用，通常很快就會釋放。
                Err(_) if attempts < 20 => {
                    attempts += 1;
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error).context("其他程式正在使用剪貼簿"),
            }
        }
    }

    fn data(&self, format: u32) -> Result<Vec<u8>> {
        unsafe {
            let memory = HGLOBAL(GetClipboardData(format)?.0);
            let source = GlobalLock(memory);
            ensure!(!source.is_null(), "無法讀取剪貼簿");
            let data = slice::from_raw_parts(source.cast::<u8>(), GlobalSize(memory)).to_vec();
            let _ = GlobalUnlock(memory);
            Ok(data)
        }
    }

    fn text(&self) -> Result<String> {
        let bytes = self.data(CF_UNICODETEXT.0.into())?;
        let (units, _) = bytes.as_chunks::<2>();
        let units = units.iter().map(|unit| u16::from_le_bytes(*unit));
        let units: Vec<u16> = units.take_while(|unit| *unit != 0).collect();
        Ok(String::from_utf16_lossy(&units).replace("\r\n", "\n"))
    }

    fn paths(&self) -> Result<Vec<PathBuf>> {
        unsafe {
            let drop = HDROP(GetClipboardData(CF_HDROP.0.into())?.0);
            let count = DragQueryFileW(drop, u32::MAX, None);
            let path = |index| {
                let mut buffer = vec![0; DragQueryFileW(drop, index, None) as usize + 1];
                let length = DragQueryFileW(drop, index, Some(&mut buffer)) as usize;
                let path = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(
                    &buffer[..length],
                );
                PathBuf::from(path)
            };
            Ok((0..count).map(path).collect())
        }
    }

    fn replace(&self, formats: &[(u32, &[u8])]) -> Result<()> {
        unsafe {
            EmptyClipboard()?;
            for (format, data) in formats {
                SetClipboardData(*format, Some(HANDLE(global(data)?.0)))?;
            }
        }
        Ok(())
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}
