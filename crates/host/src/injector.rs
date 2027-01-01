//! 把 client 的輸入轉換成 macOS 事件。

use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

use nearseat_protocol::Input;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID,
    CGEventTapLocation, CGEventType, CGMainDisplayID, CGMouseButton, CGScrollEventUnit,
};

use crate::keyboard::{self, Action, KeyCode, Keyboard};

/// 滾輪一格捲動的距離，和 Windows 瀏覽器的預設值相同。
const PIXELS_PER_NOTCH: f64 = 100.0;
const SCROLL_TICK: Duration = Duration::from_millis(8);
/// 每次送出剩餘距離的比例，一格大約在 100 ms 內捲完。
const SCROLL_STEP: f64 = 0.3;
/// 切換輸入法時 Space 按住的時間，以及放開 Space 到放開 Control 的間隔。
/// 在 macOS 27.2 實測，兩個按鍵緊接著放開時不會切換。
const SWITCH_HOLD: Duration = Duration::from_millis(30);
const SWITCH_RELEASE: Duration = Duration::from_millis(20);
/// 放開 Control 後，新的輸入法生效所需的時間。太早送出的字會落在舊的輸入法。
const SWITCH_SETTLE: Duration = Duration::from_millis(30);
/// macOS 預設的連按間隔與容許位移。
const MULTI_CLICK_TIME: Duration = Duration::from_millis(500);
const MULTI_CLICK_DISTANCE: f64 = 4.0;

/// 啟動專用的執行緒。捨棄傳送端時會放開所有按鍵並結束。
pub fn spawn() -> Sender<Input> {
    let (sender, inputs) = mpsc::channel();
    thread::spawn(move || Injector::new().run(&inputs));
    sender
}

struct Click {
    button: u8,
    position: CGPoint,
    time: Instant,
    count: i64,
}

struct Injector {
    source: Option<CFRetained<CGEventSource>>,
    keyboard: Keyboard,
    modifiers: Vec<KeyCode>,
    /// 已送出切換輸入法的快速鍵，等待放開 Control。
    switching: bool,
    position: CGPoint,
    buttons: Vec<u8>,
    click: Option<Click>,
    /// 還沒送出的捲動像素，依序是垂直與水平。
    scroll: [f64; 2],
}

impl Injector {
    fn new() -> Self {
        Self {
            source: CGEventSource::new(CGEventSourceStateID::Private),
            keyboard: Keyboard::default(),
            modifiers: Vec::new(),
            switching: false,
            position: CGPoint::default(),
            buttons: Vec::new(),
            click: None,
            scroll: [0.0; 2],
        }
    }

    fn run(mut self, inputs: &Receiver<Input>) {
        let mut next_tick = Instant::now();
        loop {
            let input = if self.scroll == [0.0; 2] {
                next_tick = Instant::now();
                inputs.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                inputs.recv_timeout(next_tick.saturating_duration_since(Instant::now()))
            };
            match input {
                Ok(input) => self.apply(input),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if Instant::now() >= next_tick && self.scroll != [0.0; 2] {
                self.scroll_step();
                next_tick += SCROLL_TICK;
            }
        }
        self.apply(Input::ReleaseAll);
    }

    fn apply(&mut self, input: Input) {
        match input {
            Input::Key { scan, down } => {
                let actions = self.keyboard.key(scan, down);
                self.perform(actions);
            }
            Input::Move { x, y } => {
                let bounds = CGDisplayBounds(CGMainDisplayID());
                let scale = |value: u16, length: f64| f64::from(value) / 65535.0 * (length - 1.0);
                self.position = CGPoint {
                    x: bounds.origin.x + scale(x, bounds.size.width),
                    y: bounds.origin.y + scale(y, bounds.size.height),
                };
                let kind = match self.buttons.last() {
                    None => CGEventType::MouseMoved,
                    Some(0) => CGEventType::LeftMouseDragged,
                    Some(1) => CGEventType::RightMouseDragged,
                    Some(_) => CGEventType::OtherMouseDragged,
                };
                let button = self.buttons.last().copied().unwrap_or(0);
                let count = self.click.as_ref().map_or(0, |click| click.count);
                self.mouse(
                    kind,
                    button,
                    if self.buttons.is_empty() { 0 } else { count },
                );
            }
            Input::Button { button, down } if button <= 4 => self.button(button, down),
            Input::Button { .. } => {}
            Input::Scroll { x, y } => {
                let pixels = |value: i32| f64::from(value) / 120.0 * PIXELS_PER_NOTCH;
                // macOS 的水平方向和 Windows 相反。
                for (remaining, added) in self.scroll.iter_mut().zip([pixels(y), -pixels(x)]) {
                    // 反向捲動時立刻停下，不必等前一次捲完。
                    if *remaining * added < 0.0 {
                        *remaining = 0.0;
                    }
                    *remaining += added;
                }
            }
            Input::ReleaseAll => {
                let actions = self.keyboard.release_all();
                self.perform(actions);
                for button in self.buttons.clone() {
                    self.button(button, false);
                }
                self.scroll = [0.0; 2];
            }
        }
    }

    fn perform(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Key { code, down, repeat } => self.key(code, down, repeat),
                Action::SwitchInputSource => self.switch_input_source(),
            }
        }
    }

    /// 送出系統預設的「選擇上一個輸入方式」快速鍵 Control + Space。
    ///
    /// 等待期間收到的輸入會留在佇列，切換完成後才依序送出，所以不會有字落在舊的輸入法。
    fn switch_input_source(&mut self) {
        // 從 Win + Space 觸發時 Control 已經按住。
        let held = self.modifiers.contains(&keyboard::CONTROL);
        if !held {
            self.key(keyboard::CONTROL, true, false);
        }
        self.key(keyboard::SPACE, true, false);
        thread::sleep(SWITCH_HOLD);
        self.key(keyboard::SPACE, false, false);
        thread::sleep(SWITCH_RELEASE);
        self.switching = true;
        if !held {
            self.key(keyboard::CONTROL, false, false);
        }
    }

    fn key(&mut self, code: KeyCode, down: bool, repeat: bool) {
        if keyboard::is_modifier(code) {
            self.modifiers.retain(|held| *held != code);
            if down {
                self.modifiers.push(code);
            }
        }
        let event = CGEvent::new_keyboard_event(self.source.as_deref(), code, down);
        let event = event.as_deref();
        CGEvent::set_integer_value_field(
            event,
            CGEventField::KeyboardEventAutorepeat,
            repeat.into(),
        );
        self.post(event, key_flags(code));
        if self.switching && code == keyboard::CONTROL && !down {
            self.switching = false;
            thread::sleep(SWITCH_SETTLE);
        }
    }

    fn button(&mut self, button: u8, down: bool) {
        self.buttons.retain(|held| *held != button);
        if down {
            self.buttons.push(button);
            let now = Instant::now();
            let count = match &self.click {
                Some(last)
                    if last.button == button
                        && now - last.time < MULTI_CLICK_TIME
                        && (last.position.x - self.position.x).abs() < MULTI_CLICK_DISTANCE
                        && (last.position.y - self.position.y).abs() < MULTI_CLICK_DISTANCE =>
                {
                    last.count + 1
                }
                _ => 1,
            };
            self.click = Some(Click {
                button,
                position: self.position,
                time: now,
                count,
            });
        }
        let kind = match (button, down) {
            (0, true) => CGEventType::LeftMouseDown,
            (0, false) => CGEventType::LeftMouseUp,
            (1, true) => CGEventType::RightMouseDown,
            (1, false) => CGEventType::RightMouseUp,
            (_, true) => CGEventType::OtherMouseDown,
            (_, false) => CGEventType::OtherMouseUp,
        };
        let count = self.click.as_ref().map_or(1, |click| click.count);
        self.mouse(kind, button, count);
    }

    fn mouse(&self, kind: CGEventType, button: u8, clicks: i64) {
        let event = CGEvent::new_mouse_event(
            self.source.as_deref(),
            kind,
            self.position,
            CGMouseButton(button.into()),
        );
        let event = event.as_deref();
        CGEvent::set_integer_value_field(event, CGEventField::MouseEventClickState, clicks);
        self.post(event, CGEventFlags::empty());
    }

    fn scroll_step(&mut self) {
        let [vertical, horizontal] = self.scroll.each_mut().map(|remaining| {
            let step = (*remaining * SCROLL_STEP).abs().ceil().copysign(*remaining);
            // 剩餘不到一個像素時直接結束。
            let step = if remaining.abs() < 1.0 { 0.0 } else { step };
            *remaining = if step == 0.0 { 0.0 } else { *remaining - step };
            step as i32
        });
        let event = CGEvent::new_scroll_wheel_event2(
            self.source.as_deref(),
            CGScrollEventUnit::Pixel,
            2,
            vertical,
            horizontal,
            0,
        );
        let event = event.as_deref();
        CGEvent::set_integer_value_field(event, CGEventField::ScrollWheelEventIsContinuous, 1);
        self.post(event, CGEventFlags::empty());
    }

    /// 旗標完全由這裡決定。系統填入的預設值會沿用前一個按鍵的狀態，方向鍵之後的字母會被當成
    /// 按著 Fn，例如 Fn + D 會啟動聽寫。
    fn post(&self, event: Option<&CGEvent>, mut flags: CGEventFlags) {
        for code in &self.modifiers {
            flags |= match *code {
                keyboard::COMMAND | keyboard::RIGHT_COMMAND => CGEventFlags::MaskCommand,
                keyboard::SHIFT | keyboard::RIGHT_SHIFT => CGEventFlags::MaskShift,
                keyboard::OPTION | keyboard::RIGHT_OPTION => CGEventFlags::MaskAlternate,
                _ => CGEventFlags::MaskControl,
            };
        }
        CGEvent::set_flags(event, flags);
        CGEvent::post(CGEventTapLocation::HIDEventTap, event);
    }
}

/// 實體鍵盤的這些按鍵固定帶有 Fn 或數字鍵盤旗標，有些 App 靠它們辨識按鍵。
fn key_flags(code: KeyCode) -> CGEventFlags {
    match code {
        // 方向鍵
        0x7B..=0x7E => CGEventFlags::MaskSecondaryFn | CGEventFlags::MaskNumericPad,
        // F1 到 F12、Help、Home、Page Up、Delete、End、Page Down
        0x60..=0x65 | 0x67 | 0x6D | 0x6F | 0x72..=0x7A => CGEventFlags::MaskSecondaryFn,
        // 數字鍵盤
        0x41..=0x5C => CGEventFlags::MaskNumericPad,
        _ => CGEventFlags::empty(),
    }
}
