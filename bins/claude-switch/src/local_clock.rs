//! Local wall time for an instant, by the rules the system's time zone has for that date
//! (daylight saving included), on Windows, Linux and macOS.
use mdshared_app::fmt::Civil;

pub fn at(secs: i64) -> Civil {
    #[cfg(windows)]
    if let Some(local) = windows_time(secs, None) {
        return local;
    }
    #[cfg(unix)]
    if let Some(local) = unix_time(secs) {
        return local;
    }
    Civil::from_unix(secs, claude_switch_core::clock::local_offset_minutes())
}

/// The day of a clock's reading, "2026-11-24".
pub fn date(c: Civil) -> String {
    format!("{:04}-{:02}-{:02}", c.year, c.month, c.day)
}

/// The local day and minute of an instant, "2026-11-24 14:03".
pub fn date_time(secs: i64) -> String {
    let c = at(secs);
    format!("{} {:02}:{:02}", date(c), c.hour, c.minute)
}

/// The local time of day of a transcript's timestamp, "14:03:09".
pub fn time_of_day(timestamp: &str) -> Option<String> {
    time_of_day_by(timestamp, at)
}

/// [`time_of_day`] by `clock`, which gives the local time of an instant.
pub(crate) fn time_of_day_by(timestamp: &str, clock: impl Fn(i64) -> Civil) -> Option<String> {
    let ms = claude_switch_core::transcript::timestamp_ms(timestamp)?;
    let Civil { hour, minute, second, .. } = clock(ms.div_euclid(1000));
    Some(format!("{hour:02}:{minute:02}:{second:02}"))
}

#[cfg(unix)]
fn unix_time(secs: i64) -> Option<Civil> {
    let out = claude_switch_core::clock::unix_local(secs)?;
    Some(Civil {
        year: i64::from(out.tm_year) + 1900,
        month: (out.tm_mon + 1) as u8,
        day: out.tm_mday as u8,
        hour: out.tm_hour as u8,
        minute: out.tm_min as u8,
        second: out.tm_sec as u8,
        weekday: ((out.tm_wday + 6) % 7) as u8,
    })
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

/// The zone is the process's own, so each one is tried in a child process: setting `TZ` here
/// would change the clock under the tests that run beside this one.
#[cfg(all(unix, test))]
#[test]
fn a_messages_own_instant_is_told_by_the_unix_zones_rules_for_that_date() {
    const CHILD: &str = "CLAUDE_SWITCH_TEST_LOCAL_CLOCK";
    if let Ok(cases) = std::env::var(CHILD) {
        for case in cases.split(';') {
            let (stamp, want) = case.split_once('=').unwrap();
            let secs = claude_switch_core::transcript::timestamp_ms(stamp).unwrap() / 1000;
            let Civil { year, month, day, weekday, .. } = at(secs);
            let time = time_of_day(stamp).unwrap();
            assert_eq!(format!("{year:04}-{month:02}-{day:02} {time} {weekday}"), want, "{stamp}");
            assert_eq!(date_time(secs), want[..16], "{stamp}");
        }
        // The zone changes while the program runs. This process runs no other test.
        unsafe { std::env::set_var("TZ", "XXX-7") };
        assert_eq!(date_time(0), "1970-01-01 07:00");
        return;
    }
    // The rules are written out, so no zone database is needed. Weekdays count from Monday, 0.
    for (zone, cases) in [
        // Central Europe: an hour ahead in winter, two in summer.
        (
            "CET-1CEST,M3.5.0,M10.5.0/3",
            "2026-01-15T23:30:05Z=2026-01-16 00:30:05 4;2026-07-01T22:30:05Z=2026-07-02 00:30:05 3;\
             2026-03-29T00:59:00Z=2026-03-29 01:59:00 6;2026-03-29T01:00:00Z=2026-03-29 03:00:00 6",
        ),
        // Nepal: 5 hours 45 minutes ahead.
        ("<+0545>-5:45", "2026-12-22T12:05:00Z=2026-12-22 17:50:00 1"),
    ] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "local_clock::a_messages_own_instant_is_told_by_the_unix_zones_rules_for_that_date"])
            .env("TZ", zone)
            .env(CHILD, cases)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{zone}: {said}");
    }
}
