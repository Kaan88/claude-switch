//! Local wall time for an instant, including the Windows zone's rules for that date.
use mdshared_app::fmt::Civil;

pub fn at(secs: i64) -> Civil {
    #[cfg(windows)]
    if let Some(local) = windows_time(secs) {
        return local;
    }
    Civil::from_unix(secs, claude_switch_core::clock::local_offset_minutes())
}

#[cfg(windows)]
fn windows_time(secs: i64) -> Option<Civil> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTimeEx;

    let utc = Civil::from_unix(secs, 0);
    let input = SYSTEMTIME {
        wYear: u16::try_from(utc.year).ok()?,
        wMonth: utc.month.into(),
        wDay: utc.day.into(),
        wHour: utc.hour.into(),
        wMinute: utc.minute.into(),
        wSecond: utc.second.into(),
        ..Default::default()
    };
    let mut output = SYSTEMTIME::default();
    // SAFETY: null selects the system zone; input and output are distinct live SYSTEMTIME values.
    if unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &input, &mut output) } == 0 {
        return None;
    }
    Some(Civil {
        year: output.wYear.into(),
        month: output.wMonth as u8,
        day: output.wDay as u8,
        hour: output.wHour as u8,
        minute: output.wMinute as u8,
        second: output.wSecond as u8,
        weekday: ((output.wDayOfWeek + 6) % 7) as u8,
    })
}
