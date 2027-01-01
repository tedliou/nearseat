use std::{
    cell::RefCell,
    net::SocketAddr,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Error, Result};
use nearseat_protocol::{Pong, now_ns};
use tokio::sync::oneshot;
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            BLACK_BRUSH, GetMonitorInfoW, GetStockObject, HBRUSH, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MonitorFromWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_RETURN},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, w},
};

use crate::{
    decoder::{Decoder, Picture},
    network::{self, Frame},
    renderer::Renderer,
    stats::{Stats, Timing},
};

/// 顯示執行緒處理的事件。
pub enum Event {
    Frame(Frame),
    Clock { pong: Pong, received_ns: u64 },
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
    /// 進入全螢幕前的位置，視窗模式時是 `None`。
    restore: Option<WINDOWPLACEMENT>,
}

pub fn run(host: SocketAddr, limit: Option<Duration>) -> Result<()> {
    let (events, received) = mpsc::channel();
    let hwnd = create_window(events.clone())?;
    let (stop, stopped) = oneshot::channel();

    let network = thread::spawn({
        let events = events.clone();
        move || network::run(host, events, stopped)
    });
    let handle = hwnd.0 as usize;
    let display = thread::spawn(move || {
        let hwnd = HWND(handle as *mut _);
        let result = show(hwnd, received, limit);
        // 顯示執行緒結束時一併關閉視窗。使用者先關閉時視窗已經不存在，可以忽略錯誤。
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        result
    });

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        unsafe { DispatchMessageW(&message) };
    }
    let _ = events.send(Event::Closed);
    let _ = stop.send(());
    let result = display.join().expect("顯示執行緒異常結束");
    network.join().expect("網路執行緒異常結束");
    result
}

/// 解碼並顯示畫面，結束時印出統計。
fn show(hwnd: HWND, events: Receiver<Event>, limit: Option<Duration>) -> Result<()> {
    let mut renderer = Renderer::new(hwnd)?;
    let mut decoder = Decoder::new(renderer.device())?;
    let mut stats = Stats::default();
    let mut shown: Option<Picture> = None;
    let mut started = None;
    let mut titled = Instant::now();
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
                if counted {
                    stats.add(&Timing {
                        header: frame.header,
                        bytes: frame.data.len(),
                        received_ns: frame.received_ns,
                        presented_ns,
                    });
                }
                if titled.elapsed() > Duration::from_secs(1) {
                    titled = Instant::now();
                    if let Some(total) = stats.recent_total() {
                        let title = HSTRING::from(format!("Nearseat  {total:.0} ms"));
                        unsafe { SetWindowTextW(hwnd, &title)? };
                    }
                }
                if limit.is_some_and(|limit| started.elapsed() > limit) {
                    break Ok(());
                }
            }
            Event::Clock { pong, received_ns } => stats.clock.add(pong, received_ns),
            Event::Resized(width, height) => {
                renderer.resize((width, height))?;
                if let Some(picture) = &shown {
                    renderer.draw(picture)?;
                }
            }
            Event::Disconnected(error) => break Err(error),
            Event::Closed => break Ok(()),
        }
    };
    println!("{}", stats.summary());
    result
}

fn create_window(events: Sender<Event>) -> Result<HWND> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("Nearseat"),
            ..Default::default()
        };
        RegisterClassW(&class);
        WINDOW.set(Some(WindowState {
            events,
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
        WM_KEYDOWN | WM_SYSKEYDOWN
            if wparam.0 == usize::from(VK_RETURN.0)
                && is_down(VK_CONTROL.0)
                && is_down(VK_MENU.0) =>
        {
            // 第 30 位元表示按住不放的重複訊息。
            if lparam.0 & (1 << 30) == 0
                && let Err(error) = toggle_fullscreen(hwnd)
            {
                eprintln!("無法切換全螢幕：{error:#}");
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

fn is_down(key: u16) -> bool {
    unsafe { GetKeyState(key.into()) < 0 }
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
