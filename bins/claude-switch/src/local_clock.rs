//! Local wall time for an instant, including the Windows zone's rules for that date.
use mdshared_app::fmt::Civil;

pub fn at(secs: i64) -> Civil {
    #[cfg(windows)]
    if let Some(local) = windows_time(secs, None) {
        return local;
    }
    Civil::from_unix(secs, claude_switch_core::clock::local_offset_minutes())
}

/// The local time of day of a transcript's timestamp, "14:03:09".
pub fn time_of_day(timestamp: &str) -> Option<String> {
    let ms = claude_switch_core::transcript::timestamp_ms(timestamp)?;
    let Civil { hour, minute, second, .. } = at(ms.div_euclid(1000));
    Some(format!("{hour:02}:{minute:02}:{second:02}"))
}

#[cfg(windows)]
fn windows_time(
    secs: i64,
    zone: Option<&windows_sys::Win32::System::Time::DYNAMIC_TIME_ZONE_INFORMATION>,
) -> Option<Civil> {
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
    let zone = zone.map_or(std::ptr::null(), std::ptr::from_ref);
    // SAFETY: zone is borrowed or null (the system zone); input and output are distinct live values.
    if unsafe { SystemTimeToTzSpecificLocalTimeEx(zone, &input, &mut output) } == 0 {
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

#[cfg(all(windows, test))]
#[test]
fn a_messages_own_instant_selects_the_windows_daylight_saving_offset() {
    use windows_sys::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation};
    let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
    for i in 0.. {
        // SAFETY: one writable zone structure; enumeration only reads the installed zone database.
        assert_eq!(unsafe { EnumDynamicTimeZoneInformation(i, &mut zone) }, 0, "Eastern Standard Time not found");
        let key = zone.TimeZoneKeyName.split(|c| *c == 0).next().unwrap();
        if key.iter().copied().eq("Eastern Standard Time".encode_utf16()) {
            break;
        }
    }
    let clock = |utc| {
        let secs = claude_switch_core::transcript::timestamp_ms(utc).unwrap() / 1000;
        let local = windows_time(secs, Some(&zone)).unwrap();
        (local.hour, local.minute)
    };
    assert_eq!(clock("2026-03-08T06:59:00Z"), (1, 59));
    assert_eq!(clock("2026-03-08T07:00:00Z"), (3, 0));
    assert_eq!(clock("2026-11-01T05:30:00Z"), (1, 30));
    assert_eq!(clock("2026-11-01T06:30:00Z"), (1, 30));
}
