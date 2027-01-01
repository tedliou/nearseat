use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Error, Result};
use nearseat_protocol::{
    Input, Pong,
    clipboard::{Outbox, Progress},
    now_ns,
};
use tokio::{
    runtime::Runtime,
    sync::mpsc::{UnboundedSender, unbounded_channel},
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            BLACK_BRUSH, GetMonitorInfoW, GetStockObject, HBRUSH, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MonitorFromWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, w},
};

use crate::{
    clipboard::Clipboard,
    cursor,
    decoder::{Decoder, Picture},
    keyboard,
    network::{Cursor, Frame, Link},
    renderer::Renderer,
    stats::{Stats, Timing},
};

/// 由鍵盤攔截程序送出。
pub const WM_TOGGLE_FULLSCREEN: u32 = WM_APP;
/// 由顯示執行緒送出，`wparam` 是新的游標。
const WM_CHANGE_CURSOR: u32 = WM_APP + 1;

/// 顯示執行緒處理的事件。
pub enum Event {
    Frame(Frame),
    Clock { pong: Pong, received_ns: u64 },
    Cursor(Cursor),
    Transfer(Progress),
    Resized(u32, u32),
    Disconnected(Error),
    Closed,
}

thread_local! {
    /// 視窗程序所需的狀態，只在視窗執行緒使用。
    static WINDOW: RefCell<Option<WindowState>> = const { RefCell::new(None) };
}

struct WindowState {
    events: Sender<Event>,
    inputs: UnboundedSender<Input>,
    clipboard: Clipboard,
    /// 畫面在視窗裡的位置，由顯示執行緒更新。
    picture: Arc<Mutex<Option<RECT>>>,
    cursor: HCURSOR,
    /// 按住的滑鼠按鍵數，大於 0 時持續接收視窗外的移動。
    buttons: u32,
    /// 進入全螢幕前的位置，視窗模式時是 `None`。
    restore: Option<WINDOWPLACEMENT>,
}

pub fn run(runtime: &Runtime, link: Link, limit: Option<Duration>) -> Result<()> {
    let (events, received) = mpsc::channel();
    let (inputs, typed) = unbounded_channel();
    let picture = Arc::new(Mutex::new(None));
    let outbox = Arc::new(Outbox::default());
    let (copies, copied) = unbounded_channel();
    let (clipboard, clipboard_thread) =
        Clipboard::start(outbox.clone(), copies, runtime.handle().clone())?;
    let hwnd = create_window(
        events.clone(),
        inputs.clone(),
        clipboard.clone(),
        picture.clone(),
    )?;
    keyboard::install(hwnd, inputs.clone())?;

    let mut network =
        runtime.spawn(link.run(events.clone(), typed, copied, clipboard.clone(), outbox));
    let handle = hwnd.0 as usize;
    let display = thread::spawn(move || {
        let hwnd = HWND(handle as *mut _);
        let result = show(hwnd, &received, limit, &picture);
        // 顯示執行緒結束時一併關閉視窗。使用者先關閉時視窗已經不存在，可以忽略錯誤。
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        result
    });

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        unsafe { DispatchMessageW(&message) };
    }
    let _ = events.send(Event::Closed);
    let result = display.join().expect("顯示執行緒異常結束");
    clipboard.quit();
    clipboard_thread.join().expect("剪貼簿執行緒異常結束");
    // 捨棄所有輸入的傳送端，網路工作會正常關閉連線。
    drop(inputs);
    WINDOW.take();
    keyboard::uninstall();
    runtime.block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut network).await;
    });
    result
}

/// 解碼並顯示畫面，結束時印出統計。
fn show(
    hwnd: HWND,
    events: &Receiver<Event>,
    limit: Option<Duration>,
    picture_area: &Mutex<Option<RECT>>,
) -> Result<()> {
    let mut renderer = Renderer::new(hwnd)?;
    let mut decoder = Decoder::new(renderer.device())?;
    let mut stats = Stats::default();
    let mut shown: Option<Picture> = None;
    let mut started = None;
    let mut title = Title::new(hwnd);
    let mut next = None;

    let result = loop {
        let event = match next.take() {
            Some(event) => event,
            None => events.recv()?,
        };
        match event {
            Event::Frame(frame) => {
                let Some(picture) = decoder.decode(&frame.data)? else {
                    continue;
                };
                let started = *started.get_or_insert_with(Instant::now);
                // 開頭一秒包含初始化，不列入統計。
                let counted = started.elapsed() > Duration::from_secs(1);

                // 每張畫面都要解碼，後面的畫面才能參考。已經有更新的畫面時就不顯示這一張。
                next = events.try_recv().ok();
                if matches!(next, Some(Event::Frame(_))) {
                    if counted {
                        stats.skip(frame.data.len());
                    }
                    continue;
                }
                renderer.draw(&picture)?;
                let presented_ns = now_ns();
                shown = Some(picture);
                *picture_area.lock().unwrap() = renderer.picture_area();
                if counted {
                    stats.add(&Timing {
                        header: frame.header,
                        bytes: frame.data.len(),
                        received_ns: frame.received_ns,
                        presented_ns,
                    });
                }
                title.refresh(&stats);
                if limit.is_some_and(|limit| started.elapsed() > limit) {
                    break Ok(());
                }
            }
            Event::Clock { pong, received_ns } => stats.clock.add(pong, received_ns),
            Event::Resized(width, height) => {
                renderer.resize((width, height))?;
                if let Some(picture) = &shown {
                    renderer.draw(picture)?;
                    *picture_area.lock().unwrap() = renderer.picture_area();
                }
            }
            Event::Cursor(shape) => {
                let handle = cursor::create(&shape)?.0 as usize;
                unsafe { PostMessageW(Some(hwnd), WM_CHANGE_CURSOR, WPARAM(handle), LPARAM(0))? };
            }
            Event::Transfer(progress) => title.transfer(progress, &stats),
            Event::Disconnected(error) => break Err(error),
            Event::Closed => break Ok(()),
        }
    };
    println!("{}", stats.summary());
    result
}

/// 標題列顯示延遲與檔案傳送進度。
struct Title {
    hwnd: HWND,
    updated: Instant,
    /// 檔案傳送的百分比與更新時間。
    transfer: Option<(u64, Instant)>,
}

impl Title {
    fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            updated: Instant::now(),
            transfer: None,
        }
    }

    fn refresh(&mut self, stats: &Stats) {
        if self.updated.elapsed() > Duration::from_secs(1) {
            self.show(stats);
        }
    }

    fn transfer(&mut self, progress: Progress, stats: &Stats) {
        let percent = progress.sent * 100 / progress.total.max(1);
        if self.transfer.is_none_or(|(shown, _)| shown != percent) {
            self.transfer = Some((percent, Instant::now()));
            self.show(stats);
        }
    }

    fn show(&mut self, stats: &Stats) {
        self.updated = Instant::now();
        // 完成或停止後再顯示幾秒。
        self.transfer
            .take_if(|(_, time)| time.elapsed() > Duration::from_secs(4));
        let mut title = String::from("Nearseat");
        if let Some(total) = stats.recent_total() {
            title += &format!("  {total:.0} ms");
        }
        match self.transfer {
            Some((100.., _)) => title += "  檔案已傳到 Mac",
            Some((percent, _)) => title += &format!("  正在傳到 Mac {percent}%"),
            None => {}
        }
        let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(title)) };
    }
}

fn create_window(
    events: Sender<Event>,
    inputs: UnboundedSender<Input>,
    clipboard: Clipboard,
    picture: Arc<Mutex<Option<RECT>>>,
) -> Result<HWND> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            hInstance: instance,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("Nearseat"),
            ..Default::default()
        };
        RegisterClassW(&class);
        WINDOW.set(Some(WindowState {
            events,
            inputs,
            clipboard,
            picture,
            cursor: LoadCursorW(None, IDC_ARROW)?,
            buttons: 0,
            restore: None,
        }));
        Ok(CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            w!("Nearseat"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1600,
            940,
            None,
            None,
            Some(instance),
            None,
        )?)
    }
}

extern "system" fn window_procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_SIZE => {
            let size = lparam.0 as u32;
            WINDOW.with_borrow(|window| {
                if let Some(window) = window {
                    let _ = window
                        .events
                        .send(Event::Resized(size & 0xFFFF, size >> 16));
                }
            });
            LRESULT(0)
        }
        WM_TOGGLE_FULLSCREEN => {
            if let Err(error) = toggle_fullscreen(hwnd) {
                eprintln!("無法切換全螢幕：{error:#}");
            }
            LRESULT(0)
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            keyboard::set_focused(message == WM_SETFOCUS);
            // 失去焦點時 Mac 會放開所有按鍵，這裡也要重新計算。
            with_window(|window| {
                window.buttons = 0;
                if message == WM_SETFOCUS {
                    window.clipboard.send();
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            with_window(|window| window.move_mouse(lparam));
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            with_window(|window| window.press(button(message, wparam), true));
            // 拖曳到視窗外時也要收到移動與放開。
            unsafe { SetCapture(hwnd) };
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
            with_window(|window| window.press(button(message, wparam), false));
            if with_window(|window| window.buttons) == Some(0) {
                let _ = unsafe { ReleaseCapture() };
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = i32::from((wparam.0 >> 16) as i16);
            let (x, y) = if message == WM_MOUSEWHEEL {
                (0, delta)
            } else {
                (delta, 0)
            };
            with_window(|window| window.inputs.send(Input::Scroll { x, y }));
            LRESULT(0)
        }
        WM_SETCURSOR if lparam.0 as u32 & 0xFFFF == HTCLIENT => {
            if let Some(cursor) = with_window(|window| window.cursor) {
                unsafe { SetCursor(Some(cursor)) };
            }
            LRESULT(1)
        }
        WM_CHANGE_CURSOR => {
            let cursor = HCURSOR(wparam.0 as *mut _);
            let previous = with_window(|window| std::mem::replace(&mut window.cursor, cursor));
            unsafe {
                let mut position = POINT::default();
                // 只有滑鼠在視窗內容上時才立刻更換，其他位置由 WM_SETCURSOR 處理。
                if GetCursorPos(&mut position).is_ok() && WindowFromPoint(position) == hwnd {
                    PostMessageW(
                        Some(hwnd),
                        WM_SETCURSOR,
                        WPARAM(hwnd.0 as usize),
                        LPARAM(HTCLIENT as isize),
                    )
                    .ok();
                }
                if let Some(previous) = previous {
                    // 系統內建的游標不會因此刪除。
                    let _ = DestroyCursor(previous);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// 視窗關閉後回傳 `None`。
fn with_window<T>(action: impl FnOnce(&mut WindowState) -> T) -> Option<T> {
    WINDOW.with_borrow_mut(|window| window.as_mut().map(action))
}

fn button(message: u32, wparam: WPARAM) -> u8 {
    match message {
        WM_LBUTTONDOWN | WM_LBUTTONUP => 0,
        WM_RBUTTONDOWN | WM_RBUTTONUP => 1,
        WM_MBUTTONDOWN | WM_MBUTTONUP => 2,
        // 側鍵的編號是 1 和 2。
        _ => 2 + (wparam.0 >> 16) as u8,
    }
}

impl WindowState {
    fn move_mouse(&self, lparam: LPARAM) {
        let Some(area) = *self.picture.lock().unwrap() else {
            return;
        };
        let scale = |value: i32, start: i32, end: i32| {
            let last = (end - start - 1).max(1);
            ((value - start).clamp(0, last) * 65535 / last) as u16
        };
        let (x, y) = (lparam.0 as i16, (lparam.0 >> 16) as i16);
        let _ = self.inputs.send(Input::Move {
            x: scale(x.into(), area.left, area.right),
            y: scale(y.into(), area.top, area.bottom),
        });
    }

    fn press(&mut self, button: u8, down: bool) {
        self.buttons = if down {
            self.buttons + 1
        } else {
            self.buttons.saturating_sub(1)
        };
        let _ = self.inputs.send(Input::Button { button, down });
    }
}

fn toggle_fullscreen(hwnd: HWND) -> Result<()> {
    // 改變視窗大小會立刻觸發 WM_SIZE，所以先取出狀態，不在借用期間呼叫系統。
    let restore = WINDOW.with_borrow_mut(|window| window.as_mut().and_then(|w| w.restore.take()));
    unsafe {
        if let Some(placement) = restore {
            SetWindowLongPtrW(
                hwnd,
                GWL_STYLE,
                (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize,
            );
            SetWindowPlacement(hwnd, &placement)?;
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
            )?;
            return Ok(());
        }
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        GetWindowPlacement(hwnd, &mut placement)?;
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .ok()?;
        WINDOW.with_borrow_mut(|window| {
            if let Some(window) = window {
                window.restore = Some(placement);
            }
        });
        let RECT {
            left,
            top,
            right,
            bottom,
        } = monitor.rcMonitor;
        SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            left,
            top,
            right - left,
            bottom - top,
            SWP_FRAMECHANGED,
        )?;
    }
    Ok(())
}
