//! 以 Bonjour（DNS-SD）在區域網路公告這台 Mac，由系統的 mDNSResponder 負責回應查詢。

use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, ensure};
use dispatch2::DispatchQueue;
use nearseat_protocol::{PORT, SERVICE_ID_KEY, SERVICE_TYPE, identity::Fingerprint};
use objc2_core_foundation::{CFRetained, CFString};

type RegisterCallback = unsafe extern "C" fn(
    service: *mut c_void,
    flags: u32,
    error: i32,
    name: *const c_char,
    kind: *const c_char,
    domain: *const c_char,
    context: *mut c_void,
);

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
        callback: RegisterCallback,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceSetDispatchQueue(service: *mut c_void, queue: *const DispatchQueue) -> i32;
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

/// 公告中的服務，捨棄時撤回。結果會送到主執行緒，所以建立與捨棄也要在主執行緒。
pub struct Advertisement {
    service: *mut c_void,
    /// 系統回呼會讀取這個位址，所以要活得比服務久。
    failed: Box<AtomicBool>,
}

// 只在主執行緒建立、使用與捨棄。放進共用狀態需要 Send。
unsafe impl Send for Advertisement {}

impl Advertisement {
    pub fn start(identity: Fingerprint) -> Result<Self> {
        // TXT 紀錄的每一項前面是一個位元組的長度。
        let entry = format!("{SERVICE_ID_KEY}={}", identity.short_id());
        let text = [&[entry.len() as u8], entry.as_bytes()].concat();
        let kind = CString::new(SERVICE_TYPE)?;
        let kind: &CStr = &kind;
        let mut service = ptr::null_mut();
        let failed = Box::new(AtomicBool::new(false));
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
                on_register,
                ptr::from_ref(&*failed).cast_mut().cast(),
            )
        };
        ensure!(status == 0, "無法在區域網路公告（{status}）");
        let advertisement = Self { service, failed };
        let status = unsafe { DNSServiceSetDispatchQueue(service, DispatchQueue::main()) };
        ensure!(status == 0, "無法接收公告結果（{status}）");
        Ok(advertisement)
    }

    /// 系統拒絕或中止了公告，例如還沒有「區域網路」權限。之後要重新建立。
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        unsafe { DNSServiceRefDeallocate(self.service) };
    }
}

unsafe extern "C" fn on_register(
    _service: *mut c_void,
    _flags: u32,
    error: i32,
    _name: *const c_char,
    _kind: *const c_char,
    _domain: *const c_char,
    failed: *mut c_void,
) {
    if error != 0 {
        eprintln!("無法在區域網路公告（{error}）");
        unsafe { &*failed.cast::<AtomicBool>() }.store(true, Ordering::Relaxed);
    }
}
