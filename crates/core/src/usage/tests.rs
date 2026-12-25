use super::*;
use crate::util::testing::{TempDir, put};

#[test]
fn credentials_are_read_fresh_and_never_changed_or_debugged() {
    let t = TempDir::new("usage-token");
    let dir = t.roots().primary_cli_dir();
    let p = dir.join(".credentials.json");
    assert_eq!(read_token(&dir, 0).unwrap_err(), Error::NoFile);
    put(&p, r#"{"other":123}"#);
    assert_eq!(read_token(&dir, 0).unwrap_err(), Error::NotLoggedIn);
    put(&p, r#"{"claudeAiOauth":{"accessToken":"secret\r\nbad","expiresAt":100}}"#);
    assert_eq!(read_token(&dir, 0).unwrap_err(), Error::NotUnderstood);
    let one = r#"{"claudeAiOauth":{"accessToken":"synthetic-first","expiresAt":100,"ignored":"anything"}}"#;
    put(&p, one);
    let token = read_token(&dir, 99).unwrap();
    assert_eq!(format!("{token:?}"), "<token>");
    assert_eq!(token.bearer(99), Ok("synthetic-first"));
    assert_eq!(token.bearer(100), Err(Error::Expired));
    assert_eq!(read_token(&dir, 100).unwrap_err(), Error::Expired);
    assert_eq!(fs::read_to_string(&p).unwrap(), one);
    let two = one.replace("first", "second");
    put(&p, &two);
    assert_eq!(read_token(&dir, 99).unwrap().bearer(99), Ok("synthetic-second"));
    assert_eq!(fs::read_to_string(&p).unwrap(), two);
    put(&p, r#"{"claudeAiOauth":{"accessToken":"must-not-leak","expiresAt":"invalid"}}"#);
    assert_eq!(read_token(&dir, 0).unwrap_err(), Error::NotUnderstood);
}

#[test]
fn credentials_extract_only_access_token_and_expiry_and_usage_labels_share_the_same_limits() {
    let token = parse_token(
        br#"{"private":{"tokens":["unrelated"]},"claudeAiOauth":{"refreshToken":"fake","accessToken":"tok\u0065n","expiresAt":100}}"#,
        0,
    ).unwrap();
    assert_eq!(token.bearer(99), Ok("token"));
    let legacy = json!({
        "seven_day": {"utilization": 12},
        "new\nlimit": {"utilization": 13},
        "seven_day_\tbad": {"utilization": 15},
        ("x".repeat(257)): {"utilization": 14},
    });
    let modern =
        json!({"limits":[{"kind":"seven_day_long","scope":{"model":{"display_name":"z".repeat(256)}},"percent":88}]});
    let reading = |v: Value| token.reading(v.to_string().as_bytes(), 0).unwrap().limits;
    assert_eq!(reading(legacy), [Limit::legacy("seven_day", 12.0, None)]);
    assert!(reading(modern).is_empty());
}

#[test]
fn local_settings_contention_does_not_back_off_manual_refresh() {
    let now = Instant::now();
    let mut attempt = Attempt::default();
    attempt.start(now);
    attempt.finish(now, Err(Error::SettingsBusy));
    assert!(attempt.allowed(Demand::Refresh, now, None));
    assert_eq!(attempt.error(), Some(Error::SettingsBusy));
}

#[test]
fn tolerant_limits_remain_sorted_and_only_normalized_data_survives() {
    let token = Token { value: b"synthetic-token".to_vec(), expires_at: 100 };
    let limits = token
        .reading(
            br#"{
        "z_future":{"utilization":1e400},
        "extra_usage":{"utilization":42.5,"resets_at":"garbage","extra":"synthetic-token"},
        "seven_day_sonnet":{"utilization":23,"resets_at":"1970-01-02T04:30:00.123+04:30"},
        "seven_day":{"utilization":79.9,"resets_at":null},
        "five_hour":{"utilization":-1,"resets_at":"2024-02-29T00:00:00Z"},
        "seven_day_opus":{"utilization":80},
        "bad":null,"other":[],"f":{"utilization":"12"},"g":{"foo":2},"large":1e990,
        "\u0073ynthetic-token":{"utilization":53}
     }"#,
            0,
        )
        .unwrap()
        .limits;
    assert_eq!(
        limits.iter().map(|l| l.label.as_str()).collect::<Vec<_>>(),
        ["Session", "Week", "Week, Opus", "Week, Sonnet", "extra usage", "z future"]
    );
    assert_eq!(limits.iter().map(|l| l.used).collect::<Vec<_>>(), [0.0, 79.9, 80.0, 23.0, 42.5, 100.0]);
    assert_eq!(limits[0].reset, Some(1_709_164_800));
    assert_eq!(limits[3].reset, Some(86_400));
    assert_eq!(limits[4].reset, None);
    assert_eq!(timestamp("2023-02-29T00:00:00Z"), None);
    assert_eq!(timestamp("1970-01-01T00:00:00-01:30"), Some(5400));
    assert_eq!(timestamp("1970-01-01T00:00:00.++01:30"), None);
    assert_eq!(token.reading(b"[]", 0), Err(Error::NotUnderstood));
    assert_eq!(token.reading(b"no", 0), Err(Error::NotUnderstood));
    assert!(token.reading(b"{}", 0).unwrap().limits.is_empty());
}

#[test]
fn cache_atomically_replaces_the_file_with_just_measurements() {
    let t = TempDir::new("usage-cache");
    let path = t.roots().config_file().with_file_name(CACHE_NAME);
    assert!(load_cache(&path).is_empty());
    let token = Token { value: b"synthetic-token".to_vec(), expires_at: 100 };
    let reading = token.reading(br#"{"five_hour":{"utilization":42.5,"resets_at":"1970-01-01T00:00:34Z","other":"synthetic-token"},"synthetic-token":{"utilization":99}}"#, 7).unwrap();
    let readings = Cache::from([("main".into(), reading)]);
    save_cache(&path, &Cache::new()).unwrap();
    put(&path, r#"{"main":{"read_at":7,"limits":{"five_hour":{"used":42.5,"reset":34}}}}"#);
    assert_eq!(load_cache(&path), readings);
    save_cache(&path, &readings).unwrap();
    assert_eq!(load_cache(&path), readings);
    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"main":{"read_at":7,"limits":[{"label":"Session","slot":"session","used":42.5,"reset":34,"severity":""}],"breakdown":[]}})
    );
    assert!(
        !fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "tmp"))
    );
}

#[test]
fn stale_windows_cannot_drop_another_accounts_reading_or_roll_back_a_newer_one() {
    let t = TempDir::new("usage-cache-merge");
    let path = t.roots().config_file().with_file_name(CACHE_NAME);
    let row = |read_at| Reading { read_at, limits: Vec::new(), breakdown: Vec::new(), extra: false };
    save_cache(&path, &Cache::from([("main".into(), row(9))])).unwrap();
    save_cache(&path, &Cache::from([("main".into(), row(4)), ("work".into(), row(7))])).unwrap();
    assert_eq!(load_cache(&path), Cache::from([("main".into(), row(9)), ("work".into(), row(7))]));
}

#[test]
fn modern_limits_win_and_breakdown_and_severity_survive_the_cache() {
    let token = Token { value: b"synthetic-token".to_vec(), expires_at: 100 };
    let reading = token.reading(br#"{
        "five_hour":{"utilization":99},
        "limits":[
            {"kind":"main_session","percent":22,"severity":"normal","scope":null},
            {"kind":"rolling_week","percent":31,"severity":"ok","scope":null},
            {"group":"seven_day","kind":"quota","percent":44,"severity":"close","resets_at":"1970-01-02T00:00:00Z","scope":{"model":{"display_name":"Model X"}}},
            {"kind":"burst_limit","percent":19,"scope":{"model":{"display_name":"Model Y"}}},
            {"kind":"other_limit","percent":88,"severity":"none","is_active":false}
        ],
        "seven_day_breakdown":{"rows":[
            {"display_name":"First","percent":100,"percent_of_limit":10},
            {"display_name":"Second","percent":5,"percent_of_limit":30},
            {"display_name":"synthetic-token","percent_of_limit":90},
            {"display_name":"Three","percent_of_limit":3},{"display_name":"Four","percent_of_limit":4},
            {"display_name":"Five","percent_of_limit":5},{"display_name":"Six","percent_of_limit":6},
            {"display_name":"Seven","percent_of_limit":1}
        ]}
    }"#, 12).unwrap();
    assert_eq!(
        reading.limits.iter().map(|l| (l.label.as_str(), l.slot, l.used, l.warning())).collect::<Vec<_>>(),
        [
            ("Session", Slot::Session, 22.0, false),
            ("Week", Slot::Week, 31.0, false),
            ("Burst limit, Model Y", Slot::Model, 19.0, false),
            ("Week, Model X", Slot::Model, 44.0, true),
            ("Other limit", Slot::Other, 88.0, true),
        ]
    );
    assert_eq!((reading.limits[3].reset, reading.limits[3].severity.as_str()), (Some(86400), "close"));
    assert_eq!(
        reading.breakdown.iter().filter_map(|r| r.percent).collect::<Vec<_>>(),
        [30.0, 10.0, 6.0, 5.0, 4.0, 3.0]
    );
    let dir = TempDir::new("modern-usage-cache");
    let path = dir.roots().config_file().with_file_name(CACHE_NAME);
    let cache = Cache::from([("main".into(), reading)]);
    save_cache(&path, &cache).unwrap();
    assert_eq!(load_cache(&path), cache);
    assert!(!fs::read_to_string(&path).unwrap().contains("synthetic-token"));
}

#[test]
fn paid_extra_usage_is_kept_only_while_it_is_on_and_not_used_up() {
    let read = |extra: Value| {
        let body = json!({"limits":[{"kind":"seven_day", "percent":100}], "extra_usage":extra});
        decode(body.to_string().as_bytes(), "fixture-token", 3).unwrap()
    };
    for (extra, left) in [
        (json!({"is_enabled":true, "monthly_limit":5000, "used_credits":1250.0, "utilization":25.0}), true),
        (json!({"is_enabled":true, "monthly_limit":null, "used_credits":1250.0, "utilization":null}), true),
        (json!({"is_enabled":true, "monthly_limit":5000, "used_credits":5000.0, "utilization":100.0}), false),
        (json!({"is_enabled":false, "monthly_limit":null, "used_credits":null, "utilization":null}), false),
        (json!({"utilization":25.0}), false),
        (Value::Null, false),
    ] {
        let reading = read(extra.clone());
        assert_eq!(reading.extra, left, "{extra}");
        let dir = TempDir::new("usage-extra");
        let path = dir.roots().config_file().with_file_name(CACHE_NAME);
        let cache = Cache::from([("main".into(), reading)]);
        save_cache(&path, &cache).unwrap();
        assert_eq!(load_cache(&path), cache, "{extra}");
    }
}

#[test]
fn a_legacy_session_fills_only_a_gap_in_the_modern_limits() {
    let read = |limits: Value| {
        decode(
            json!({
                "five_hour": {"utilization": 0, "resets_at": "1970-01-02T00:00:00Z"},
                "seven_day": {"utilization": 99},
                "limits": limits
            })
            .to_string()
            .as_bytes(),
            "fixture-token",
            0,
        )
        .unwrap()
        .limits
    };
    let modern_week = json!({"kind":"rolling_week", "percent":32});
    let fallback = read(json!([modern_week]));
    assert_eq!(fallback[0], Limit::legacy("five_hour", 0.0, Some(86_400)));
    assert_eq!((fallback[1].slot, fallback[1].used), (Slot::Week, 32.0));
    let modern = read(json!([
        modern_week, {"kind":"quota", "group":"five-hour", "percent":17, "is_active":false}
    ]));
    assert_eq!(modern.len(), 2);
    assert_eq!(modern[0], Limit::legacy("five_hour", 17.0, None));
}

#[test]
fn breakdown_retains_names_without_guessing_percentages_and_caches_them() {
    let reading = decode(
        br#"{"seven_day_breakdown":{"rows":[
            {"display_name":"Chats","percent_of_limit":12.8},
            {"display_name":"Claude Code","percent_of_limit":0},
            {"display_name":"Cowork","percent_of_limit":null,"percent":85},
            {"display_name":"Other","percent_of_limit":"not numeric"}
        ]}}"#,
        "fixture-token",
        42,
    )
    .unwrap();
    assert_eq!(
        reading.breakdown.iter().map(|r| (r.label.as_str(), r.percent)).collect::<Vec<_>>(),
        [("Chats", Some(12.8)), ("Claude Code", Some(0.0)), ("Cowork", None), ("Other", None)]
    );
    let dir = TempDir::new("usage-without-breakdown-figures");
    let path = dir.roots().config_file().with_file_name(CACHE_NAME);
    let cache = Cache::from([("main".into(), reading)]);
    save_cache(&path, &cache).unwrap();
    assert_eq!(load_cache(&path), cache);
}

#[test]
fn replacing_cache_does_not_write_through_a_hard_link() {
    let t = TempDir::new("usage-cache-link");
    let path = t.roots().config_file().with_file_name(CACHE_NAME);
    let other = path.with_file_name("generated-original");
    put(&other, "{}");
    fs::hard_link(&other, &path).unwrap();
    save_cache(&path, &Cache::new()).unwrap();
    assert_eq!(fs::read(&other).unwrap(), b"{}");
    assert_eq!(fs::read(&path).unwrap(), b"{}\n");
}

#[test]
fn on_demand_throttle_has_distinct_automatic_manual_and_failure_floors() {
    let now = Instant::now();
    let later = |s| now + Duration::from_secs(s);
    let mut a = Attempt::default();
    let auto = Demand::Automatic;
    let manual = Demand::Refresh;
    assert!(!a.allowed(auto, now, Some(Duration::from_secs(299))));
    assert!(a.allowed(auto, now, Some(Duration::from_secs(300))));
    assert!(!a.allowed(manual, now, Some(Duration::from_secs(29))));
    assert!(a.allowed(manual, now, Some(Duration::from_secs(30))));
    a.start(now);
    assert!(!a.allowed(manual, later(2000), None));
    a.finish(later(1), Ok(()));
    assert!(!a.allowed(manual, later(29), None));
    assert!(a.allowed(manual, later(30), Some(Duration::ZERO)));
    assert!(!a.allowed(auto, later(299), None));
    assert!(a.allowed(auto, later(300), None));
    for (failure, seconds) in [(Error::Network, 300), (Error::Http(429), 1800)] {
        let mut b = Attempt::default();
        b.start(now);
        b.finish(later(10), Err(failure));
        for demand in [auto, manual, Demand::SignIn] {
            assert!(!b.allowed(demand, later(seconds + 9), None));
            assert!(b.allowed(demand, later(seconds + 10), None));
        }
    }
}

#[test]
fn only_explicit_demands_bypass_the_cooldown_for_local_login_misses() {
    let now = Instant::now();
    for error in [Error::NoFile, Error::NotLoggedIn, Error::Expired] {
        let mut attempt = Attempt::default();
        attempt.start(now);
        attempt.finish(now, Err(error));
        let fresh_cache = Some(Duration::ZERO);
        assert!(!attempt.allowed(Demand::Automatic, now, fresh_cache));
        assert!(attempt.allowed(Demand::Refresh, now, fresh_cache));
        assert!(attempt.allowed(Demand::SignIn, now, fresh_cache));
    }
}

#[test]
fn like_claude_code_an_unreadable_or_garbled_keychain_item_falls_back_to_the_file() {
    use crate::keychain::ReadError;
    let login = |name: &str| {
        let json = format!(r#"{{"claudeAiOauth":{{"accessToken":"{name}","expiresAt":100}}}}"#);
        parse_token(json.as_bytes(), 0)
    };
    let bearer = |r: Result<Token, Error>| r.map(|t| t.value().to_owned());
    let locked = || Item::Unreadable(ReadError::Exited(36));

    // A Keychain item that parses is the login, even beside a file.
    assert_eq!(bearer(choose(Item::Login(login("keychain")), || login("file"))), Ok("keychain".into()));
    assert_eq!(choose(Item::Login(Err(Error::NotLoggedIn)), || login("file")).unwrap_err(), Error::NotLoggedIn);
    // No item: the file decides.
    assert_eq!(bearer(choose(Item::None, || login("file"))), Ok("file".into()));
    assert_eq!(choose(Item::None, || Err(Error::NoFile)).unwrap_err(), Error::NoFile);
    // A locked Keychain (an SSH session): the file's login is used.
    assert_eq!(bearer(choose(locked(), || login("file"))), Ok("file".into()));
    // ... and with no usable file, the Keychain problem is what is reported, whatever the file says.
    for file in [Error::NoFile, Error::NotLoggedIn, Error::Expired, Error::NotUnderstood] {
        assert_eq!(choose(locked(), || Err(file)).unwrap_err(), Error::Keychain(ReadError::Exited(36)));
    }
    // An item that is not JSON is no item, and with no usable file it is `NotUnderstood`.
    assert!(matches!(item_of(b"not json", 0), Item::Garbled));
    assert_eq!(bearer(choose(item_of(b"not json", 0), || login("file"))), Ok("file".into()));
    assert_eq!(choose(item_of(b"", 0), || Err(Error::NoFile)).unwrap_err(), Error::NotUnderstood);
    // JSON without a login is the item's answer, not a reason to read the file.
    assert!(matches!(item_of(br#"{"other":1}"#, 0), Item::Login(Err(Error::NotLoggedIn))));
}

#[test]
fn an_explicit_refresh_retries_a_keychain_error() {
    let mut attempt = Attempt::default();
    let now = Instant::now();
    attempt.start(now);
    attempt.finish(now, Err(Error::Keychain(crate::keychain::ReadError::Exited(36))));
    assert!(attempt.allowed(Demand::Refresh, now, None));
    assert!(!attempt.allowed(Demand::Automatic, now, None));
}
