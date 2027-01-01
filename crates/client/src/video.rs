//! 顯示 Mac 畫面的子視窗，以及負責解碼與繪製的執行緒。

use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Error, Result};
use nearseat_protocol::{Input, Pong, now_ns};
use tokio::sync::mpsc::UnboundedSender;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

use crate::{
    cursor,
    decoder::{Decoder, Picture},
    network::{Cursor, Frame},
    renderer::Renderer,
    stats::{Stats, Timing},
};

/// 由顯示執行緒送出，`wparam` 是新的游標。
const WM_CHANGE_CURSOR: u32 = WM_APP;

/// 顯示執行緒處理的事件。
pub enum Event {
    /// 新的連線，影像會從關鍵畫面重新開始。
    Started,
    Frame(Frame),
    Clock {
        pong: Pong,
        received_ns: u64,
    },
    Cursor(Cursor),
    Resized(u32, u32),
    Closed,
}

/// 顯示執行緒通知主視窗的事件。
pub enum Notice {
    /// 連線後的第一張畫面已經顯示。
    FirstFrame,
    /// 最近一秒的延遲，單位是毫秒。
    Latency(f64),
    /// 達到指定的測量時間。
    Measured,
    Failed(Error),
}

thread_local! {
    /// 只在視窗執行緒使用。
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

struct State {
    events: Sender<Event>,
    inputs: Option<UnboundedSender<Input>>,
    /// 畫面在視窗裡的位置，由顯示執行緒更新。
    picture: Arc<Mutex<Option<RECT>>>,
    cursor: HCURSOR,
    /// 按住的滑鼠按鍵數，大於 0 時持續接收視窗外的移動。
    buttons: u32,
}

pub struct Video {
    pub window: HWND,
    pub events: Sender<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Video {
    /// 在 `parent` 裡建立隱藏的子視窗。`limit` 是每次連線的測量時間。
    pub fn new(
        parent: HWND,
        limit: Option<Duration>,
        notify: impl Fn(Notice) + Send + 'static,
    ) -> Result<Self> {
        let (events, received) = mpsc::channel();
        let picture = Arc::new(Mutex::new(None));
        let window = unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hInstance: GetModuleHandleW(None)?.into(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: w!("NearseatVideo"),
                ..Default::default()
            };
            RegisterClassW(&class);
            STATE.set(Some(State {
                events: events.clone(),
                inputs: None,
                picture: picture.clone(),
                cursor: LoadCursorW(None, IDC_ARROW)?,
                buttons: 0,
            }));
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class.lpszClassName,
                None,
                WS_CHILD,
                0,
                0,
                16,
                16,
                Some(parent),
                None,
                Some(class.hInstance),
                None,
            )?
        };
        let handle = window.0 as usize;
        let thread = thread::spawn(move || {
            let window = HWND(handle as *mut _);
            if let Err(error) = show(window, &received, limit, &picture, &notify) {
                notify(Notice::Failed(error));
            }
        });
        Ok(Self {
            window,
            events,
            thread: Some(thread),
        })
    }

    /// 設定滑鼠輸入的目的地。`None` 表示目前沒有連線。
    pub fn set_inputs(&self, inputs: Option<UnboundedSender<Input>>) {
        with_state(|state| {
            state.inputs = inputs;
            state.buttons = 0;
        });
    }

    /// 視窗失去焦點時，Mac 會放開所有按鍵，這裡也要重新計算。
    pub fn release_buttons(&self) {
        with_state(|state| state.buttons = 0);
    }

    pub fn close(&mut self) {
        let _ = self.events.send(Event::Closed);
        if let Some(thread) = self.thread.take() {
            thread.join().expect("顯示執行緒異常結束");
        }
        STATE.take();
    }
}

/// 解碼並顯示畫面，直到程式結束。每次連線結束時印出統計。
fn show(
    window: HWND,
    events: &Receiver<Event>,
    limit: Option<Duration>,
    picture_area: &Mutex<Option<RECT>>,
    notify: &impl Fn(Notice),
) -> Result<()> {
    let mut renderer = Renderer::new(window)?;
    let mut decoder = Decoder::new(renderer.device())?;
    let mut stats = Stats::default();
    let mut shown: Option<Picture> = None;
    let mut started: Option<Instant> = None;
    let mut reported = Instant::now();
    let mut next = None;
    loop {
        let event = match next.take() {
            Some(event) => event,
            None => events.recv()?,
        };
        match event {
            Event::Started => {
                if started.take().is_some() {
                    println!("{}", stats.summary());
                }
                stats = Stats::default();
                decoder = Decoder::new(renderer.device())?;
            }
            Event::Frame(frame) => {
                let Some(picture) = decoder.decode(&frame.data)? else {
                    continue;
                };
                let first = started.is_none();
                let started = *started.get_or_insert_with(Instant::now);
                // 開頭一秒包含初始化，不列入統計。
                let counted = started.elapsed() > Duration::from_secs(1);

                // 每張畫面都要解碼，後面的畫面才能參考。已經有更新的畫面時就不顯示這一張。
                next = events.try_recv().ok();
                if !first && matches!(next, Some(Event::Frame(_))) {
                    if counted {
                        stats.skip(frame.data.len());
                    }
                    continue;
                }
                renderer.draw(&picture)?;
                let presented_ns = now_ns();
                shown = Some(picture);
                *picture_area.lock().unwrap() = renderer.picture_area();
                if first {
                    notify(Notice::FirstFrame);
                }
                if counted {
                    stats.add(&Timing {
                        header: frame.header,
                        bytes: frame.data.len(),
                        received_ns: frame.received_ns,
                        presented_ns,
                    });
                }
                if reported.elapsed() > Duration::from_secs(1)
                    && let Some(total) = stats.recent_total()
                {
                    reported = Instant::now();
                    notify(Notice::Latency(total));
                }
                if limit.is_some_and(|limit| started.elapsed() > limit) {
                    notify(Notice::Measured);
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
                unsafe { PostMessageW(Some(window), WM_CHANGE_CURSOR, WPARAM(handle), LPARAM(0))? };
            }
            Event::Closed => {
                if started.is_some() {
                    println!("{}", stats.summary());
                }
                return Ok(());
            }
        }
    }
}

fn with_state<T>(action: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with_borrow_mut(|state| state.as_mut().map(action))
}

extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_SIZE => {
            let size = lparam.0 as u32;
            with_state(|state| state.events.send(Event::Resized(size & 0xFFFF, size >> 16)));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            with_state(|state| state.move_mouse(lparam));
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            with_state(|state| state.press(button(message, wparam), true));
            // 拖曳到視窗外時也要收到移動與放開。
            unsafe { SetCapture(window) };
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
            with_state(|state| state.press(button(message, wparam), false));
            if with_state(|state| state.buttons) == Some(0) {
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
            with_state(|state| state.input(Input::Scroll { x, y }));
            LRESULT(0)
        }
        WM_SETCURSOR if lparam.0 as u32 & 0xFFFF == HTCLIENT => {
            if let Some(cursor) = with_state(|state| state.cursor) {
                unsafe { SetCursor(Some(cursor)) };
            }
            LRESULT(1)
        }
        WM_CHANGE_CURSOR => {
            let cursor = HCURSOR(wparam.0 as *mut _);
            let previous = with_state(|state| std::mem::replace(&mut state.cursor, cursor));
            unsafe {
                let mut position = POINT::default();
                // 只有滑鼠在畫面上時才立刻更換，其他位置由 WM_SETCURSOR 處理。
                if GetCursorPos(&mut position).is_ok() && WindowFromPoint(position) == window {
                    SetCursor(Some(cursor));
                }
                if let Some(previous) = previous {
                    // 系統內建的游標不會因此刪除。
                    let _ = DestroyCursor(previous);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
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

impl State {
    fn input(&self, input: Input) {
        if let Some(inputs) = &self.inputs {
            let _ = inputs.send(input);
        }
    }

    fn move_mouse(&self, lparam: LPARAM) {
        let Some(area) = *self.picture.lock().unwrap() else {
            return;
        };
        let scale = |value: i32, start: i32, end: i32| {
            let last = (end - start - 1).max(1);
            ((value - start).clamp(0, last) * 65535 / last) as u16
        };
        let (x, y) = (lparam.0 as i16, (lparam.0 >> 16) as i16);
        self.input(Input::Move {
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
        self.input(Input::Button { button, down });
    }
}
