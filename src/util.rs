//! Small helpers: time and calendar dates, SHA-1, base64url, form encoding.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// A calendar date (proleptic Gregorian), without a time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    pub year: i64,
    pub month: u32,
    pub day: u32,
}

impl Date {
    pub fn new(year: i64, month: u32, day: u32) -> Option<Self> {
        let d = Date { year, month, day };
        ((1..=12).contains(&month) && day >= 1 && Date::from_days(d.days()) == d).then_some(d)
    }

    /// `YYYY-MM-DD`; `None` when malformed or not a real day.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().splitn(3, '-');
        let year = parts.next()?.parse().ok()?;
        let month = parts.next()?.parse().ok()?;
        let day = parts.next()?.parse().ok()?;
        Date::new(year, month, day)
    }

    /// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
    pub fn days(&self) -> i64 {
        let y = if self.month <= 2 {
            self.year - 1
        } else {
            self.year
        };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let m = i64::from(self.month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    pub fn from_days(days: i64) -> Self {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        Date {
            year: yoe + era * 400 + i64::from(month <= 2),
            month,
            day,
        }
    }

    pub fn add_days(&self, n: i64) -> Self {
        Date::from_days(self.days() + n)
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// How instants are turned into local dates and times. Klereo speaks in Unix seconds;
/// tools speak in the pool's local time, assumed to be this machine's (no tz database).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// This machine's time zone, through libc.
    Local,
    /// A fixed offset from UTC in seconds: deterministic, for tests.
    #[cfg_attr(not(test), allow(dead_code))]
    Fixed(i64),
}

impl Zone {
    /// The local date and minute of the day at `unix`.
    pub fn date_and_minute(&self, unix: i64) -> (Date, u32) {
        match self {
            Zone::Fixed(offset) => {
                let local = unix + offset;
                (
                    Date::from_days(local.div_euclid(86_400)),
                    (local.rem_euclid(86_400) / 60) as u32,
                )
            }
            Zone::Local => {
                let t = unix as libc::time_t;
                // SAFETY: `localtime_r` fills the zero-initialised struct it is given and
                // touches nothing else; a null return leaves it zeroed, caught below.
                let tm = unsafe {
                    let mut tm: libc::tm = std::mem::zeroed();
                    libc::localtime_r(&t, &mut tm);
                    tm
                };
                let date = Date::new(
                    i64::from(tm.tm_year) + 1900,
                    (tm.tm_mon + 1) as u32,
                    tm.tm_mday as u32,
                )
                .unwrap_or_else(|| Date::from_days(unix.div_euclid(86_400)));
                (date, (tm.tm_hour * 60 + tm.tm_min) as u32)
            }
        }
    }

    /// Unix time of local midnight at the start of `date`.
    pub fn midnight(&self, date: Date) -> i64 {
        match self {
            Zone::Fixed(offset) => date.days() * 86_400 - offset,
            Zone::Local => {
                // SAFETY: `mktime` reads the struct it is given and normalises it in
                // place; `tm_isdst = -1` lets libc decide whether DST applies that day.
                let t = unsafe {
                    let mut tm: libc::tm = std::mem::zeroed();
                    tm.tm_year = (date.year - 1900) as libc::c_int;
                    tm.tm_mon = date.month as libc::c_int - 1;
                    tm.tm_mday = date.day as libc::c_int;
                    tm.tm_isdst = -1;
                    libc::mktime(&mut tm)
                };
                if t == -1 {
                    date.days() * 86_400
                } else {
                    t as i64
                }
            }
        }
    }

    /// `YYYY-MM-DD HH:MM`, local.
    pub fn stamp(&self, unix: i64) -> String {
        let (date, minute) = self.date_and_minute(unix);
        format!("{date} {:02}:{:02}", minute / 60, minute % 60)
    }
}

/// Round to `digits` decimals, so the model does not get `7.200000286102295`.
pub fn round(x: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (x * p).round() / p
}

/// SHA-1 of `bytes` as lowercase hex (FIPS 180-4). Klereo Connect takes the password as
/// its SHA-1: this is the web app's own `sha1()`, not a security measure of this server.
pub fn sha1_hex(bytes: &[u8]) -> String {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut message = bytes.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((bytes.len() as u64) * 8).to_be_bytes());

    for block in message.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (state, value) in h.iter_mut().zip([a, b, c, d, e]) {
            *state = state.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

/// Unpadded base64url (RFC 4648 §5): only `[A-Za-z0-9_-]`.
pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()
}

/// Standard base64 (RFC 4648 §4), as the API encodes binary fields.
pub fn b64_decode(text: &str) -> Option<Vec<u8>> {
    STANDARD.decode(text.trim()).ok()
}

/// The `exp` claim (Unix seconds) of a JWT, read without verifying anything: it only
/// tells this client when to sign in again.
pub fn jwt_expiry(jwt: &str) -> Option<i64> {
    let payload = jwt.split('.').nth(1)?;
    let claims: serde_json::Value = serde_json::from_slice(&b64url_decode(payload)?).ok()?;
    claims.get("exp")?.as_i64()
}

/// `application/x-www-form-urlencoded` body.
pub fn form(pairs: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

/// First value of `key` in a form body or a query string (percent-decoded).
#[cfg_attr(not(test), allow(dead_code))]
pub fn query_param(query: &str, key: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.into_owned())
}

/// At most `max` characters of `text`, on one line: for error messages.
pub fn snippet(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_validated_and_shifted() {
        assert_eq!(Date::parse("2026-12-08"), Date::new(2026, 12, 8));
        for bad in ["2026-02-29", "2026-13-01", "2026-12-00", "2026-12", "today"] {
            assert_eq!(Date::parse(bad), None, "{bad}");
        }
        let d = Date::new(2026, 12, 31).unwrap();
        assert_eq!(d.add_days(1).to_string(), "2027-01-01");
        assert_eq!(Date::new(1970, 1, 1).unwrap().days(), 0);
        assert_eq!(Date::from_days(d.days()), d);
    }

    #[test]
    fn a_fixed_zone_converts_both_ways() {
        let zone = Zone::Fixed(3600);
        let date = Date::new(2026, 12, 9).unwrap();
        let midnight = zone.midnight(date);
        assert_eq!(midnight, date.days() * 86_400 - 3600);
        assert_eq!(zone.date_and_minute(midnight), (date, 0));
        assert_eq!(zone.stamp(midnight + 9 * 3600 + 5 * 60), "2026-12-09 09:05");
        assert_eq!(zone.stamp(midnight - 60), "2026-12-08 23:59");
    }

    #[test]
    fn the_local_zone_is_consistent_with_itself() {
        let zone = Zone::Local;
        let (date, minute) = zone.date_and_minute(now_unix());
        assert!(date.year >= 2026 && minute < 1440);
        let midnight = zone.midnight(date);
        assert_eq!(zone.date_and_minute(midnight), (date, 0));
        assert!((0..=25 * 3600).contains(&(now_unix() - midnight)));
    }

    #[test]
    fn sha1_matches_the_reference_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // Longer than one block, and a multi-byte character.
        assert_eq!(
            sha1_hex("é".repeat(100).as_bytes()).len(),
            40,
            "always 20 bytes of hex"
        );
        assert_eq!(
            sha1_hex(&[b'a'; 1000]),
            "291e9a6c66994949b57ba5e650361e98fc36b1ba"
        );
    }

    #[test]
    fn reads_the_expiry_of_a_jwt() {
        let payload = b64url(br#"{"iss":"x","iat":1796800000,"exp":1797404800}"#);
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{payload}.signature");
        assert_eq!(jwt_expiry(&jwt), Some(1_797_404_800));
        assert_eq!(jwt_expiry("not-a-jwt"), None);
        assert_eq!(jwt_expiry("a.!!.c"), None);
    }

    #[test]
    fn form_encodes_reserved_characters() {
        let body = form(&[("login", "jane doe"), ("x", "a&b=c/é")]);
        assert_eq!(body, "login=jane+doe&x=a%26b%3Dc%2F%C3%A9");
        assert_eq!(query_param(&body, "x").as_deref(), Some("a&b=c/é"));
        assert_eq!(query_param(&body, "missing"), None);
    }

    #[test]
    fn rounds_and_cuts() {
        assert_eq!(round(7.200000286102295, 2), 7.2);
        assert_eq!(snippet("a\n  b\tc", 10), "a b c");
        assert_eq!(snippet("abcdefgh", 3), "abc…");
    }
}
