use kuku::session::new_session_id;

#[test]
fn new_session_id_matches_expected_format() {
    let id = new_session_id();
    assert_eq!(id.len(), 46);
    assert_eq!(id.chars().nth(8), Some('-'));
    assert_eq!(id.chars().nth(13), Some('-'));

    // date part: YYYYMMDD, all digits
    let date = &id[0..8];
    assert!(date.chars().all(|c| c.is_ascii_digit()));
    let year: u32 = date[0..4].parse().unwrap();
    assert!(year >= 2026, "year {year} should be >= 2026");

    // time part: HHmm, all digits
    let hour: u32 = id[9..11].parse().unwrap();
    assert!(hour < 24, "hour {hour} should be < 24");
    let minute: u32 = id[11..13].parse().unwrap();
    assert!(minute < 60, "minute {minute} should be < 60");

    let suffix = uuid::Uuid::parse_str(&id[14..]).unwrap();
    assert_eq!(suffix.get_version_num(), 4);
}

#[test]
fn new_session_id_generates_unique_values() {
    let mut ids = std::collections::HashSet::new();
    for _ in 0..1024 {
        assert!(ids.insert(kuku::session::new_session_id()));
    }
}
