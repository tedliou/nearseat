//! 透過 Windows 內建的 DNS-SD 尋找區域網路中的 Mac。

use std::{
    collections::HashMap,
    ffi::c_void,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    ptr,
    sync::{LazyLock, Mutex},
};

use anyhow::{Result, ensure};
use nearseat_protocol::{SERVICE_ID_KEY, SERVICE_TYPE};
use windows::{
    Win32::NetworkManagement::Dns::*,
    core::{HSTRING, PCWSTR, PWSTR},
};

/// 已開始在背景執行，來自 `<winerror.h>`。
const DNS_REQUEST_PENDING: i32 = 9506;

/// 正在公告的 Mac。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mac {
    pub name: String,
    pub address: SocketAddr,
    /// [`nearseat_protocol::identity::Fingerprint::short_id`]，還不能當成身分證明。
    pub id: String,
}

struct State {
    found: HashMap<String, Mac>,
    changed: Box<dyn Fn() + Send>,
}

/// 系統的回呼可能在停止之後才抵達，所以狀態放在全域，不會失效。
static STATE: LazyLock<Mutex<Option<State>>> = LazyLock::new(Mutex::default);

/// 開始尋找，直到程式結束。清單改變時呼叫 `changed`。
pub fn start(changed: impl Fn() + Send + 'static) -> Result<()> {
    *STATE.lock().unwrap() = Some(State {
        found: HashMap::new(),
        changed: Box::new(changed),
    });
    let query = HSTRING::from(format!("{SERVICE_TYPE}.local"));
    let request = DNS_SERVICE_BROWSE_REQUEST {
        Version: DNS_QUERY_REQUEST_VERSION1.0,
        InterfaceIndex: 0,
        QueryName: PCWSTR(query.as_ptr()),
        Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 {
            pBrowseCallback: Some(on_browse),
        },
        pQueryContext: ptr::null_mut(),
    };
    // 瀏覽會持續到程式結束，取消用的資料也要保留到那時候。
    let cancel = Box::leak(Box::<DNS_SERVICE_CANCEL>::default());
    let status = unsafe { DnsServiceBrowse(&request, cancel) };
    ensure!(
        status == DNS_REQUEST_PENDING,
        "無法搜尋區域網路（{status}）"
    );
    Ok(())
}

pub fn found() -> Vec<Mac> {
    let state = STATE.lock().unwrap();
    let mut found: Vec<Mac> = state
        .iter()
        .flat_map(|state| state.found.values().cloned())
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

fn update(change: impl FnOnce(&mut HashMap<String, Mac>)) {
    let mut state = STATE.lock().unwrap();
    let Some(state) = state.as_mut() else { return };
    let before = state.found.clone();
    change(&mut state.found);
    if state.found != before {
        (state.changed)();
    }
}

unsafe extern "system" fn on_browse(
    _status: u32,
    _context: *const c_void,
    records: *const DNS_RECORDW,
) {
    let mut next = records;
    while let Some(record) = unsafe { next.as_ref() } {
        next = record.pNext;
        if record.wType != DNS_TYPE_PTR.0 {
            continue;
        }
        let instance = unsafe { record.Data.PTR.pNameHost };
        let Ok(name) = (unsafe { instance.to_string() }) else {
            continue;
        };
        // 存留時間是 0 表示 Mac 撤回了公告。
        if record.dwTtl == 0 {
            update(|found| {
                found.remove(&name);
            });
        } else {
            resolve(&name);
        }
    }
    if !records.is_null() {
        unsafe { DnsFree(Some(records.cast()), DnsFreeRecordList) };
    }
}

/// 查詢位址、連接埠與 TXT 紀錄。
fn resolve(instance: &str) {
    let name = HSTRING::from(instance);
    let request = DNS_SERVICE_RESOLVE_REQUEST {
        Version: DNS_QUERY_REQUEST_VERSION1.0,
        InterfaceIndex: 0,
        QueryName: PWSTR(name.as_ptr().cast_mut()),
        pResolveCompletionCallback: Some(on_resolve),
        pQueryContext: ptr::null_mut(),
    };
    // 完成之前系統可能會使用這些資料。每次找到 Mac 只有幾十個位元組。
    let cancel = Box::leak(Box::<DNS_SERVICE_CANCEL>::default());
    std::mem::forget(name);
    unsafe { DnsServiceResolve(&request, cancel) };
}

unsafe extern "system" fn on_resolve(
    _status: u32,
    _context: *const c_void,
    instance: *const DNS_SERVICE_INSTANCE,
) {
    let Some(found) = (unsafe { instance.as_ref() }) else {
        return;
    };
    if let Some((key, mac)) = unsafe { read_instance(found) } {
        update(|found| {
            found.insert(key, mac);
        });
    }
    unsafe { DnsServiceFreeInstance(instance) };
}

unsafe fn read_instance(instance: &DNS_SERVICE_INSTANCE) -> Option<(String, Mac)> {
    unsafe {
        let key = instance.pszInstanceName.to_string().ok()?;
        // 完整名稱是「電腦名稱._nearseat._udp.local」。
        let name = key.split(&format!(".{SERVICE_TYPE}")).next()?;
        let address = Ipv4Addr::from(instance.ip4Address.as_ref()?.to_ne_bytes());
        let id = (0..instance.dwPropertyCount as usize).find_map(|index| {
            let key = (*instance.keys.add(index)).to_string().ok()?;
            let value = *instance.values.add(index);
            (key == SERVICE_ID_KEY && !value.is_null()).then(|| value.to_string().ok())?
        })?;
        let mac = Mac {
            name: unescape(name),
            address: SocketAddr::new(IpAddr::V4(address), instance.wPort),
            id,
        };
        Some((key, mac))
    }
}

/// 還原 DNS 名稱裡的跳脫字元：`\032` 是十進位的字元碼，`\.` 是原本的字元。
fn unescape(name: &str) -> String {
    let mut bytes = Vec::with_capacity(name.len());
    let mut rest = name.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let code = rest
            .get(..3)
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| digits.parse::<u8>().ok());
        if let Some(code) = code {
            bytes.push(code);
            rest = &rest[3..];
        } else if let Some((&escaped, tail)) = rest.split_first() {
            bytes.push(escaped);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_escaped_names() {
        assert_eq!(unescape(r"Ted\226\128\153s\032Mac\.1"), "Ted’s Mac.1");
        assert_eq!(unescape("會議室的 Mac"), "會議室的 Mac");
    }
}
