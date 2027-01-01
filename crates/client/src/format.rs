//! 顯示給使用者看的數值格式。

use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::{
        SystemInformation::GetLocalTime,
        Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
    },
};

/// 1601 年到 1970 年的秒數，Windows 的時間從 1601 年起算。
const UNIX_EPOCH_IN_FILETIME: u64 = 11_644_473_600;

/// 1970 年起的秒數換算成 Windows 的時間格式。
pub fn file_time(seconds: u64) -> FILETIME {
    let time = seconds
        .saturating_add(UNIX_EPOCH_IN_FILETIME)
        .saturating_mul(10_000_000);
    FILETIME {
        dwLowDateTime: time as u32,
        dwHighDateTime: (time >> 32) as u32,
    }
}

pub fn byte_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut size = bytes as f64 / 1000.0;
    let mut unit = 0;
    while size >= 1000.0 && unit < UNITS.len() - 1 {
        size /= 1000.0;
        unit += 1;
    }
    // 小檔案與大數字不需要小數。
    if unit == 0 || size >= 100.0 {
        format!("{size:.0} {}", UNITS[unit])
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

/// 上次連線的時間，例如「今天 18:20」。
pub fn last_connected(seconds: u64) -> String {
    let now = unsafe { GetLocalTime() };
    local_time(seconds).map_or_else(|| "不明".into(), |time| relative(&time, &now))
}

fn local_time(seconds: u64) -> Option<SYSTEMTIME> {
    let (mut universal, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&file_time(seconds), &mut universal).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &universal, &mut local).ok()?;
    }
    Some(local)
}

fn relative(time: &SYSTEMTIME, now: &SYSTEMTIME) -> String {
    let same_day =
        |a: &SYSTEMTIME, b: &SYSTEMTIME| (a.wYear, a.wMonth, a.wDay) == (b.wYear, b.wMonth, b.wDay);
    if same_day(time, now) {
        format!("今天 {:02}:{:02}", time.wHour, time.wMinute)
    } else if time.wYear == now.wYear {
        format!("{} 月 {} 日", time.wMonth, time.wDay)
    } else {
        format!("{} 年 {} 月 {} 日", time.wYear, time.wMonth, time.wDay)
    }
}
