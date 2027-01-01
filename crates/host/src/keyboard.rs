//! 把 Windows 鍵盤的實體按鍵轉換成 Mac 的按鍵。
//!
//! Ctrl 對應 Command、Windows 鍵對應 Control、Alt 對應 Option。兩個例外是 Alt + Tab 會切換 App，
//! Caps Lock 與 Win + Space 會切換輸入法。

/// Mac 的虛擬鍵碼，代表按鍵位置，和鍵盤配置無關。
pub type KeyCode = u16;

pub const RIGHT_COMMAND: KeyCode = 0x36;
pub const COMMAND: KeyCode = 0x37;
pub const SHIFT: KeyCode = 0x38;
pub const OPTION: KeyCode = 0x3A;
pub const CONTROL: KeyCode = 0x3B;
pub const RIGHT_SHIFT: KeyCode = 0x3C;
pub const RIGHT_OPTION: KeyCode = 0x3D;
pub const SPACE: KeyCode = 0x31;
const TAB: KeyCode = 0x30;

const SCAN_CAPS_LOCK: u16 = 0x3A;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Key {
        code: KeyCode,
        down: bool,
        repeat: bool,
    },
    SwitchInputSource,
}

#[derive(Default)]
pub struct Keyboard {
    /// 目前按住的按鍵，以及按下時送給 Mac 的鍵碼。放開時送出相同的鍵碼。
    held: Vec<(u16, Option<KeyCode>)>,
}

impl Keyboard {
    pub fn key(&mut self, scan: u16, down: bool) -> Vec<Action> {
        let position = self.held.iter().position(|(held, _)| *held == scan);
        if !down {
            let code = position.and_then(|index| self.held.remove(index).1);
            return code.map(|code| press(code, false)).into_iter().collect();
        }
        if let Some(index) = position {
            // 按住不放時 Windows 會重複送出按下。修飾鍵與切換輸入法不需要重複。
            let code = self.held[index].1.filter(|code| !is_modifier(*code));
            let repeat = |code| Action::Key {
                code,
                down: true,
                repeat: true,
            };
            return code.map(repeat).into_iter().collect();
        }

        let code = key_code(scan);
        if scan == SCAN_CAPS_LOCK || (code == Some(SPACE) && self.is_held(CONTROL)) {
            self.held.push((scan, None));
            return vec![Action::SwitchInputSource];
        }
        let mut actions = Vec::new();
        if code == Some(TAB) {
            // Mac 用 Command + Tab 切換 App。Alt 從這時起改當成 Command，直到放開。
            for (_, held) in &mut self.held {
                let replacement = match held {
                    Some(OPTION) => COMMAND,
                    Some(RIGHT_OPTION) => RIGHT_COMMAND,
                    _ => continue,
                };
                actions.push(press(held.replace(replacement).unwrap(), false));
                actions.push(press(replacement, true));
            }
        }
        self.held.push((scan, code));
        actions.extend(code.map(|code| press(code, true)));
        actions
    }

    pub fn release_all(&mut self) -> Vec<Action> {
        let codes = self.held.drain(..).rev().filter_map(|(_, code)| code);
        codes.map(|code| press(code, false)).collect()
    }

    fn is_held(&self, code: KeyCode) -> bool {
        self.held.iter().any(|(_, held)| *held == Some(code))
    }
}

fn press(code: KeyCode, down: bool) -> Action {
    Action::Key {
        code,
        down,
        repeat: false,
    }
}

pub fn is_modifier(code: KeyCode) -> bool {
    (RIGHT_COMMAND..=RIGHT_OPTION).contains(&code)
}

/// Windows 掃描碼（Set 1）對應到相同位置的 Mac 按鍵。沒有對應的按鍵回傳 `None`。
fn key_code(scan: u16) -> Option<KeyCode> {
    Some(match scan {
        0x01 => 0x35, // Esc
        0x02 => 0x12, // 1
        0x03 => 0x13, // 2
        0x04 => 0x14, // 3
        0x05 => 0x15, // 4
        0x06 => 0x17, // 5
        0x07 => 0x16, // 6
        0x08 => 0x1A, // 7
        0x09 => 0x1C, // 8
        0x0A => 0x19, // 9
        0x0B => 0x1D, // 0
        0x0C => 0x1B, // -
        0x0D => 0x18, // =
        0x0E => 0x33, // Backspace
        0x0F => TAB,
        0x10 => 0x0C, // Q
        0x11 => 0x0D, // W
        0x12 => 0x0E, // E
        0x13 => 0x0F, // R
        0x14 => 0x11, // T
        0x15 => 0x10, // Y
        0x16 => 0x20, // U
        0x17 => 0x22, // I
        0x18 => 0x1F, // O
        0x19 => 0x23, // P
        0x1A => 0x21, // [
        0x1B => 0x1E, // ]
        0x1C => 0x24, // Enter
        0x1D => COMMAND,
        0x1E => 0x00, // A
        0x1F => 0x01, // S
        0x20 => 0x02, // D
        0x21 => 0x03, // F
        0x22 => 0x05, // G
        0x23 => 0x04, // H
        0x24 => 0x26, // J
        0x25 => 0x28, // K
        0x26 => 0x25, // L
        0x27 => 0x29, // ;
        0x28 => 0x27, // '
        0x29 => 0x32, // `
        0x2A => SHIFT,
        0x2B => 0x2A, // \
        0x2C => 0x06, // Z
        0x2D => 0x07, // X
        0x2E => 0x08, // C
        0x2F => 0x09, // V
        0x30 => 0x0B, // B
        0x31 => 0x2D, // N
        0x32 => 0x2E, // M
        0x33 => 0x2B, // ,
        0x34 => 0x2F, // .
        0x35 => 0x2C, // /
        0x36 => RIGHT_SHIFT,
        0x37 => 0x43, // 數字鍵盤 *
        0x38 => OPTION,
        0x39 => SPACE,
        0x3B => 0x7A,         // F1
        0x3C => 0x78,         // F2
        0x3D => 0x63,         // F3
        0x3E => 0x76,         // F4
        0x3F => 0x60,         // F5
        0x40 => 0x61,         // F6
        0x41 => 0x62,         // F7
        0x42 => 0x64,         // F8
        0x43 => 0x65,         // F9
        0x44 => 0x6D,         // F10
        0x45 | 0x145 => 0x47, // Num Lock 在 Mac 的位置是 Clear
        0x47 => 0x59,         // 數字鍵盤 7
        0x48 => 0x5B,         // 數字鍵盤 8
        0x49 => 0x5C,         // 數字鍵盤 9
        0x4A => 0x4E,         // 數字鍵盤 -
        0x4B => 0x56,         // 數字鍵盤 4
        0x4C => 0x57,         // 數字鍵盤 5
        0x4D => 0x58,         // 數字鍵盤 6
        0x4E => 0x45,         // 數字鍵盤 +
        0x4F => 0x53,         // 數字鍵盤 1
        0x50 => 0x54,         // 數字鍵盤 2
        0x51 => 0x55,         // 數字鍵盤 3
        0x52 => 0x52,         // 數字鍵盤 0
        0x53 => 0x41,         // 數字鍵盤 .
        0x56 => 0x0A,         // 左 Shift 旁的額外按鍵
        0x57 => 0x67,         // F11
        0x58 => 0x6F,         // F12
        0x11C => 0x4C,        // 數字鍵盤 Enter
        0x11D => RIGHT_COMMAND,
        0x135 => 0x4B, // 數字鍵盤 /
        0x138 => RIGHT_OPTION,
        0x147 => 0x73, // Home
        0x148 => 0x7E, // 上
        0x149 => 0x74, // Page Up
        0x14B => 0x7B, // 左
        0x14D => 0x7C, // 右
        0x14F => 0x77, // End
        0x150 => 0x7D, // 下
        0x151 => 0x79, // Page Down
        0x152 => 0x72, // Insert 在 Mac 的位置是 Help
        0x153 => 0x75, // Delete
        0x15B | 0x15C => CONTROL,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: u16 = 0x1D;
    const ALT: i32 = 0x38;
    const WIN: i32 = 0x15B;
    const TAB_SCAN: i32 = 0x0F;
    const SPACE_SCAN: i32 = 0x39;
    const CAPS_LOCK: i32 = SCAN_CAPS_LOCK as i32;

    /// 依序輸入按鍵，正值是按下，負值是放開。
    fn run(keys: &[i32]) -> Vec<Action> {
        let mut keyboard = Keyboard::default();
        let actions = keys
            .iter()
            .flat_map(|key| keyboard.key(key.unsigned_abs() as u16, *key > 0))
            .collect();
        assert!(keyboard.release_all().is_empty(), "有按鍵沒有放開");
        actions
    }

    #[test]
    fn alt_tab_switches_apps_and_releases_command() {
        assert_eq!(
            run(&[ALT, TAB_SCAN, -TAB_SCAN, TAB_SCAN, -TAB_SCAN, -ALT]),
            [
                press(OPTION, true),
                press(OPTION, false),
                press(COMMAND, true),
                press(TAB, true),
                press(TAB, false),
                press(TAB, true),
                press(TAB, false),
                press(COMMAND, false),
            ]
        );
    }

    #[test]
    fn caps_lock_and_win_space_switch_once_without_typing() {
        assert_eq!(
            run(&[WIN, SPACE_SCAN, SPACE_SCAN, -SPACE_SCAN, -WIN]),
            [
                press(CONTROL, true),
                Action::SwitchInputSource,
                press(CONTROL, false),
            ]
        );
        assert_eq!(
            run(&[CAPS_LOCK, CAPS_LOCK, -CAPS_LOCK]),
            [Action::SwitchInputSource]
        );
    }

    #[test]
    fn losing_focus_releases_held_keys() {
        let mut keyboard = Keyboard::default();
        keyboard.key(CTRL, true);
        keyboard.key(0x2E, true);
        assert_eq!(
            keyboard.release_all(),
            [press(0x08, false), press(COMMAND, false)]
        );
    }
}
