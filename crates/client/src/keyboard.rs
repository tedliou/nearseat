//! 視窗取得焦點時攔截所有按鍵並送給 Mac，包含 Windows 鍵與 Alt + Tab 這類系統快速鍵。

use std::cell::RefCell;

use anyhow::Result;
use nearseat_protocol::Input;
use tokio::sync::mpsc::UnboundedSender;
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW},
        WindowsAndMessaging::*,
    },
};

use crate::window::WM_TOGGLE_FULLSCREEN;

const EXTENDED: u16 = 0x100;
const ENTER: u16 = 0x1C;
const LEFT_CTRL: u16 = 0x1D;
const LEFT_ALT: u16 = 0x38;

thread_local! {
    /// 攔截程序在安裝它的視窗執行緒執行。
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

struct State {
    hwnd: HWND,
    inputs: UnboundedSender<Input>,
    focused: bool,
    /// 已攔截按下、還沒放開的按鍵。
    held: Vec<u16>,
}

/// 在目前的執行緒安裝攔截程序。執行緒要持續處理視窗訊息。
pub fn install(hwnd: HWND, inputs: UnboundedSender<Input>) -> Result<()> {
    STATE.set(Some(State {
        hwnd,
        inputs,
        focused: unsafe { GetForegroundWindow() } == hwnd,
        held: Vec::new(),
    }));
    unsafe {
        let module = GetModuleHandleW(None)?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(module.into()), 0)?;
    }
    Ok(())
}

/// 停止送出輸入。攔截程序會在程式結束時由系統移除。
pub fn uninstall() {
    STATE.take();
}

pub fn set_focused(focused: bool) {
    STATE.with_borrow_mut(|state| {
        let Some(state) = state else { return };
        state.focused = focused;
        if !focused {
            // 按住的按鍵之後放開時仍要攔截，所以保留 `held`，只通知 Mac 放開。
            let _ = state.inputs.send(Input::ReleaseAll);
        }
    });
}

extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let swallowed =
            STATE.with_borrow_mut(|state| state.as_mut().is_some_and(|state| state.handle(event)));
        if swallowed {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

impl State {
    /// 回傳是否攔截這個按鍵。
    fn handle(&mut self, event: &KBDLLHOOKSTRUCT) -> bool {
        let scan = scan_code(event);
        if event.flags.contains(LLKHF_UP) {
            // 沒有攔截按下的按鍵，放開時也要交給 Windows，否則 Windows 會以為還按著。
            let Some(index) = self.held.iter().position(|held| *held == scan) else {
                return false;
            };
            self.held.remove(index);
            let _ = self.inputs.send(Input::Key { scan, down: false });
            return true;
        }
        if !self.focused {
            return false;
        }
        let repeat = self.held.contains(&scan);
        if !repeat {
            self.held.push(scan);
        }
        if scan & !EXTENDED == ENTER && self.is_held(LEFT_CTRL) && self.is_held(LEFT_ALT) {
            if !repeat {
                let _ = unsafe {
                    PostMessageW(Some(self.hwnd), WM_TOGGLE_FULLSCREEN, WPARAM(0), LPARAM(0))
                };
            }
            return true;
        }
        let _ = self.inputs.send(Input::Key { scan, down: true });
        true
    }

    /// 左右兩個按鍵都算。
    fn is_held(&self, scan: u16) -> bool {
        self.held.iter().any(|held| held & !EXTENDED == scan)
    }
}

fn scan_code(event: &KBDLLHOOKSTRUCT) -> u16 {
    if event.scanCode == 0 {
        // PowerToys 這類工具送出的按鍵可能只有虛擬鍵碼。
        let scan = unsafe { MapVirtualKeyW(event.vkCode, MAPVK_VK_TO_VSC_EX) } as u16;
        let extended = if scan & 0xFF00 == 0 { 0 } else { EXTENDED };
        return scan & 0xFF | extended;
    }
    let extended = if event.flags.contains(LLKHF_EXTENDED) {
        EXTENDED
    } else {
        0
    };
    event.scanCode as u16 & 0xFF | extended
}
