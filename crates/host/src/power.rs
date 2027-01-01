//! 讓 Mac 保持可以連線，並在遠端操作時喚醒螢幕。

use std::{
    ffi::c_void,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use objc2_core_foundation::{CFRetained, CFString, CFType};

/// 螢幕關閉時間最短是 1 分鐘，間隔要比它短。
const ACTIVITY_INTERVAL: Duration = Duration::from_secs(20);
const ASSERTION_ON: u32 = 255;
/// 視為在這台 Mac 前面操作，會喚醒螢幕並重新計算關閉時間。
const USER_ACTIVE_LOCAL: u32 = 0;

// 宣告來自 <IOKit/pwr_mgt/IOPMLib.h> 與 <IOKit/ps/IOPowerSources.h>。
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        kind: &CFString,
        level: u32,
        name: &CFString,
        assertion: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(assertion: u32) -> i32;
    fn IOPSCopyPowerSourcesInfo() -> Option<std::ptr::NonNull<CFType>>;
    fn IOPSGetProvidingPowerSourceType(snapshot: *const c_void) -> Option<&'static CFString>;
    fn IOPMAssertionDeclareUserActivity(name: &CFString, kind: u32, assertion: *mut u32) -> i32;
}

/// 目前是否使用外接電源。無法判斷時視為電池，避免耗盡電量。
pub fn is_plugged_in() -> bool {
    unsafe {
        let Some(snapshot) = IOPSCopyPowerSourcesInfo() else {
            return false;
        };
        let snapshot = CFRetained::from_raw(snapshot);
        let source = IOPSGetProvidingPowerSourceType((&raw const *snapshot).cast());
        source.is_some_and(|source| source.to_string() == "AC Power")
    }
}

/// 防止系統自動睡眠，捨棄時恢復。螢幕仍會照常關閉，手動睡眠也仍然有效。
pub struct KeepAwake(u32);

impl KeepAwake {
    pub fn start() -> Result<Self> {
        let kind = CFString::from_static_str("PreventUserIdleSystemSleep");
        let name = CFString::from_static_str("Nearseat: connections allowed");
        let mut assertion = 0;
        let status =
            unsafe { IOPMAssertionCreateWithName(&kind, ASSERTION_ON, &name, &mut assertion) };
        ensure!(status == 0, "無法防止 Mac 睡眠（{status}）");
        Ok(Self(assertion))
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        unsafe { IOPMAssertionRelease(self.0) };
    }
}

/// 把遠端操作視為使用這台 Mac，螢幕才不會在操作中關閉。
#[derive(Default)]
pub struct Activity {
    declared: Option<Instant>,
    /// 系統回傳的編號，之後延長同一筆紀錄。
    assertion: u32,
}

impl Activity {
    /// 可以在每次輸入時呼叫，間隔太短時不做任何事。
    pub fn declare(&mut self) {
        let recent = |time: Instant| time.elapsed() < ACTIVITY_INTERVAL;
        if self.declared.is_some_and(recent) {
            return;
        }
        self.declared = Some(Instant::now());
        let name = CFString::from_static_str("Nearseat: remote input");
        let status = unsafe {
            IOPMAssertionDeclareUserActivity(&name, USER_ACTIVE_LOCAL, &mut self.assertion)
        };
        if status != 0 {
            eprintln!("無法喚醒螢幕（{status}）");
        }
    }
}
