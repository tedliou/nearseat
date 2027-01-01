//! 以 Bonjour（DNS-SD）在區域網路公告這台 Mac，由系統的 mDNSResponder 負責回應查詢。

use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr,
};

use anyhow::{Result, ensure};
use nearseat_protocol::{PORT, SERVICE_ID_KEY, SERVICE_TYPE, identity::Fingerprint};
use objc2_core_foundation::{CFRetained, CFString};

// 宣告來自 <dns_sd.h>，由 libSystem 提供。
unsafe extern "C" {
    fn DNSServiceRegister(
        service: *mut *mut c_void,
        flags: u32,
        interface: u32,
        name: *const c_char,
        kind: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port: u16,
        text_length: u16,
        text: *const c_void,
        callback: *const c_void,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceRefDeallocate(service: *mut c_void);
}

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCopyComputerName(
        store: *const c_void,
        encoding: *mut u32,
    ) -> Option<ptr::NonNull<CFString>>;
}

/// 系統設定裡的電腦名稱，和 Bonjour 公告的名稱相同。
pub fn computer_name() -> String {
    let name = unsafe { SCDynamicStoreCopyComputerName(ptr::null(), ptr::null_mut()) };
    name.map_or_else(
        || "Mac".into(),
        |name| unsafe { CFRetained::from_raw(name) }.to_string(),
    )
}

/// 公告中的服務，捨棄時撤回。
pub struct Advertisement(*mut c_void);

// 這個物件只會建立與釋放一次，不會同時從多個執行緒使用。
unsafe impl Send for Advertisement {}

impl Advertisement {
    pub fn start(identity: Fingerprint) -> Result<Self> {
        // TXT 紀錄的每一項前面是一個位元組的長度。
        let entry = format!("{SERVICE_ID_KEY}={}", identity.short_id());
        let text = [&[entry.len() as u8], entry.as_bytes()].concat();
        let kind = CString::new(SERVICE_TYPE)?;
        let kind: &CStr = &kind;
        let mut service = ptr::null_mut();
        let status = unsafe {
            DNSServiceRegister(
                &mut service,
                0,
                0,
                // 使用系統設定裡的電腦名稱。
                ptr::null(),
                kind.as_ptr(),
                ptr::null(),
                ptr::null(),
                PORT.to_be(),
                text.len() as u16,
                text.as_ptr().cast(),
                ptr::null(),
                ptr::null_mut(),
            )
        };
        ensure!(status == 0, "無法在區域網路公告（{status}）");
        Ok(Self(service))
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        unsafe { DNSServiceRefDeallocate(self.0) };
    }
}
