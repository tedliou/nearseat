//! 操作 Mac 時攔截所有按鍵並送給 Mac，包含 Windows 鍵與 Alt + Tab 這類系統快速鍵。

use std::cell::RefCell;

use anyhow::Result;
use nearseat_protocol::Input;
use tokio::sync::mpsc::UnboundedSender;
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VK_LWIN, VK_RWIN},
        WindowsAndMessaging::*,
    },
};

use crate::app::WM_TOGGLE_FULLSCREEN;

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
    /// 目前操作的 Mac。`None` 時按鍵照常交給 Windows。
    inputs: Option<UnboundedSender<Input>>,
    /// 已攔截按下、還沒放開的按鍵。
    held: Vec<u16>,
}

/// 在目前的執行緒安裝攔截程序。執行緒要持續處理視窗訊息。
pub fn install(hwnd: HWND) -> Result<()> {
    STATE.set(Some(State {
        hwnd,
        inputs: None,
        held: Vec::new(),
    }));
    unsafe {
        let module = GetModuleHandleW(None)?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(module.into()), 0)?;
    }
    Ok(())
}

/// 開始把按鍵送給 Mac，或在視窗失去焦點、連線結束時停止。
pub fn set_target(inputs: Option<UnboundedSender<Input>>) {
    STATE.with_borrow_mut(|state| {
        let Some(state) = state else { return };
        // 按住的按鍵之後放開時仍要攔截，所以保留 `held`，只通知 Mac 放開。
        state.send(Input::ReleaseAll);
        state.inputs = inputs;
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
            self.send(Input::Key { scan, down: false });
            return true;
        }
        if self.inputs.is_none() {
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
        self.send(Input::Key { scan, down: true });
        true
    }

    fn send(&self, input: Input) {
        if let Some(inputs) = &self.inputs {
            let _ = inputs.send(input);
        }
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
    // 改鍵工具送出的 Windows 鍵不一定帶有延伸鍵的標記。
    let windows_key = [VK_LWIN.0, VK_RWIN.0].contains(&(event.vkCode as u16));
    let extended = if windows_key || event.flags.contains(LLKHF_EXTENDED) {
        EXTENDED
    } else {
        0
    };
    event.scanCode as u16 & 0xFF | extended
}
