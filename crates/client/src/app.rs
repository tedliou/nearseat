//! 主視窗：標題列、連線與配對畫面，以及連線的流程。

use std::{
    cell::RefCell,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

use anyhow::{Error, Result};
use nearseat_protocol::{
    Input, PORT,
    clipboard::{Outbox, Progress},
    identity::{Identity, Peer},
    pairing::WRONG_PIN,
};
use quinn::Endpoint;
use tokio::{
    runtime::Runtime,
    sync::{
        mpsc::{UnboundedSender, unbounded_channel},
        oneshot,
    },
    task::AbortHandle,
    time::sleep,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{Dwm::DwmExtendFrameIntoClientArea, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{MARGINS, WM_MOUSELEAVE},
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

use crate::{
    audio::Audio,
    clipboard::Clipboard,
    discovery::{self, Mac},
    format::last_connected,
    keyboard,
    network::{self, Link, Local, Rejected},
    overlay::{Overlay, Placement, WM_OVERLAY_CLICK},
    screens::*,
    ui::{Area, TITLE_BAR, Text, Toolkit},
    video::{self, Video},
};

/// 由鍵盤攔截程序送出。
pub const WM_TOGGLE_FULLSCREEN: u32 = WM_APP;
/// 有新的 [`Message`]。
const WM_MESSAGE: u32 = WM_APP + 2;
/// 視窗大小或位置改變後重新排列。
const WM_LAYOUT: u32 = WM_APP + 3;
/// 視窗開始或停止使用。
const WM_FOCUS_CHANGED: u32 = WM_APP + 4;

const SMALL_SIZE: (f32, f32) = (720.0, 500.0);
const HINT_TIMER: usize = 1;
const HINT_TIME: u32 = 3000;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const TRANSFER_TIMER: usize = 2;
const TRANSFER_DONE_TIME: u32 = 4000;
pub const PIN_LENGTH: usize = 6;
const MAX_ROWS: usize = 5;

/// 背景工作送給主視窗的事件。
enum Message {
    Discovered,
    AskPin {
        attempt: u64,
        name: String,
        reply: oneshot::Sender<String>,
    },
    Connected {
        attempt: u64,
        name: String,
        inputs: UnboundedSender<Input>,
    },
    /// 連線結束，或是無法連線。
    Ended {
        attempt: u64,
        error: Error,
    },
    Transfer(Progress),
    Video(video::Notice),
}

/// 讓背景工作把事件送到視窗執行緒。
#[derive(Clone)]
struct Mailbox {
    sender: Sender<Message>,
    window: usize,
}

impl Mailbox {
    fn post(&self, message: Message) {
        let _ = self.sender.send(message);
        let window = HWND(self.window as *mut _);
        let _ = unsafe { PostMessageW(Some(window), WM_MESSAGE, WPARAM(0), LPARAM(0)) };
    }
}

/// 要連線的 Mac。
#[derive(Clone, Debug)]
pub struct Target {
    pub name: String,
    address: SocketAddr,
    /// 在區域網路公告的代號，位址改變時用來找到同一台。
    id: Option<String>,
}

enum Screen {
    Connecting,
    Picker {
        /// 上一次連線失敗的原因。
        notice: Option<String>,
    },
    Pairing {
        name: String,
        error: Option<String>,
        /// 送出後是 `None`，等待 Mac 確認。
        reply: Option<oneshot::Sender<String>>,
    },
    Session {
        name: String,
        latency: Option<f64>,
        reconnecting: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Minimize,
    Maximize,
    Close,
    ToggleFullscreen,
    ToggleSound,
    Disconnect,
    ChooseOther,
    Connect(usize),
    ConnectAddress,
    SubmitPin,
    CancelPairing,
    CancelTransfer,
    FocusInput,
}

/// 選擇畫面的一列。
pub struct Row {
    pub target: Target,
    pub detail: String,
    pub label: &'static str,
    pub primary: bool,
}

struct App {
    window: HWND,
    toolkit: Toolkit,
    runtime: Arc<Runtime>,
    identity: Arc<Identity>,
    endpoint: Endpoint,
    mailbox: Mailbox,
    messages: Receiver<Message>,
    clipboard: Clipboard,
    audio: Audio,
    outbox: Arc<Outbox>,
    video: Video,
    screen: Screen,
    target: Option<Target>,
    /// 每次連線的編號，用來忽略已經放棄的連線送來的事件。
    attempt: u64,
    task: Option<AbortHandle>,
    inputs: Option<UnboundedSender<Input>>,
    /// IP 位址或 PIN 的輸入內容。
    input: String,
    /// 配對失敗後重新連線，新的號碼畫面要顯示的訊息。
    pin_error: Option<String>,
    targets: Vec<(Area, Action)>,
    pointer: Option<(f32, f32)>,
    pressed: Option<Action>,
    focus: Option<usize>,
    active: bool,
    /// 進入全螢幕前的位置，視窗模式時是 `None`。
    restore: Option<WINDOWPLACEMENT>,
    cover: Overlay<Action>,
    hint: Overlay<Action>,
    toast: Overlay<Action>,
    transfer: Option<Transfer>,
    failure: Option<Error>,
}

/// 正在傳到 Mac 的檔案。
pub struct Transfer {
    pub progress: Progress,
    pub started: Instant,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// 開啟主視窗，直到使用者關閉。`address` 是指定的 Mac，`limit` 是測量時間。
pub fn run(address: Option<IpAddr>, limit: Option<Duration>) -> Result<()> {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    let runtime = Arc::new(Runtime::new()?);
    let identity = Arc::new(Identity::load()?);
    let endpoint = {
        let _guard = runtime.enter();
        network::endpoint(&identity)?
    };
    let outbox = Arc::new(Outbox::default());
    let (clipboard, clipboard_thread) = Clipboard::start(outbox.clone(), runtime.handle().clone())?;

    let (audio, audio_thread) = Audio::start();

    let window = create_window()?;
    let (sender, messages) = mpsc::channel();
    let mailbox = Mailbox {
        sender,
        window: window.0 as usize,
    };
    let video = Video::new(window, limit, {
        let mailbox = mailbox.clone();
        move |notice| mailbox.post(Message::Video(notice))
    })?;
    keyboard::install(window)?;
    APP.set(Some(App {
        window,
        toolkit: Toolkit::new()?,
        runtime: runtime.clone(),
        identity,
        endpoint: endpoint.clone(),
        mailbox: mailbox.clone(),
        messages,
        clipboard: clipboard.clone(),
        audio,
        outbox,
        video,
        screen: Screen::Picker { notice: None },
        target: None,
        attempt: 0,
        task: None,
        inputs: None,
        input: String::new(),
        pin_error: None,
        targets: Vec::new(),
        pointer: None,
        pressed: None,
        focus: None,
        active: false,
        restore: None,
        cover: Overlay::new(window)?,
        hint: Overlay::new(window)?,
        toast: Overlay::new(window)?,
        transfer: None,
        failure: None,
    }));
    // 找不到探索服務時仍然可以輸入 IP 連線。
    if let Err(error) = discovery::start(move || mailbox.post(Message::Discovered)) {
        eprintln!("{error:#}");
    }
    with_app(|app| {
        let last = app.identity.peers().first().and_then(Target::of_peer);
        match address.map(Target::of_address).or(last) {
            Some(target) => app.connect(target),
            None => app.show_picker(None),
        }
    });
    let _ = unsafe { ShowWindow(window, SW_SHOWNORMAL) };

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    let failure = APP.take().and_then(|mut app| {
        app.stop();
        app.video.close();
        app.failure
    });
    clipboard.quit();
    clipboard_thread.join().expect("剪貼簿執行緒異常結束");
    // 等關閉訊息送出，Mac 才會立刻停止擷取。
    runtime.block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
    });
    // 網路工作也持有聲音的控制端，要先結束才能等待執行緒。
    drop(runtime);
    audio_thread.join().expect("聲音執行緒異常結束");
    failure.map_or(Ok(()), Err)
}

/// 系統函式可能在處理中再次呼叫視窗程序，這時 App 已經借出，回傳 `None`。
fn with_app<T>(action: impl FnOnce(&mut App) -> T) -> Option<T> {
    APP.with(|app| app.try_borrow_mut().ok()?.as_mut().map(action))
}

impl Target {
    fn of_address(address: IpAddr) -> Self {
        Self {
            name: address.to_string(),
            address: SocketAddr::new(address, PORT),
            id: None,
        }
    }

    fn of_peer(peer: &Peer) -> Option<Self> {
        Some(Self {
            name: peer.name.clone(),
            address: SocketAddr::new(peer.address?, PORT),
            id: Some(peer.fingerprint.short_id()),
        })
    }
}

impl App {
    fn connect(&mut self, target: Target) {
        self.start(target, false);
        self.show(Screen::Connecting);
    }

    /// 在背景連線。`retry` 表示連線中斷，會一直嘗試到使用者取消。
    fn start(&mut self, target: Target, retry: bool) {
        self.stop();
        self.attempt += 1;
        self.target = Some(target.clone());
        let attempt = self.attempt;
        let (endpoint, identity) = (self.endpoint.clone(), self.identity.clone());
        let (mailbox, video) = (self.mailbox.clone(), self.video.events.clone());
        let (clipboard, outbox) = (self.clipboard.clone(), self.outbox.clone());
        let audio = self.audio.clone();
        let task = self.runtime.spawn(async move {
            let ask_pin = |name: &str| {
                let (reply, pin) = oneshot::channel();
                let name = name.to_owned();
                mailbox.post(Message::AskPin {
                    attempt,
                    name,
                    reply,
                });
                pin
            };
            let link = loop {
                match open(&endpoint, &identity, &target, ask_pin).await {
                    Err(error) if retry && !error.is::<Rejected>() => {
                        sleep(Duration::from_secs(1)).await;
                    }
                    result => break result,
                }
            };
            let error = match link {
                Ok(link) => {
                    let (inputs, typed) = unbounded_channel();
                    let (copies, copied) = unbounded_channel();
                    clipboard.attach(copies);
                    let _ = video.send(video::Event::Started);
                    mailbox.post(Message::Connected {
                        attempt,
                        name: link.name.clone(),
                        inputs,
                    });
                    let local = Local {
                        video,
                        inputs: typed,
                        copies: copied,
                        clipboard,
                        audio,
                        outbox,
                    };
                    let transfers = mailbox.clone();
                    let posted = Arc::new(Mutex::new(None::<Instant>));
                    let progress = move |progress: Progress| {
                        let mut posted = posted.lock().unwrap();
                        let recent = posted.is_some_and(|time| time.elapsed() < PROGRESS_INTERVAL);
                        // 每秒可能有數千次進度，全部處理會讓視窗來不及回應。
                        if !recent || progress.sent >= progress.total {
                            *posted = Some(Instant::now());
                            transfers.post(Message::Transfer(progress));
                        }
                    };
                    link.run(local, progress).await
                }
                Err(error) => error,
            };
            mailbox.post(Message::Ended { attempt, error });
        });
        self.task = Some(task.abort_handle());
    }

    /// 放棄目前的連線。
    fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.set_inputs(None);
        self.clipboard.detach();
        self.transfer = None;
        self.toast.hide();
    }

    fn set_inputs(&mut self, inputs: Option<UnboundedSender<Input>>) {
        self.video.set_inputs(inputs.clone());
        keyboard::set_target(inputs.clone().filter(|_| self.active));
        self.inputs = inputs;
    }

    fn receive(&mut self, message: Message) {
        match message {
            Message::Discovered => self.repaint(),
            Message::AskPin {
                attempt,
                name,
                reply,
            } if attempt == self.attempt => {
                self.input.clear();
                let error = self.pin_error.take();
                self.show(Screen::Pairing {
                    name,
                    error,
                    reply: Some(reply),
                });
            }
            Message::Connected {
                attempt,
                name,
                inputs,
            } if attempt == self.attempt => {
                if let Some(target) = &mut self.target {
                    target.name.clone_from(&name);
                }
                self.set_inputs(Some(inputs));
                if self.active {
                    self.clipboard.send();
                }
                // 收到第一張畫面後才切換，避免出現黑色畫面。
                if let Screen::Connecting = &self.screen {
                    self.repaint();
                }
            }
            Message::Ended { attempt, error } if attempt == self.attempt => self.ended(&error),
            Message::AskPin { .. } | Message::Connected { .. } | Message::Ended { .. } => {}
            Message::Transfer(progress) => self.transferred(progress),
            Message::Video(notice) => self.video_notice(notice),
        }
    }

    fn ended(&mut self, error: &Error) {
        eprintln!("連線結束：{error:#}");
        self.stop();
        let Some(target) = self.target.clone() else {
            return self.show_picker(None);
        };
        let rejected = error.downcast_ref::<Rejected>();
        if let Some(Rejected(reason)) = rejected {
            if reason == WRONG_PIN {
                // 每次連線只能輸入一次，重新連線後 Mac 會顯示新的號碼。
                self.pin_error = Some("號碼不正確。Mac 已經顯示新的號碼。".into());
                self.start(target, false);
                return;
            }
            let reason = reason.clone();
            return self.show_picker(Some(reason));
        }
        if let Screen::Session { reconnecting, .. } = &mut self.screen {
            *reconnecting = true;
            self.start(target, true);
            self.layout();
            return;
        }
        let notice = format!(
            "連不上 {}。請確認 Mac 已經開機並登入，而且兩台電腦在同一個網路。",
            target.name
        );
        self.show_picker(Some(notice));
    }

    fn video_notice(&mut self, notice: video::Notice) {
        match notice {
            video::Notice::FirstFrame => {
                let name = self.target.as_ref().map(|target| target.name.clone());
                let name = name.unwrap_or_default();
                if self.inputs.is_some() {
                    self.show(Screen::Session {
                        name,
                        latency: None,
                        reconnecting: false,
                    });
                }
            }
            video::Notice::Latency(milliseconds) => {
                if let Screen::Session { latency, .. } = &mut self.screen {
                    *latency = Some(milliseconds);
                    self.repaint();
                }
            }
            video::Notice::Measured => self.close(),
            video::Notice::Failed(error) => {
                self.failure = Some(error);
                self.close();
            }
        }
    }

    fn close(&self) {
        let _ = unsafe { PostMessageW(Some(self.window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }

    fn show_picker(&mut self, notice: Option<String>) {
        self.stop();
        self.input.clear();
        self.pin_error = None;
        self.show(Screen::Picker { notice });
    }

    /// 切換畫面。從小視窗進入操作畫面，或反過來時會調整視窗大小。
    fn show(&mut self, screen: Screen) {
        let was_session = matches!(self.screen, Screen::Session { .. });
        let is_session = matches!(screen, Screen::Session { .. });
        self.screen = screen;
        self.focus = None;
        self.pressed = None;
        if was_session && !is_session && self.restore.is_some() {
            self.toggle_fullscreen();
        }
        unsafe {
            let show = if is_session { SW_SHOWNA } else { SW_HIDE };
            let _ = ShowWindow(self.video.window, show);
            if !is_session {
                // 最大化的視窗要先還原才能改變大小。
                if IsZoomed(self.window).as_bool() {
                    let _ = ShowWindow(self.window, SW_RESTORE);
                }
                self.resize(SMALL_SIZE.0, self.small_height());
            } else if !was_session {
                let (width, height) = self.session_size();
                self.resize(width, height);
            }
        }
        self.layout();
    }

    fn small_height(&self) -> f32 {
        match &self.screen {
            Screen::Picker { notice } => {
                let notice = self.notice_height(notice.as_deref());
                let notice = if notice > 0.0 { notice + 56.0 } else { 0.0 };
                TITLE_BAR + 64.0 + notice + 68.0 * self.rows().len().max(1) as f32 + 148.0
            }
            _ => SMALL_SIZE.1,
        }
    }

    fn notice_height(&self, notice: Option<&str>) -> f32 {
        let height =
            notice.map(|notice| self.toolkit.text_height(notice, NOTICE_WIDTH, Text::BODY));
        height.and_then(Result::ok).unwrap_or(0.0)
    }

    /// 操作畫面的大小，維持 16:9 並留在螢幕範圍內。
    fn session_size(&self) -> (f32, f32) {
        let scale = self.scale();
        let area = self.monitor().rcWork;
        let available = (area.right - area.left) as f32 / scale * 0.9;
        let tall = ((area.bottom - area.top) as f32 / scale * 0.95 - TITLE_BAR) * 16.0 / 9.0;
        let width = available.min(tall).min(1600.0).floor();
        (width, (width * 9.0 / 16.0).round() + TITLE_BAR)
    }

    /// 調整大小並在螢幕中央顯示。
    fn resize(&self, width: f32, height: f32) {
        let scale = self.scale();
        let (width, height) = ((width * scale) as i32, (height * scale) as i32);
        let area = self.monitor().rcWork;
        let x = (area.left + area.right - width) / 2;
        let y = (area.top + area.bottom - height) / 2;
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        let _ = unsafe { SetWindowPos(self.window, None, x, y, width, height, flags) };
    }

    fn monitor(&self) -> MONITORINFO {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let monitor = MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST);
            let _ = GetMonitorInfoW(monitor, &mut info);
        }
        info
    }

    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.window) as f32 / 96.0 }
    }

    /// 標題列的高度，單位是螢幕像素。全螢幕時沒有標題列。
    fn bar_height(&self) -> i32 {
        if self.restore.is_some() {
            0
        } else {
            (TITLE_BAR * self.scale()).round() as i32
        }
    }

    /// 重新排列影像與疊加視窗。
    fn layout(&mut self) {
        let client = client_size(self.window);
        let bar = self.bar_height();
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        let height = (client.1 - bar).max(0);
        let _ = unsafe { SetWindowPos(self.video.window, None, 0, bar, client.0, height, flags) };
        if let Err(error) = self.update_overlays() {
            eprintln!("無法顯示提示：{error:#}");
        }
        self.repaint();
    }

    fn repaint(&self) {
        let _ = unsafe { InvalidateRect(Some(self.window), None, false) };
    }

    /// 影像在螢幕上的位置。
    fn video_placement(&self) -> Placement {
        let mut origin = POINT {
            x: 0,
            y: self.bar_height(),
        };
        let _ = unsafe { ClientToScreen(self.window, &mut origin) };
        let client = client_size(self.window);
        Placement {
            x: origin.x,
            y: origin.y,
            width: client.0,
            height: client.1 - self.bar_height(),
        }
    }

    fn update_overlays(&mut self) -> Result<()> {
        let scale = self.scale();
        let video = self.video_placement();
        let visible = unsafe { !IsIconic(self.window).as_bool() } && video.height > 0;
        let sized = |width: f32, height: f32| ((width * scale) as i32, (height * scale) as i32);

        match &self.screen {
            Screen::Session {
                name,
                reconnecting: true,
                ..
            } if visible => {
                let name = name.clone();
                self.cover.show(&self.toolkit, video, scale, |canvas| {
                    draw_cover(canvas, &name)
                })?;
            }
            _ => self.cover.hide(),
        }
        if let Some(transfer) = self.transfer.as_ref().filter(|_| visible) {
            let (width, height) = sized(340.0, 128.0);
            let margin = (20.0 * scale) as i32;
            let placement = Placement {
                x: video.x + video.width - width - margin,
                y: video.y + video.height - height - margin,
                width,
                height,
            };
            self.toast.show(&self.toolkit, placement, scale, |canvas| {
                draw_transfer(canvas, transfer)
            })?;
        } else {
            self.toast.hide();
        }
        Ok(())
    }

    fn show_hint(&mut self) -> Result<()> {
        let scale = self.scale();
        let video = self.video_placement();
        let (width, height) = ((270.0 * scale) as i32, (48.0 * scale) as i32);
        let placement = Placement {
            x: video.x + (video.width - width) / 2,
            y: video.y + (48.0 * scale) as i32,
            width,
            height,
        };
        self.hint.show(&self.toolkit, placement, scale, draw_hint)?;
        unsafe { SetTimer(Some(self.window), HINT_TIMER, HINT_TIME, None) };
        Ok(())
    }

    fn transferred(&mut self, progress: Progress) {
        // 取消之後可能還有先前送出的進度。
        if self.inputs.is_none() {
            return;
        }
        let same = self
            .transfer
            .as_ref()
            .is_some_and(|transfer| transfer.progress.sent <= progress.sent);
        let started = self.transfer.as_ref().map(|transfer| transfer.started);
        let done = progress.sent >= progress.total;
        self.transfer = Some(Transfer {
            progress,
            started: started.filter(|_| same).unwrap_or_else(Instant::now),
        });
        if done {
            let window = Some(self.window);
            unsafe { SetTimer(window, TRANSFER_TIMER, TRANSFER_DONE_TIME, None) };
        }
        if let Err(error) = self.update_overlays() {
            eprintln!("無法顯示傳送進度：{error:#}");
        }
    }

    fn focus_changed(&mut self, active: bool) {
        self.active = active;
        keyboard::set_target(self.inputs.clone().filter(|_| active));
        if active {
            self.clipboard.send();
        } else {
            self.video.release_buttons();
        }
        self.repaint();
    }

    fn toggle_fullscreen(&mut self) {
        unsafe {
            if let Some(placement) = self.restore.take() {
                self.hint.hide();
                SetWindowLongPtrW(
                    self.window,
                    GWL_STYLE,
                    (WINDOW_STYLE_BITS | WS_VISIBLE).0 as isize,
                );
                let _ = SetWindowPlacement(self.window, &placement);
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED;
                let _ = SetWindowPos(self.window, None, 0, 0, 0, 0, flags);
                self.layout();
                return;
            }
            if !matches!(self.screen, Screen::Session { .. }) {
                return;
            }
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(self.window, &mut placement).is_err() {
                return;
            }
            self.restore = Some(placement);
            let RECT {
                left,
                top,
                right,
                bottom,
            } = self.monitor().rcMonitor;
            SetWindowLongPtrW(
                self.window,
                GWL_STYLE,
                (WS_POPUP | WS_CLIPCHILDREN | WS_VISIBLE).0 as isize,
            );
            let (width, height) = (right - left, bottom - top);
            let _ = SetWindowPos(
                self.window,
                Some(HWND_TOP),
                left,
                top,
                width,
                height,
                SWP_FRAMECHANGED,
            );
        }
        self.layout();
        if let Err(error) = self.show_hint() {
            eprintln!("無法顯示提示：{error:#}");
        }
    }

    fn perform(&mut self, action: Action) {
        match action {
            Action::Minimize => {
                let _ = unsafe { ShowWindow(self.window, SW_MINIMIZE) };
            }
            Action::Maximize => unsafe {
                let zoomed = IsZoomed(self.window).as_bool();
                let _ = ShowWindow(self.window, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
                self.layout();
            },
            Action::Close => self.close(),
            Action::ToggleFullscreen => self.toggle_fullscreen(),
            Action::ToggleSound => {
                self.audio.toggle_muted();
                self.repaint();
            }
            Action::Disconnect | Action::ChooseOther | Action::CancelPairing => {
                self.show_picker(None);
            }
            Action::Connect(index) => {
                if let Some(row) = self.rows().into_iter().nth(index) {
                    self.connect(row.target);
                }
            }
            Action::ConnectAddress => match self.input.trim().parse() {
                Ok(address) => self.connect(Target::of_address(address)),
                Err(_) => {
                    let notice = "IP 位址格式不正確，例如 192.168.1.20。".to_owned();
                    self.show(Screen::Picker {
                        notice: Some(notice),
                    });
                }
            },
            Action::SubmitPin => {
                if let Screen::Pairing { reply, error, .. } = &mut self.screen
                    && self.input.len() == PIN_LENGTH
                    && let Some(reply) = reply.take()
                {
                    *error = None;
                    let _ = reply.send(self.input.clone());
                    self.repaint();
                }
            }
            Action::CancelTransfer => {
                self.outbox.cancel();
                self.transfer = None;
                self.toast.hide();
            }
            Action::FocusInput => self.repaint(),
        }
    }

    /// 區域網路中的 Mac，加上已配對但目前沒有找到的。
    fn rows(&self) -> Vec<Row> {
        let peers = self.identity.peers();
        let failed = match &self.screen {
            Screen::Picker { notice: Some(_) } => self.target.as_ref(),
            _ => None,
        };
        let found = discovery::found();
        let row = |target: Target, peer: Option<&Peer>, missing: bool| {
            let retry = failed.is_some_and(|failed| failed.address == target.address);
            let detail = match peer {
                Some(_) if missing => "在區域網路中找不到，可能已經關機或睡眠".into(),
                Some(peer) => format!("上次連線：{}", last_connected(peer.connected_at)),
                None => "尚未配對".into(),
            };
            Row {
                target,
                detail,
                label: match peer {
                    Some(_) if retry => "重試",
                    Some(_) => "連線",
                    None => "配對",
                },
                primary: peer.is_some(),
            }
        };
        let mut rows: Vec<Row> = found
            .iter()
            .map(|mac| {
                let peer = peers
                    .iter()
                    .find(|peer| peer.fingerprint.short_id() == mac.id);
                let target = Target {
                    name: mac.name.clone(),
                    address: mac.address,
                    id: Some(mac.id.clone()),
                };
                row(target, peer, false)
            })
            .collect();
        rows.sort_by_key(|row| !row.primary);
        for peer in &peers {
            let id = peer.fingerprint.short_id();
            if !found.iter().any(|mac| mac.id == id)
                && let Some(target) = Target::of_peer(peer)
            {
                rows.push(row(target, Some(peer), true));
            }
        }
        rows.truncate(MAX_ROWS);
        rows
    }

    fn paint(&mut self, dc: HDC) -> Result<()> {
        let size = client_size(self.window);
        let rows = self.rows();
        // 找到新的 Mac 時清單會變長。
        if matches!(self.screen, Screen::Picker { .. }) {
            let height = (self.small_height() * self.scale()) as i32;
            if height != size.1 {
                self.resize(SMALL_SIZE.0, self.small_height());
            }
        }
        let size = client_size(self.window);
        let zoomed = unsafe { IsZoomed(self.window).as_bool() };
        let muted = self.audio.is_muted();
        let notice_height = match &self.screen {
            Screen::Picker { notice } => self.notice_height(notice.as_deref()),
            _ => 0.0,
        };
        self.targets =
            self.toolkit
                .paint(dc, size, self.scale(), self.pointer, self.focus, |canvas| {
                    match &self.screen {
                        Screen::Session { name, latency, .. } => {
                            return draw_session_bar(canvas, name, *latency, muted, zoomed);
                        }
                        Screen::Connecting => {
                            let name = self.target.as_ref().map_or("", |target| &target.name);
                            draw_connecting(canvas, name)?;
                        }
                        Screen::Picker { notice } => {
                            let notice = notice.as_deref().map(|notice| (notice, notice_height));
                            draw_picker(canvas, notice, &rows, &self.input)?;
                        }
                        Screen::Pairing { name, error, reply } => {
                            draw_pairing(
                                canvas,
                                name,
                                error.as_deref(),
                                &self.input,
                                reply.is_none(),
                            )?;
                        }
                    }
                    draw_small_bar(canvas)
                })?;
        Ok(())
    }

    fn move_pointer(&mut self, pointer: Option<(f32, f32)>) {
        let hovered = |pointer: Option<(f32, f32)>| {
            let pointer = pointer?;
            self.targets
                .iter()
                .position(|(area, _)| area.contains(pointer))
        };
        let changed = hovered(self.pointer) != hovered(pointer);
        self.pointer = pointer;
        if changed {
            self.repaint();
        }
    }

    fn action_at(&self, pointer: (f32, f32)) -> Option<Action> {
        let hit = self.targets.iter().find(|(area, _)| area.contains(pointer));
        hit.map(|(_, action)| action.clone())
    }

    /// 視窗座標換算成介面座標。
    fn logical(&self, lparam: LPARAM) -> (f32, f32) {
        let scale = self.scale();
        let (x, y) = (lparam.0 as i16, (lparam.0 >> 16) as i16);
        (f32::from(x) / scale, f32::from(y) / scale)
    }

    fn key_down(&mut self, key: VIRTUAL_KEY) {
        match key {
            VK_TAB => {
                let count = self.targets.len();
                if count > 0 {
                    let back = unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0;
                    self.focus = Some(match (self.focus, back) {
                        (None, false) => 0,
                        (None, true) => count - 1,
                        (Some(index), false) => (index + 1) % count,
                        (Some(index), true) => (index + count - 1) % count,
                    });
                    self.repaint();
                }
            }
            VK_RETURN | VK_SPACE => {
                let focused = self.focus.and_then(|index| self.targets.get(index));
                let action = match (focused, &self.screen) {
                    (Some((_, action)), _) if *action != Action::FocusInput => action.clone(),
                    (_, Screen::Picker { .. }) if key == VK_RETURN && !self.input.is_empty() => {
                        Action::ConnectAddress
                    }
                    (_, Screen::Pairing { .. }) if key == VK_RETURN => Action::SubmitPin,
                    _ => return,
                };
                self.perform(action);
            }
            VK_ESCAPE => match &self.screen {
                Screen::Connecting => self.perform(Action::ChooseOther),
                Screen::Pairing { .. } => self.perform(Action::CancelPairing),
                _ => {}
            },
            VK_V if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                if let Ok(text) = crate::clipboard::read_text(self.window) {
                    text.chars()
                        .for_each(|character| self.type_character(character));
                }
            }
            _ => {}
        }
    }

    fn type_character(&mut self, character: char) {
        let (allowed, limit) = match &self.screen {
            Screen::Picker { .. } => (
                character.is_ascii_hexdigit() || ".:".contains(character),
                45,
            ),
            Screen::Pairing { reply: Some(_), .. } => (character.is_ascii_digit(), PIN_LENGTH),
            _ => return,
        };
        if character == '\u{8}' {
            self.input.pop();
        } else if allowed && self.input.len() < limit {
            self.input.push(character);
        } else {
            return;
        }
        self.repaint();
    }
}

/// 先使用記住的位址，失敗時改用區域網路上找到的新位址。
async fn open(
    endpoint: &Endpoint,
    identity: &Identity,
    target: &Target,
    ask_pin: impl Fn(&str) -> oneshot::Receiver<String>,
) -> Result<Link> {
    let result = Link::open(endpoint, identity, target.address, &ask_pin).await;
    let Err(error) = &result else { return result };
    if error.is::<Rejected>() {
        return result;
    }
    let moved = |mac: &Mac| Some(&mac.id) == target.id.as_ref() && mac.address != target.address;
    match discovery::found().into_iter().find(moved) {
        Some(mac) => Link::open(endpoint, identity, mac.address, &ask_pin).await,
        None => result,
    }
}

const WINDOW_STYLE_BITS: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_CLIPCHILDREN.0);

fn create_window() -> Result<HWND> {
    unsafe {
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_procedure),
            hInstance: GetModuleHandleW(None)?.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("Nearseat"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            w!("Nearseat"),
            WINDOW_STYLE_BITS,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            SMALL_SIZE.0 as i32,
            SMALL_SIZE.1 as i32,
            None,
            None,
            Some(class.hInstance),
            None,
        )?;
        // 標題列由程式繪製，但保留系統的陰影與圓角。
        let margins = MARGINS {
            cyTopHeight: 1,
            ..Default::default()
        };
        DwmExtendFrameIntoClientArea(window, &margins)?;
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED;
        SetWindowPos(window, None, 0, 0, 0, 0, flags)?;
        Ok(window)
    }
}

fn client_size(window: HWND) -> (i32, i32) {
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(window, &mut client) };
    (client.right, client.bottom)
}

/// 視窗外框的寬度，用來調整大小，以及最大化時避免內容超出螢幕。
fn frame_width(window: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(window);
        GetSystemMetricsForDpi(SM_CXFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let post = |message| {
        let _ = unsafe { PostMessageW(Some(window), message, wparam, LPARAM(0)) };
    };
    match message {
        WM_NCCALCSIZE if wparam.0 != 0 => {
            // 整個視窗都是內容。最大化時系統會讓外框超出螢幕，要縮回來。
            if unsafe { IsZoomed(window) }.as_bool() {
                let frame = frame_width(window);
                let parameters = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
                let area = &mut parameters.rgrc[0];
                area.left += frame;
                area.top += frame;
                area.right -= frame;
                area.bottom -= frame;
            }
            return LRESULT(0);
        }
        WM_NCHITTEST => return LRESULT(hit_test(window, lparam) as isize),
        WM_SIZE | WM_MOVE | WM_DPICHANGED => post(WM_LAYOUT),
        WM_ACTIVATE => post(WM_FOCUS_CHANGED),
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(window, &mut paint) };
            let painted = with_app(|app| app.paint(dc));
            let _ = unsafe { EndPaint(window, &paint) };
            match painted {
                Some(Ok(())) => {}
                Some(Err(error)) => eprintln!("無法繪製視窗：{error:#}"),
                // 正在處理其他訊息，完成後再繪製。
                None => post(WM_LAYOUT),
            }
            return LRESULT(0);
        }
        WM_LAYOUT => {
            with_app(App::layout);
            return LRESULT(0);
        }
        WM_FOCUS_CHANGED => {
            with_app(|app| app.focus_changed(wparam.0 as u32 & 0xFFFF != WA_INACTIVE));
            return LRESULT(0);
        }
        WM_MESSAGE => {
            while let Some(Some(message)) = with_app(|app| app.messages.try_recv().ok()) {
                with_app(|app| app.receive(message));
            }
            return LRESULT(0);
        }
        WM_TOGGLE_FULLSCREEN => {
            with_app(App::toggle_fullscreen);
            return LRESULT(0);
        }
        WM_OVERLAY_CLICK => {
            with_app(|app| {
                let source = HWND(wparam.0 as *mut _);
                let overlays = [&app.cover, &app.hint, &app.toast];
                let clicked = overlays
                    .into_iter()
                    .find(|overlay| overlay.window == source);
                if let Some(action) = clicked.and_then(|overlay| overlay.action_at(lparam)) {
                    app.perform(action);
                }
            });
            return LRESULT(0);
        }
        WM_TIMER => {
            with_app(|app| {
                let _ = unsafe { KillTimer(Some(window), wparam.0) };
                match wparam.0 {
                    HINT_TIMER => app.hint.hide(),
                    TRANSFER_TIMER => {
                        // 期間可能開始傳送另一批檔案。
                        let finished = |transfer: &mut Transfer| {
                            transfer.progress.sent >= transfer.progress.total
                        };
                        if app.transfer.take_if(finished).is_some() {
                            app.toast.hide();
                        }
                    }
                    _ => {}
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            with_app(|app| app.move_pointer(Some(app.logical(lparam))));
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                ..Default::default()
            };
            let _ = unsafe { TrackMouseEvent(&mut track) };
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            with_app(|app| app.move_pointer(None));
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            with_app(|app| {
                app.focus = None;
                app.pressed = app.action_at(app.logical(lparam));
                app.repaint();
            });
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            with_app(|app| {
                let pressed = app.pressed.take();
                let released = app.action_at(app.logical(lparam));
                if let Some(action) = released.filter(|action| Some(action) == pressed.as_ref()) {
                    app.perform(action);
                }
            });
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            with_app(|app| app.key_down(VIRTUAL_KEY(wparam.0 as u16)));
            return LRESULT(0);
        }
        WM_CHAR => {
            if let Some(character) = char::from_u32(wparam.0 as u32) {
                with_app(|app| app.type_character(character));
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// 標題列空白處可以拖曳視窗，操作畫面的邊緣可以調整大小。
fn hit_test(window: HWND, lparam: LPARAM) -> u32 {
    let mut point = POINT {
        x: i32::from(lparam.0 as i16),
        y: i32::from((lparam.0 >> 16) as i16),
    };
    let _ = unsafe { ScreenToClient(window, &mut point) };
    let (width, height) = client_size(window);
    let zoomed = unsafe { IsZoomed(window) }.as_bool();
    with_app(|app| {
        if app.restore.is_some() {
            return HTCLIENT;
        }
        let resizable = matches!(app.screen, Screen::Session { .. }) && !zoomed;
        if resizable {
            let edge = frame_width(window);
            let horizontal = (point.x < edge, point.x >= width - edge);
            // 上緣是標題列的按鈕，只保留較窄的範圍。
            let vertical = (point.y < edge / 2, point.y >= height - edge);
            let edge = match (horizontal, vertical) {
                ((true, _), (true, _)) => Some(HTTOPLEFT),
                ((_, true), (true, _)) => Some(HTTOPRIGHT),
                ((true, _), (_, true)) => Some(HTBOTTOMLEFT),
                ((_, true), (_, true)) => Some(HTBOTTOMRIGHT),
                ((true, _), _) => Some(HTLEFT),
                ((_, true), _) => Some(HTRIGHT),
                (_, (true, _)) => Some(HTTOP),
                (_, (_, true)) => Some(HTBOTTOM),
                _ => None,
            };
            if let Some(edge) = edge {
                return edge;
            }
        }
        let scale = app.scale();
        let pointer = (point.x as f32 / scale, point.y as f32 / scale);
        if pointer.1 < TITLE_BAR && app.action_at(pointer).is_none() {
            HTCAPTION
        } else {
            HTCLIENT
        }
    })
    .unwrap_or(HTCLIENT)
}
