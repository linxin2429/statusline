// 时间：ISO 8601 解析、日期分量、toISOString，以及本地/指定时区的偏移（经 glibc 读系统 tzdb）。
// 时间点统一用 Unix 毫秒（i64）。

/// 日期时间分量（月份 1 起）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateParts {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
    /// 0 = 星期日
    pub weekday: u32,
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 把毫秒值（UTC，或已加上时区偏移的本地值）拆成分量
pub fn parts(ms: i64) -> DateParts {
    let days = ms.div_euclid(86_400_000);
    let ms_of_day = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    DateParts {
        year,
        month: month as u32,
        day: day as u32,
        hour: (ms_of_day / 3_600_000) as u32,
        minute: (ms_of_day / 60_000 % 60) as u32,
        second: (ms_of_day / 1000 % 60) as u32,
        millisecond: (ms_of_day % 1000) as u32,
        weekday: (days + 4).rem_euclid(7) as u32,
    }
}

/// `new Date(ms).toISOString()`，如 `2030-01-01T00:00:00.000Z`
pub fn to_iso(ms: i64) -> String {
    let p = parts(ms);
    let year = if (0..=9999).contains(&p.year) { format!("{:04}", p.year) } else { format!("{:+07}", p.year) };
    format!("{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", p.month, p.day, p.hour, p.minute, p.second, p.millisecond)
}

/// 本地时区（`zone` 为 None 时用进程的 TZ / /etc/localtime）或 IANA 时区在某一 UTC 时刻的偏移（毫秒）。
/// 时区不存在时返回 None。指定时区时临时设置 TZ，Claude Code 模式是单线程的。
pub fn zone_offset_ms(zone: Option<&str>, utc_ms: i64) -> Option<i64> {
    let secs = utc_ms.div_euclid(1000) as libc::time_t;
    let read = || {
        // SAFETY: tm 由 localtime_r 填写；secs 是有效的 time_t
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&secs, &mut tm).is_null() {
                return None;
            }
            Some(tm.tm_gmtoff * 1000)
        }
    };
    let Some(zone) = zone else {
        return read();
    };
    if zone == "UTC" || zone == "Etc/UTC" {
        return Some(0);
    }
    let tzdir = std::env::var("TZDIR").unwrap_or_else(|_| "/usr/share/zoneinfo".to_string());
    if zone.is_empty() || zone.starts_with('/') || zone.contains("..") || !std::path::Path::new(&format!("{tzdir}/{zone}")).is_file() {
        return None;
    }
    let saved = std::env::var_os("TZ");
    // SAFETY: Claude Code 模式只有主线程，修改 TZ 后立即恢复
    unsafe {
        std::env::set_var("TZ", format!(":{zone}"));
        tzset();
    }
    let result = read();
    unsafe {
        match saved {
            Some(v) => std::env::set_var("TZ", v),
            None => std::env::remove_var("TZ"),
        }
        tzset();
    }
    result
}

unsafe extern "C" {
    fn tzset();
}

/// 单元测试并行运行：指定时区的用例（会临时修改 TZ）先取得这把锁
#[cfg(test)]
pub static TZ_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 本地（或指定时区）的日期分量
pub fn local_parts(utc_ms: i64, zone: Option<&str>) -> Option<DateParts> {
    Some(parts(utc_ms + zone_offset_ms(zone, utc_ms)?))
}

/// 本地时间的毫秒值换成 UTC
fn local_to_utc(local_ms: i64) -> Option<i64> {
    let guess = zone_offset_ms(None, local_ms)?;
    let offset = zone_offset_ms(None, local_ms - guess)?;
    Some(local_ms - offset)
}

struct Cursor<'a> {
    s: &'a [u8],
    i: usize,
}

impl Cursor<'_> {
    fn digits(&mut self, n: usize) -> Option<i64> {
        let part = self.s.get(self.i..self.i + n)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.i += n;
        Some(part.iter().fold(0, |acc, d| acc * 10 + (d - b'0') as i64))
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
}

/// 解析 ISO 8601 时间戳（`Date.parse` 的 ES 格式）：`YYYY[-MM[-DD]]`、`[T| ]HH:MM[:SS[.f+]]`、`Z`/`±HH[:]MM`。
/// 只有日期时按 UTC，有时间但无时区时按本地时间。小数秒超过 3 位时截断。格式不符返回 None。
pub fn parse_iso(s: &str) -> Option<i64> {
    let mut c = Cursor { s: s.trim().as_bytes(), i: 0 };
    let year = match c.peek()? {
        b'+' | b'-' => {
            let negative = c.peek() == Some(b'-');
            c.i += 1;
            let y = c.digits(6)?;
            if negative { -y } else { y }
        }
        _ => c.digits(4)?,
    };
    let (mut month, mut day) = (1, 1);
    if c.eat(b'-') {
        month = c.digits(2)?;
        if c.eat(b'-') {
            day = c.digits(2)?;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let date_ms = days_from_civil(year, month, day) * 86_400_000;
    if c.peek().is_none() {
        return Some(date_ms);
    }
    if !(c.eat(b'T') || c.eat(b't') || c.eat(b' ')) {
        return None;
    }
    let hour = c.digits(2)?;
    if !c.eat(b':') {
        return None;
    }
    let minute = c.digits(2)?;
    let (mut second, mut millis) = (0, 0);
    if c.eat(b':') {
        second = c.digits(2)?;
        if c.eat(b'.') || c.eat(b',') {
            let start = c.i;
            while c.peek().is_some_and(|b| b.is_ascii_digit()) {
                c.i += 1;
            }
            let frac = &c.s[start..c.i];
            if frac.is_empty() {
                return None;
            }
            millis = frac.iter().take(3).fold(0, |acc, d| acc * 10 + (d - b'0') as i64) * 10i64.pow(3 - frac.len().min(3) as u32);
        }
    }
    if hour > 24 || minute > 59 || second > 59 || (hour == 24 && (minute, second, millis) != (0, 0, 0)) {
        return None;
    }
    let local = date_ms + ((hour * 60 + minute) * 60 + second) * 1000 + millis;
    let offset_ms = match c.peek() {
        None => return local_to_utc(local),
        Some(b'Z' | b'z') => {
            c.i += 1;
            0
        }
        Some(sign @ (b'+' | b'-')) => {
            c.i += 1;
            let h = c.digits(2)?;
            c.eat(b':');
            let m = if c.peek().is_some() { c.digits(2)? } else { 0 };
            let total = (h * 60 + m) * 60_000;
            if sign == b'-' { -total } else { total }
        }
        Some(_) => return None,
    };
    if c.peek().is_some() {
        return None;
    }
    Some(local - offset_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trip() {
        assert_eq!(parse_iso("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_iso("2030-01-01T00:00:00Z"), Some(1_893_456_000_000));
        assert_eq!(parse_iso("2025-08-20T15:00:00.123456+00:00"), Some(1_755_702_000_123));
        assert_eq!(parse_iso("2025-08-20T23:00:00+08:00"), parse_iso("2025-08-20T15:00:00Z"));
        assert_eq!(parse_iso("2025-08-20"), Some(1_755_648_000_000));
        assert_eq!(parse_iso("garbage"), None);
        assert_eq!(parse_iso("2025-13-01"), None);
        assert_eq!(to_iso(1_893_456_000_000), "2030-01-01T00:00:00.000Z");
        assert_eq!(to_iso(-1), "1969-12-31T23:59:59.999Z");
        assert_eq!(parts(0).weekday, 4);
    }

    #[test]
    fn named_zone_offset() {
        let _guard = TZ_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 2025-01-15 与 2025-07-15 的纽约偏移（系统 tzdb 存在时）
        if std::path::Path::new("/usr/share/zoneinfo/America/New_York").is_file() {
            assert_eq!(zone_offset_ms(Some("America/New_York"), 1_736_942_400_000), Some(-5 * 3_600_000));
            assert_eq!(zone_offset_ms(Some("America/New_York"), 1_752_580_800_000), Some(-4 * 3_600_000));
        }
        assert_eq!(zone_offset_ms(Some("No/Such_Zone"), 0), None);
        assert_eq!(zone_offset_ms(Some("UTC"), 0), Some(0));
    }
}
