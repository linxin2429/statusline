// 重置时刻的绝对时间显示（`formatUsageResetAt`）：未指定时区或为 "UTC" 时用固定的 UTC 格式；
// 指定时区时按 `Intl.DateTimeFormat(locale, { 2-digit 时分, timeZoneName: "short", ... })` 的各部分组装。
// 不链接 ICU：偏移来自系统 tzdb；常用 locale 的上下午、星期名、GMT 格式与 en-US 的北美时区缩写内置为小表，
// 其他 locale 按 en-US 显示，欧洲等地区的本地化时区缩写显示为 GMT±H。

use crate::claude::time;
use std::path::{Path, PathBuf};

const UTC_WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// `formatResetAtUtc`
fn format_utc(ms: i64, compact: bool, hour12: bool, weekday: bool) -> String {
    let p = time::parts(ms);
    let (hours, minutes) = (format!("{:02}", p.hour), format!("{:02}", p.minute));
    let (zone, sep) = if compact { ("Z", "") } else { ("UTC", " ") };
    let time = if hour12 {
        let display_hour = match p.hour % 12 {
            0 => 12,
            h => h,
        };
        format!("{display_hour}:{minutes} {}", if p.hour >= 12 { "PM" } else { "AM" })
    } else {
        format!("{hours}:{minutes}")
    };
    let date = if weekday {
        UTC_WEEKDAYS[p.weekday as usize].to_string()
    } else if compact {
        format!("{:02}-{:02}", p.month, p.day)
    } else {
        format!("{}-{:02}-{:02}", p.year, p.month, p.day)
    };
    format!("{date} {time}{sep}{zone}")
}

/// 某个 locale 的日期时间显示数据（取值来自 Node 24 / ICU 78）
struct Locale {
    am: &'static str,
    pm: &'static str,
    /// 星期日起
    weekdays: [&'static str; 7],
    /// 12 小时制为 0–11（ja）而不是 1–12
    h11: bool,
    /// GMT 偏移格式的前缀
    gmt: &'static str,
    /// 偏移为 0 时的时区名
    gmt_zero: &'static str,
    minus: char,
    arab_digits: bool,
    /// 使用北美时区缩写（EST、PDT 等）
    na_abbr: bool,
}

const fn latin(am: &'static str, pm: &'static str, weekdays: [&'static str; 7], gmt_zero: &'static str) -> Locale {
    Locale { am, pm, weekdays, h11: false, gmt: "GMT", gmt_zero, minus: '-', arab_digits: false, na_abbr: false }
}

const EN_WEEKDAYS: [&str; 7] = UTC_WEEKDAYS;
// 用 static 保证每个 locale 只有一个地址，parse_locale 返回的引用可按地址比较
static EN_US: Locale = Locale { na_abbr: true, ..latin("AM", "PM", EN_WEEKDAYS, "GMT") };
static EN_CA: Locale = Locale { na_abbr: true, ..latin("a.m.", "p.m.", EN_WEEKDAYS, "GMT") };
static EN_GB: Locale = latin("am", "pm", EN_WEEKDAYS, "GMT");
const FR_WEEKDAYS: [&str; 7] = ["dim.", "lun.", "mar.", "mer.", "jeu.", "ven.", "sam."];
static FR: Locale = Locale { gmt: "UTC", minus: '\u{2212}', ..latin("AM", "PM", FR_WEEKDAYS, "UTC+0") };
static FR_CA: Locale = Locale { gmt: "UTC", minus: '\u{2212}', ..latin("a.m.", "p.m.", FR_WEEKDAYS, "UTC+0") };
static DE: Locale = latin("AM", "PM", ["So", "Mo", "Di", "Mi", "Do", "Fr", "Sa"], "GMT+0");
const ES_WEEKDAYS: [&str; 7] = ["dom", "lun", "mar", "mié", "jue", "vie", "sáb"];
static ES: Locale = latin("a.\u{202f}m.", "p.\u{202f}m.", ES_WEEKDAYS, "GMT");
static ES_MX: Locale = latin("a.m.", "p.m.", ES_WEEKDAYS, "GMT+0");
static JA: Locale = Locale { h11: true, ..latin("午前", "午後", ["日", "月", "火", "水", "木", "金", "土"], "GMT+0") };
static KO: Locale = latin("오전", "오후", ["일", "월", "화", "수", "목", "금", "토"], "GMT+0");
static ZH_CN: Locale = latin("上午", "下午", ["周日", "周一", "周二", "周三", "周四", "周五", "周六"], "GMT+0");
static ZH_TW: Locale =
    Locale { na_abbr: true, ..latin("上午", "下午", ["週日", "週一", "週二", "週三", "週四", "週五", "週六"], "GMT") };
static PT_BR: Locale = latin("AM", "PM", ["dom.", "seg.", "ter.", "qua.", "qui.", "sex.", "sáb."], "GMT+0");
static PT_PT: Locale = latin("a.m.", "p.m.", ["domingo", "segunda", "terça", "quarta", "quinta", "sexta", "sábado"], "GMT+0");
static IT: Locale = latin("AM", "PM", ["dom", "lun", "mar", "mer", "gio", "ven", "sab"], "GMT+0");
static NL: Locale = Locale { na_abbr: true, ..latin("a.m.", "p.m.", ["zo", "ma", "di", "wo", "do", "vr", "za"], "GMT") };
static SV: Locale = Locale { minus: '\u{2212}', ..latin("fm", "em", ["sön", "mån", "tis", "ons", "tors", "fre", "lör"], "GMT") };
static PL: Locale = latin("AM", "PM", ["niedz.", "pon.", "wt.", "śr.", "czw.", "pt.", "sob."], "GMT+0");
static RU: Locale = latin("AM", "PM", ["вс", "пн", "вт", "ср", "чт", "пт", "сб"], "GMT+0");
static HI: Locale = latin("am", "pm", ["रवि", "सोम", "मंगल", "बुध", "गुरु", "शुक्र", "शनि"], "GMT+0");
const AR_WEEKDAYS: [&str; 7] = ["الأحد", "الاثنين", "الثلاثاء", "الأربعاء", "الخميس", "الجمعة", "السبت"];
static AR: Locale = Locale { gmt: "غرينتش", ..latin("ص", "م", AR_WEEKDAYS, "غرينتش+0") };
static AR_SA: Locale = Locale { arab_digits: true, ..AR };

/// BCP 47 标签：语法不合法时为 None（原版抛 RangeError 后改用 en-US）；不认识的语言按 en-US
fn parse_locale(tag: &str) -> Option<&'static Locale> {
    let mut subtags = tag.split('-');
    let lang = subtags.next()?;
    if !lang.bytes().all(|b| b.is_ascii_alphabetic()) || !matches!(lang.len(), 2 | 3 | 5..=8) {
        return None;
    }
    let rest: Vec<&str> = subtags.collect();
    if rest.iter().any(|s| s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_alphanumeric()))
        || rest.last().is_some_and(|s| s.len() == 1)
    {
        return None;
    }
    let (mut script, mut region) = (String::new(), String::new());
    for s in rest.iter().take_while(|s| s.len() > 1) {
        let alpha = s.bytes().all(|b| b.is_ascii_alphabetic());
        if s.len() == 4 && alpha && script.is_empty() && region.is_empty() {
            script = s.to_ascii_lowercase();
        } else if region.is_empty() && ((s.len() == 2 && alpha) || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))) {
            region = s.to_ascii_lowercase();
        }
    }
    Some(match (lang.to_ascii_lowercase().as_str(), region.as_str()) {
        ("en", "ca") => &EN_CA,
        ("en", "gb" | "au" | "nz" | "ie") => &EN_GB,
        ("fr", "ca") => &FR_CA,
        ("fr", _) => &FR,
        ("de", _) => &DE,
        ("es", "" | "es") => &ES,
        ("es", _) => &ES_MX,
        ("ja", _) => &JA,
        ("ko", _) => &KO,
        ("zh", "tw" | "hk" | "mo") => &ZH_TW,
        ("zh", _) if script == "hant" => &ZH_TW,
        ("zh", _) => &ZH_CN,
        ("pt", "pt") => &PT_PT,
        ("pt", _) => &PT_BR,
        ("it", _) => &IT,
        ("nl", _) => &NL,
        ("sv", _) => &SV,
        ("pl", _) => &PL,
        ("ru", _) => &RU,
        ("hi", _) => &HI,
        ("ar", "sa") => &AR_SA,
        ("ar", _) => &AR,
        _ => &EN_US,
    })
}

/// en-US（及 en-CA、zh-TW、nl）使用缩写的北美时区：(标准, 夏令, 时区名)
const NA_ZONES: &[(&str, &str, &[&str])] = &[
    ("HAST", "HADT", &["America/Adak"]),
    ("AKST", "AKDT", &["America/Anchorage", "America/Juneau", "America/Metlakatla", "America/Nome", "America/Sitka", "America/Yakutat"]),
    (
        "AST",
        "AST",
        &[
            "America/Anguilla",
            "America/Antigua",
            "America/Aruba",
            "America/Barbados",
            "America/Blanc-Sablon",
            "America/Curacao",
            "America/Dominica",
            "America/Grenada",
            "America/Guadeloupe",
            "America/Kralendijk",
            "America/Lower_Princes",
            "America/Marigot",
            "America/Martinique",
            "America/Montserrat",
            "America/Port_of_Spain",
            "America/Puerto_Rico",
            "America/Santo_Domingo",
            "America/St_Barthelemy",
            "America/St_Kitts",
            "America/St_Lucia",
            "America/St_Thomas",
            "America/St_Vincent",
            "America/Tortola",
        ],
    ),
    (
        "CST",
        "CST",
        &[
            "America/Bahia_Banderas",
            "America/Belize",
            "America/Chihuahua",
            "America/Costa_Rica",
            "America/El_Salvador",
            "America/Guatemala",
            "America/Managua",
            "America/Merida",
            "America/Mexico_City",
            "America/Monterrey",
            "America/Regina",
            "America/Swift_Current",
            "America/Tegucigalpa",
        ],
    ),
    (
        "MST",
        "MDT",
        &[
            "America/Boise",
            "America/Cambridge_Bay",
            "America/Ciudad_Juarez",
            "America/Denver",
            "America/Edmonton",
            "America/Inuvik",
            "MST7MDT",
        ],
    ),
    (
        "EST",
        "EST",
        &["America/Cancun", "America/Cayman", "America/Coral_Harbour", "America/Atikokan", "America/Jamaica", "America/Panama", "EST"],
    ),
    (
        "CST",
        "CDT",
        &[
            "America/Chicago",
            "America/Indiana/Knox",
            "America/Indiana/Tell_City",
            "America/Matamoros",
            "America/Menominee",
            "America/North_Dakota/Beulah",
            "America/North_Dakota/Center",
            "America/North_Dakota/New_Salem",
            "America/Ojinaga",
            "America/Rankin_Inlet",
            "America/Resolute",
            "America/Winnipeg",
            "CST6CDT",
        ],
    ),
    ("MST", "MST", &["America/Creston", "America/Dawson_Creek", "America/Fort_Nelson", "America/Phoenix", "MST"]),
    (
        "EST",
        "EDT",
        &[
            "America/Detroit",
            "America/Grand_Turk",
            "America/Indiana/Indianapolis",
            "America/Indiana/Marengo",
            "America/Indiana/Petersburg",
            "America/Indiana/Vevay",
            "America/Indiana/Vincennes",
            "America/Indiana/Winamac",
            "America/Indianapolis",
            "America/Iqaluit",
            "America/Kentucky/Louisville",
            "America/Kentucky/Monticello",
            "America/Louisville",
            "America/Nassau",
            "America/New_York",
            "America/Port-au-Prince",
            "America/Toronto",
            "EST5EDT",
        ],
    ),
    ("AST", "ADT", &["America/Glace_Bay", "America/Goose_Bay", "America/Halifax", "America/Moncton", "America/Thule", "Atlantic/Bermuda"]),
    ("PST", "PDT", &["America/Los_Angeles", "America/Tijuana", "America/Vancouver", "PST8PDT"]),
    ("HST", "HST", &["Pacific/Honolulu", "HST"]),
];

/// ICU 显示为 "UTC" 的时区
const UTC_ZONES: [&str; 16] = [
    "UTC",
    "Etc/UTC",
    "UCT",
    "Etc/UCT",
    "Universal",
    "Etc/Universal",
    "Zulu",
    "Etc/Zulu",
    "GMT",
    "Etc/GMT",
    "GMT0",
    "Etc/GMT0",
    "GMT+0",
    "Etc/GMT+0",
    "GMT-0",
    "Etc/GMT-0",
];
/// 偏移为 0 但 ICU 显示为 GMT 格式的时区（系统 tzdb 可能把它们链接到 Etc/GMT）
const GREENWICH_ZONES: [&str; 2] = ["Greenwich", "Etc/Greenwich"];

enum ZoneKind {
    /// `±HH[:MM]` 偏移时区（毫秒）
    Fixed(i64),
    /// 系统 tzdb 中的时区文件（相对 tzdb 目录的实际路径）
    Named(String),
    /// 进程时区（TZ 或 /etc/localtime）
    Local,
}

struct Zone {
    kind: ZoneKind,
    /// 用于查表的名字：用户写法、磁盘上的实际大小写、解析符号链接后的规范名
    names: Vec<String>,
}

fn tzdir() -> PathBuf {
    PathBuf::from(std::env::var("TZDIR").unwrap_or_else(|_| "/usr/share/zoneinfo".to_string()))
}

/// `±HH`、`±HHMM`、`±HH:MM`（时 ≤ 23，分 ≤ 59）
fn parse_offset_zone(s: &str) -> Option<i64> {
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &s[1..];
    let digits = |t: &str| (t.len() == 2 && t.bytes().all(|b| b.is_ascii_digit())).then(|| t.parse::<i64>().ok()).flatten();
    let (h, m) = match rest.len() {
        2 => (digits(rest)?, 0),
        4 => (digits(rest.get(..2)?)?, digits(rest.get(2..)?)?),
        5 if rest.as_bytes()[2] == b':' => (digits(&rest[..2])?, digits(&rest[3..])?),
        _ => return None,
    };
    (h <= 23 && m <= 59).then_some(sign * (h * 60 + m) * 60_000)
}

/// 在 tzdb 目录中按不区分大小写的方式查找时区文件，返回实际的相对路径
fn find_zone_file(dir: &Path, name: &str) -> Option<String> {
    if name.is_empty() || name.starts_with('/') || name.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
        return None;
    }
    let mut actual = PathBuf::new();
    for comp in name.split('/') {
        let exact = dir.join(&actual).join(comp);
        if exact.exists() {
            actual.push(comp);
            continue;
        }
        let entries = std::fs::read_dir(dir.join(&actual)).ok()?;
        let found =
            entries.filter_map(Result::ok).map(|e| e.file_name()).find(|n| n.to_str().is_some_and(|n| n.eq_ignore_ascii_case(comp)))?;
        actual.push(found);
    }
    let rel = actual.to_str()?.to_string();
    // 只接受 TZif 文件（排除 zone.tab、tzdata.zi 等数据文件）
    let mut magic = [0u8; 4];
    let mut f = std::fs::File::open(dir.join(&rel)).ok()?;
    std::io::Read::read_exact(&mut f, &mut magic).ok()?;
    (&magic == b"TZif").then_some(rel)
}

/// 解析符号链接后相对 tzdb 目录的规范名
fn canonical_name(dir: &Path, path: &Path) -> Option<String> {
    let base = dir.canonicalize().ok()?;
    let target = path.canonicalize().ok()?;
    target.strip_prefix(&base).ok()?.to_str().map(str::to_string)
}

/// 进程时区的名字：TZ（去掉前导 ':'），否则 /etc/localtime 链接到的 tzdb 文件
fn local_zone_names(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let path = match std::env::var("TZ") {
        Ok(tz) => {
            let tz = tz.strip_prefix(':').unwrap_or(&tz).to_string();
            let p = if tz.starts_with('/') { PathBuf::from(&tz) } else { dir.join(&tz) };
            names.push(tz);
            p
        }
        Err(_) => PathBuf::from("/etc/localtime"),
    };
    names.extend(canonical_name(dir, &path));
    names
}

/// 时区：`local`、偏移形式或系统 tzdb 中的名字（不区分大小写）；不存在时为 None（原版抛 RangeError 后回退 UTC 格式）
fn resolve_zone(tz: &str) -> Option<Zone> {
    let dir = tzdir();
    if tz == "local" {
        return Some(Zone { kind: ZoneKind::Local, names: local_zone_names(&dir) });
    }
    if let Some(offset) = parse_offset_zone(tz) {
        return Some(Zone { kind: ZoneKind::Fixed(offset), names: Vec::new() });
    }
    let actual = find_zone_file(&dir, tz)?;
    let mut names = vec![tz.to_string(), actual.clone()];
    names.extend(canonical_name(&dir, &dir.join(&actual)));
    Some(Zone { kind: ZoneKind::Named(actual), names })
}

impl Zone {
    fn offset_ms(&self, utc_ms: i64) -> Option<i64> {
        match &self.kind {
            ZoneKind::Fixed(o) => Some(*o),
            ZoneKind::Named(name) => time::zone_offset_ms(Some(name), utc_ms),
            ZoneKind::Local => time::zone_offset_ms(None, utc_ms),
        }
    }

    /// 第一个能判断的名字决定是否显示为 "UTC"
    fn is_utc(&self) -> bool {
        for n in &self.names {
            if UTC_ZONES.iter().any(|z| z.eq_ignore_ascii_case(n)) {
                return true;
            }
            if GREENWICH_ZONES.iter().any(|z| z.eq_ignore_ascii_case(n)) {
                return false;
            }
        }
        false
    }

    fn na_abbr(&self) -> Option<(&'static str, &'static str)> {
        self.names
            .iter()
            .find_map(|n| NA_ZONES.iter().find(|(_, _, zones)| zones.iter().any(|z| z.eq_ignore_ascii_case(n))).map(|(s, d, _)| (*s, *d)))
    }

    /// 是否处于夏令时：偏移大于当年 1 月 1 日与 7 月 1 日中较小的偏移（表中时区都在北半球）
    fn is_dst(&self, utc_ms: i64, offset: i64) -> bool {
        let year = time::parts(utc_ms + offset).year;
        let at = |month: &str| time::parse_iso(&format!("{year:04}-{month}-01")).and_then(|t| self.offset_ms(t));
        match (at("01"), at("07")) {
            (Some(jan), Some(jul)) => offset > jan.min(jul),
            _ => false,
        }
    }
}

fn localize_digits(s: &str, loc: &Locale) -> String {
    if !loc.arab_digits {
        return s.to_string();
    }
    s.chars().map(|c| if c.is_ascii_digit() { char::from_u32(0x0660 + (c as u32 - '0' as u32)).unwrap_or(c) } else { c }).collect()
}

/// `timeZoneName: "short"`
fn zone_name(zone: &Zone, loc: &Locale, utc_ms: i64, offset: i64) -> String {
    if zone.is_utc() {
        return "UTC".to_string();
    }
    if loc.na_abbr
        && let Some((std, dst)) = zone.na_abbr()
    {
        return if std != dst && zone.is_dst(utc_ms, offset) { dst } else { std }.to_string();
    }
    let minutes = offset / 60_000;
    if minutes == 0 {
        return localize_digits(loc.gmt_zero, loc);
    }
    let sign = if minutes < 0 { loc.minus } else { '+' };
    let (h, m) = (minutes.abs() / 60, minutes.abs() % 60);
    let text = if m == 0 { format!("{}{sign}{h}", loc.gmt) } else { format!("{}{sign}{h}:{m:02}", loc.gmt) };
    localize_digits(&text, loc)
}

/// `formatResetAtInTimezone`
fn format_in_zone(ms: i64, compact: bool, zone: &Zone, loc: &Locale, hour12: bool, weekday: bool) -> Option<String> {
    let offset = zone.offset_ms(ms)?;
    let p = time::parts(ms + offset);
    let minute = localize_digits(&format!("{:02}", p.minute), loc);
    let time = if hour12 {
        let h = match (p.hour % 12, loc.h11) {
            (0, false) => 12,
            (h, _) => h,
        };
        let hour = localize_digits(&format!("{h:02}"), loc);
        // 只去掉一个 ASCII "0"
        let display_hour = hour.strip_prefix('0').unwrap_or(&hour);
        let period = if p.hour < 12 { loc.am } else { loc.pm }.replace('.', "").to_uppercase();
        if period.is_empty() { format!("{display_hour}:{minute}") } else { format!("{display_hour}:{minute} {period}") }
    } else {
        format!("{}:{minute}", localize_digits(&format!("{:02}", p.hour), loc))
    };
    let date = if weekday {
        loc.weekdays[p.weekday as usize].to_string()
    } else {
        let (month, day) = (localize_digits(&format!("{:02}", p.month), loc), localize_digits(&format!("{:02}", p.day), loc));
        if compact { format!("{month}-{day}") } else { format!("{}-{month}-{day}", localize_digits(&p.year.to_string(), loc)) }
    };
    Some(if compact { format!("{date} {time}") } else { format!("{date} {time} {}", zone_name(zone, loc, ms, offset)) })
}

/// `formatUsageResetAt`：timezone 为空或恰为 "UTC" 时用 UTC 格式；`local` 为进程时区；
/// locale 缺省为 en-US，语法不合法时按 en-US；时区无效时回退 UTC 格式
pub fn format_reset_at(ms: i64, compact: bool, timezone: Option<&str>, locale: Option<&str>, hour12: bool, weekday: bool) -> String {
    let localized = timezone.filter(|tz| *tz != "UTC").and_then(resolve_zone).and_then(|zone| {
        let loc = locale.map_or(Some(&EN_US), parse_locale).unwrap_or(&EN_US);
        format_in_zone(ms, compact, &zone, loc, hour12, weekday)
    });
    localized.unwrap_or_else(|| format_utc(ms, compact, hour12, weekday))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-03-12T20:25:00Z（星期四）
    const T: i64 = 1_773_347_100_000;

    fn has_zone(name: &str) -> bool {
        tzdir().join(name).is_file()
    }

    fn tz_guard() -> std::sync::MutexGuard<'static, ()> {
        time::TZ_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn utc_formats() {
        let _g = tz_guard();
        assert_eq!(format_reset_at(T, false, None, None, false, false), "2026-03-12 20:25 UTC");
        assert_eq!(format_reset_at(T, true, None, None, false, false), "03-12 20:25Z");
        assert_eq!(format_reset_at(T, false, None, None, true, false), "2026-03-12 8:25 PM UTC");
        assert_eq!(format_reset_at(T, true, Some("UTC"), None, true, false), "03-12 8:25 PMZ");
        assert_eq!(format_reset_at(T, false, None, None, false, true), "Thu 20:25 UTC");
        assert_eq!(format_reset_at(T, true, None, None, true, true), "Thu 8:25 PMZ");
        // 午夜与正午
        assert_eq!(format_utc(1_773_273_600_000 + 5 * 60_000, false, true, false), "2026-03-12 12:05 AM UTC");
        assert_eq!(format_utc(1_773_316_800_000, true, true, false), "03-12 12:00 PMZ");
        // 无效时区回退 UTC 格式
        assert_eq!(format_reset_at(T, false, Some("Mars/Phobos"), None, false, false), "2026-03-12 20:25 UTC");
        assert_eq!(format_reset_at(T, false, Some("../etc/passwd"), None, false, false), "2026-03-12 20:25 UTC");
    }

    #[test]
    fn named_zones_en_us() {
        let _g = tz_guard();
        if !has_zone("Asia/Shanghai") || !has_zone("America/New_York") {
            return;
        }
        assert_eq!(format_reset_at(T, false, Some("Asia/Shanghai"), None, false, false), "2026-03-13 04:25 GMT+8");
        assert_eq!(format_reset_at(T, false, Some("America/New_York"), None, true, false), "2026-03-12 4:25 PM EDT");
        assert_eq!(format_reset_at(T, true, Some("asia/shanghai"), None, true, false), "03-13 4:25 AM");
        assert_eq!(format_reset_at(T, false, Some("America/New_York"), None, false, true), "Thu 16:25 EDT");
        // 冬令时
        assert_eq!(format_reset_at(1_768_478_400_000, false, Some("US/Eastern"), None, false, true), "Thu 07:00 EST");
        assert_eq!(format_reset_at(T, false, Some("Asia/Kolkata"), None, false, false), "2026-03-13 01:55 GMT+5:30");
        assert_eq!(format_reset_at(T, false, Some("utc"), None, false, false), "2026-03-12 20:25 UTC");
        assert_eq!(format_reset_at(T, false, Some("Etc/GMT-8"), None, false, false), "2026-03-13 04:25 GMT+8");
        assert_eq!(format_reset_at(T, false, Some("-0530"), None, false, false), "2026-03-12 14:55 GMT-5:30");
        assert_eq!(format_reset_at(T, false, Some("+08"), None, false, false), "2026-03-13 04:25 GMT+8");
        assert_eq!(format_reset_at(T, false, Some("+8"), None, false, false), "2026-03-12 20:25 UTC");
    }

    #[test]
    fn locales() {
        let _g = tz_guard();
        if !has_zone("Asia/Shanghai") || !has_zone("Europe/Madrid") || !has_zone("Asia/Riyadh") {
            return;
        }
        // 2026-03-12T04:05:00Z：上海正午
        let noon = 1_773_288_300_000;
        assert_eq!(format_reset_at(noon, false, Some("Asia/Shanghai"), Some("zh-CN"), true, false), "2026-03-12 12:05 下午 GMT+8");
        assert_eq!(format_reset_at(noon, false, Some("Asia/Shanghai"), Some("ja-JP"), true, false), "2026-03-12 0:05 午後 GMT+8");
        assert_eq!(format_reset_at(noon, false, Some("Europe/Madrid"), Some("es-ES"), true, false), "2026-03-12 5:05 A\u{202f}M GMT+1");
        assert_eq!(format_reset_at(noon, false, Some("Asia/Shanghai"), Some("fr-FR"), false, true), "jeu. 12:05 UTC+8");
        assert_eq!(format_reset_at(noon, true, Some("Asia/Shanghai"), Some("not a locale!"), false, false), "03-12 12:05");
        assert_eq!(format_reset_at(T, false, Some("Asia/Riyadh"), Some("ar-SA"), true, false), "٢٠٢٦-٠٣-١٢ ١١:٢٥ م غرينتش+٣");
        assert_eq!(format_reset_at(T, false, Some("America/Sao_Paulo"), Some("sv-SE"), false, false), "2026-03-12 17:25 GMT\u{2212}3");
    }

    #[test]
    fn locale_tags() {
        assert!(parse_locale("en_US").is_none());
        assert!(parse_locale("e").is_none());
        assert!(parse_locale("toolonglanguage").is_none());
        assert!(parse_locale("en--US").is_none());
        assert!(parse_locale("x-private").is_none());
        assert!(std::ptr::eq(parse_locale("EN-us").unwrap(), &EN_US));
        assert!(std::ptr::eq(parse_locale("zh-Hant").unwrap(), &ZH_TW));
        assert!(std::ptr::eq(parse_locale("zh-Hans-CN").unwrap(), &ZH_CN));
        assert!(std::ptr::eq(parse_locale("xx").unwrap(), &EN_US));
        assert!(std::ptr::eq(parse_locale("en-US-u-hc-h23").unwrap(), &EN_US));
    }

    #[test]
    fn offset_zones() {
        assert_eq!(parse_offset_zone("+08:00"), Some(8 * 3_600_000));
        assert_eq!(parse_offset_zone("-0530"), Some(-(5 * 60 + 30) * 60_000));
        assert_eq!(parse_offset_zone("+24:00"), None);
        assert_eq!(parse_offset_zone("+08:00:00"), None);
        assert_eq!(parse_offset_zone("Z"), None);
    }
}
