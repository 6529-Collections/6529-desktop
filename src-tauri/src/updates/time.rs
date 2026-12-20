// OWNER: signing
//
// The times and dates a release list writes, as the validator reads them
// (`crates/releases/src/time.rs`): `2026-12-01T00:00:00Z` (UTC, whole
// seconds, always `Z`) and `2026-11-02`. Nothing else is accepted.

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
  let y = if m <= 2 { y - 1 } else { y };
  let era = y.div_euclid(400);
  let yoe = y - era * 400;
  let mp = (i64::from(m) + 9) % 12;
  let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
  let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
  era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: u32) -> u32 {
  match m {
    1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
    4 | 6 | 9 | 11 => 30,
    _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
    _ => 28,
  }
}

fn digits(s: &str) -> Option<u32> {
  if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
    return None;
  }
  s.parse().ok()
}

/// `YYYY-MM-DD` as days since 1970-01-01.
pub fn parse_date(s: &str) -> Option<i64> {
  let b = s.as_bytes();
  if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
    return None;
  }
  let (y, m, d) = (digits(&s[0..4])?, digits(&s[5..7])?, digits(&s[8..10])?);
  let y = i64::from(y);
  if !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
    return None;
  }
  Some(days_from_civil(y, m, d))
}

/// `YYYY-MM-DDTHH:MM:SSZ` as Unix seconds (from 1970 on).
pub fn parse_utc(s: &str) -> Option<u64> {
  let b = s.as_bytes();
  if b.len() != 20 || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
    return None;
  }
  let day = parse_date(&s[0..10])?;
  let (h, mi, se) = (
    digits(&s[11..13])?,
    digits(&s[14..16])?,
    digits(&s[17..19])?,
  );
  if h > 23 || mi > 59 || se > 59 {
    return None;
  }
  u64::try_from(day * 86_400 + i64::from(h * 3600 + mi * 60 + se)).ok()
}
