//! What a query asks besides words: wildcards, and the `druh:`/`kind:`, `datum:`/`date:`,
//! `velikost:`/`size:` filters, also by the names Explorer gives them. Pure: the calendar comes from the caller, so tests need no clock.

use fm_fs::fold;

/// Local days as file times: today, and the file time (100 ns since 1601, UTC) of a local midnight.
#[derive(Debug, Clone, Copy)]
pub struct Calendar {
    /// Year, month, day.
    pub today: (i32, i32, i32),
    /// File time at which the given local day starts.
    pub midnight: fn(i32, i32, i32) -> i64,
}

/// Seconds between 1601-01-01 and 1970-01-01.
const EPOCH_1601: i64 = 11_644_473_600;

/// Days since 1970-01-01 of a proleptic Gregorian date.
#[must_use]
pub fn days_from_civil(y: i32, m: i32, d: i32) -> i64 {
    let y = i64::from(if m <= 2 { y - 1 } else { y });
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * i64::from((m + 9) % 12) + 2) / 5 + i64::from(d) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The date `days` after 1970-01-01.
fn civil_from_days(days: i64) -> (i32, i32, i32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    ((yoe + era * 400 + i64::from(m <= 2)) as i32, m as i32, (doy - (153 * mp + 2) / 5 + 1) as i32)
}

impl Calendar {
    /// Days start at midnight UTC.
    #[must_use]
    pub fn utc(y: i32, m: i32, d: i32) -> Calendar {
        Calendar { today: (y, m, d), midnight: |y, m, d| (days_from_civil(y, m, d) * 86_400 + EPOCH_1601) * 10_000_000 }
    }

    /// The user's clock and time zone (daylight saving time included).
    #[cfg(windows)]
    #[must_use]
    pub fn local() -> Calendar {
        use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows::Win32::System::SystemInformation::GetLocalTime;
        use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
        let now = unsafe { GetLocalTime() };
        Calendar {
            today: (now.wYear.into(), now.wMonth.into(), now.wDay.into()),
            midnight: |y, m, d| {
                let local = SYSTEMTIME { wYear: y.clamp(1601, 30_000) as u16, wMonth: m as u16, wDay: d as u16, ..Default::default() };
                let (mut utc, mut ft) = (SYSTEMTIME::default(), FILETIME::default());
                let ok = unsafe { TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).is_ok() && SystemTimeToFileTime(&utc, &mut ft).is_ok() };
                if ok {
                    (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime)
                } else {
                    (Calendar::utc(y, m, d).midnight)(y, m, d)
                }
            },
        }
    }

    fn day(&self, days: i64) -> i64 {
        let (y, m, d) = civil_from_days(days);
        (self.midnight)(y, m, d)
    }
}

/// Extensions by kind, with the names of the kind in Czech and English (folded; the plural or
/// any beginning of three letters works too).
const KINDS: &[(&[&str], &[&str])] = &[
    (
        &["obrazek", "obrazky", "fotka", "fotky", "picture", "image", "photo"],
        &["jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif", "avif", "jxl", "svg", "ico", "psd", "ai", "eps", "raw", "cr2", "cr3", "nef", "arw", "dng", "orf", "rw2"],
    ),
    (
        &["video", "videa", "film", "movie"],
        &["mp4", "m4v", "mov", "mkv", "avi", "wmv", "webm", "mpg", "mpeg", "m2ts", "mts", "3gp", "flv", "ogv", "vob"],
    ),
    (
        &["hudba", "zvuk", "zvuky", "audio", "music", "sound"],
        &["mp3", "m4a", "wav", "flac", "ogg", "oga", "opus", "wma", "aac", "aif", "aiff", "mid", "midi", "amr"],
    ),
    (
        &["dokument", "dokumenty", "document"],
        &[
            "pdf", "doc", "docx", "docm", "dotx", "odt", "rtf", "txt", "md", "xls", "xlsx", "xlsm", "xlsb", "ods", "csv", "ppt", "pptx", "pptm", "ppsx", "pps", "odp", "epub", "pages", "numbers", "key", "tex", "xps", "one",
        ],
    ),
    (&["tabulka", "tabulky", "sheet", "spreadsheet"], &["xls", "xlsx", "xlsm", "xlsb", "ods", "csv", "tsv", "numbers"]),
    (&["prezentace", "presentation", "slides"], &["ppt", "pptx", "pptm", "ppsx", "pps", "odp", "key"]),
    (&["archiv", "archivy", "archive", "zip"], &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab", "iso", "jar"]),
    (&["odkaz", "odkazy", "zastupce", "link"], &["lnk", "url"]),
    (&["program", "programy", "aplikace", "app"], &["exe", "msi", "bat", "cmd", "com", "ps1", "msix", "appx", "msixbundle", "appxbundle"]),
];

/// The extensions of a kind; None for a word that names none.
pub(crate) fn kind_exts(folded: &str) -> Option<&'static [&'static str]> {
    let fits = |names: &&(&[&str], &'static [&'static str])| names.0.iter().any(|n| *n == folded || folded.len() >= 3 && n.starts_with(folded));
    KINDS.iter().find(fits).map(|k| k.1)
}

/// `>`, `>=`, `<`, `<=`, `a..b` or a plain value, each value being a half-open range itself.
fn range<T: Copy + Ord>(s: &str, min: T, max: T, one: impl Fn(&str) -> Option<(T, T)>) -> Option<(T, T)> {
    let s = s.trim();
    if let Some((a, b)) = s.split_once("..") {
        let lo = if a.trim().is_empty() { min } else { one(a.trim())?.0 };
        let hi = if b.trim().is_empty() { max } else { one(b.trim())?.1 };
        return Some((lo, hi));
    }
    if let Some(v) = s.strip_prefix(">=") {
        return Some((one(v.trim())?.0, max));
    }
    if let Some(v) = s.strip_prefix('>') {
        return Some((one(v.trim())?.1, max));
    }
    if let Some(v) = s.strip_prefix("<=") {
        return Some((min, one(v.trim())?.1));
    }
    if let Some(v) = s.strip_prefix('<') {
        return Some((min, one(v.trim())?.0));
    }
    one(s)
}

/// File times `[from, to)` for a folded `datum:` value.
pub(crate) fn date_range(folded: &str, cal: &Calendar) -> Option<(i64, i64)> {
    range(folded, i64::MIN, i64::MAX, |s| {
        let (a, b) = days(s, cal.today)?;
        Some((cal.day(a), cal.day(b)))
    })
}

/// Days `[from, to)` a date or a word such as "minuly tyden" covers.
fn days(s: &str, (y, m, d): (i32, i32, i32)) -> Option<(i64, i64)> {
    let today = days_from_civil(y, m, d);
    // Monday first; 1970-01-01 was a Thursday.
    let monday = today - (today + 3).rem_euclid(7);
    let month = |y: i32, m: i32| {
        let next = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        (days_from_civil(y, m, 1), days_from_civil(next.0, next.1, 1))
    };
    let year = |y: i32| (days_from_civil(y, 1, 1), days_from_civil(y + 1, 1, 1));
    Some(match s {
        "dnes" | "dneska" | "today" => (today, today + 1),
        "vcera" | "yesterday" => (today - 1, today),
        "tyden" | "tento tyden" | "week" | "this week" | "thisweek" => (monday, monday + 7),
        "minuly tyden" | "last week" | "lastweek" => (monday - 7, monday),
        "mesic" | "tento mesic" | "month" | "this month" | "thismonth" => month(y, m),
        "minuly mesic" | "last month" | "lastmonth" => if m == 1 { month(y - 1, 12) } else { month(y, m - 1) },
        "rok" | "letos" | "tento rok" | "year" | "this year" | "thisyear" => year(y),
        "loni" | "minuly rok" | "last year" | "lastyear" => year(y - 1),
        _ => {
            let nums = |sep: char| -> Option<Vec<i32>> { s.trim_end_matches(sep).split(sep).map(|p| p.trim().parse().ok().filter(|n| *n >= 0)).collect() };
            let (yy, mm, dd) = match (nums('-').as_deref(), nums('.').as_deref()) {
                (Some(&[yy]), _) if s.len() == 4 => (yy, 0, 0),
                (Some(&[yy, mm]), _) => (yy, mm, 0),
                (Some(&[yy, mm, dd]), _) => (yy, mm, dd),
                (_, Some(&[mm, yy])) if yy > 31 => (yy, mm, 0),
                (_, Some(&[dd, mm])) => (y, mm, dd),
                (_, Some(&[dd, mm, yy])) => (if yy < 100 { 2000 + yy } else { yy }, mm, dd),
                _ => return None,
            };
            if !(1601..=9999).contains(&yy) || mm > 12 {
                return None;
            }
            if mm == 0 {
                year(yy)
            } else if dd == 0 {
                month(yy, mm)
            } else {
                let k = days_from_civil(yy, mm, dd);
                // 31 April and the like are no date.
                if civil_from_days(k) != (yy, mm, dd) {
                    return None;
                }
                (k, k + 1)
            }
        }
    })
}

/// Bytes `[from, to)` for a folded `velikost:` value. A plain size means what is displayed as
/// that size: half of its last digit either way.
pub(crate) fn size_range(folded: &str) -> Option<(u64, u64)> {
    const MB: u64 = 1 << 20;
    let s = folded.trim();
    let plain = !s.starts_with(['<', '>']) && !s.contains("..");
    range(s, 0, u64::MAX, |s| {
        Some(match s {
            "prazdny" | "prazdne" | "prazdna" | "empty" => (0, 1),
            "drobny" | "drobne" | "drobna" | "tiny" => (1, 16 << 10),
            "maly" | "male" | "mala" | "small" => (1, MB),
            "stredni" | "medium" => (MB, 100 * MB),
            "velky" | "velke" | "velka" | "large" => (100 * MB, u64::MAX),
            "obri" | "obrovsky" | "obrovske" | "huge" => (1024 * MB, u64::MAX),
            "giganticky" | "giganticke" | "giganticka" | "gigantic" => (4096 * MB, u64::MAX),
            _ => {
                let digits = s.find(|c: char| !c.is_ascii_digit() && !matches!(c, '.' | ',')).unwrap_or(s.len());
                let (num, unit) = s.split_at(digits);
                let num = num.replace(',', ".");
                let mul = match unit.trim() {
                    "" | "b" => 1u64,
                    "k" | "kb" => 1 << 10,
                    "m" | "mb" => MB,
                    "g" | "gb" => 1 << 30,
                    "t" | "tb" => 1 << 40,
                    _ => return None,
                };
                let exact = num.parse::<f64>().ok()? * mul as f64;
                if !plain || mul == 1 {
                    return Some((exact as u64, (exact as u64).saturating_add(1)));
                }
                let decimals = num.split_once('.').map_or(0, |(_, d)| d.len() as i32);
                let half = 0.5 * 10f64.powi(-decimals) * mul as f64;
                ((exact - half).max(0.0) as u64, (exact + half) as u64)
            }
        })
    })
}

/// `true` if the whole of `name` fits `pattern` (`*` any text, `?` one character), both folded.
pub(crate) fn wildcard(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0, 0);
    // Where the last `*` was and how much of the name it holds so far.
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            star = Some((si, sj + 1));
            i = si + 1;
            j = sj + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// What a `name:value` token asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Key {
    Ext,
    Path,
    Folder,
    File,
    Kind,
    Date,
    Size,
    Content,
    Name,
}

/// The filter a Czech or English name stands for.
#[must_use]
pub fn key(prefix: &str) -> Option<Key> {
    Some(match fold(prefix).as_str() {
        "ext" | "pripona" => Key::Ext,
        "path" | "cesta" => Key::Path,
        "folder" | "slozka" => Key::Folder,
        "file" | "soubor" => Key::File,
        "kind" | "druh" | "typ" | "type" => Key::Kind,
        "date" | "datum" | "modified" | "datemodified" | "date modified" | "zmeneno" | "datum zmeny" => Key::Date,
        "size" | "velikost" => Key::Size,
        "content" | "obsah" => Key::Content,
        "name" | "nazev" | "filename" | "nazev souboru" => Key::Name,
        _ => return None,
    })
}

/// Two words that make one filter: "datum" and "změny:dnes".
#[must_use]
pub fn one_key(word: &str, next: &str) -> bool {
    let word = word.trim_start_matches('-');
    next.split_once(':').is_some_and(|(p, _)| !word.contains(':') && key(p).is_none() && key(&format!("{word} {p}")).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_cover_whole_local_days() {
        // Tuesday.
        let cal = Calendar::utc(2026, 12, 22);
        let at = |y, m, d| (cal.midnight)(y, m, d);
        let r = |s: &str| date_range(&fold(s), &cal);
        assert_eq!(at(1970, 1, 1), 116_444_736_000_000_000);
        assert_eq!(r("dnes"), Some((at(2026, 12, 22), at(2026, 12, 23))));
        assert_eq!(r("včera"), r("yesterday"));
        assert_eq!(r("tento týden"), Some((at(2026, 12, 21), at(2026, 12, 28))));
        assert_eq!(r("minulý týden"), Some((at(2026, 12, 14), at(2026, 12, 21))));
        assert_eq!(r("tento měsíc"), Some((at(2026, 12, 1), at(2027, 1, 1))));
        assert_eq!(r("minulý rok"), Some((at(2025, 1, 1), at(2026, 1, 1))));
        assert_eq!(r("2024"), Some((at(2024, 1, 1), at(2025, 1, 1))));
        assert_eq!(r("2.2024"), Some((at(2024, 2, 1), at(2024, 3, 1))));
        assert_eq!(r("29.2.2024"), Some((at(2024, 2, 29), at(2024, 3, 1))));
        assert_eq!(r("29.2.2025"), None);
        assert_eq!(r("24.12."), Some((at(2026, 12, 24), at(2026, 12, 25))));
        assert_eq!(r("2026-12-24"), r("24.12.2026"));
        assert_eq!(r("2026-12"), r("12.2026"));
        assert_eq!(r(">1.1.2026"), Some((at(2026, 1, 2), i64::MAX)));
        assert_eq!(r(">=1.1.2026"), Some((at(2026, 1, 1), i64::MAX)));
        assert_eq!(r("<2026"), Some((i64::MIN, at(2026, 1, 1))));
        assert_eq!(r("1.1.2026..31.1.2026"), Some((at(2026, 1, 1), at(2026, 2, 1))));
        assert_eq!(r("někdy"), None);
        assert_eq!(r("13.13.2026"), None);
        // January looks back into the last year.
        assert_eq!(date_range("minuly mesic", &Calendar::utc(2026, 1, 5)), Some((at(2025, 12, 1), at(2026, 1, 1))));
        for k in [-800_000i64, -1, 0, 59, 60, 11_016, 20_809] {
            let (y, m, d) = civil_from_days(k);
            assert_eq!(days_from_civil(y, m, d), k);
        }
    }

    #[test]
    fn sizes() {
        const MB: u64 = 1 << 20;
        assert_eq!(size_range(">10mb"), Some((10 * MB + 1, u64::MAX)));
        assert_eq!(size_range(">= 10 mb"), Some((10 * MB, u64::MAX)));
        assert_eq!(size_range("<1,5 mb"), Some((0, 3 * MB / 2)));
        assert_eq!(size_range("1mb..100mb"), Some((MB, 100 * MB + 1)));
        assert_eq!(size_range("..1kb"), Some((0, 1025)));
        assert_eq!(size_range("10mb"), Some((10 * MB - MB / 2, 10 * MB + MB / 2)));
        assert_eq!(size_range("512"), Some((512, 513)));
        assert_eq!(size_range("prazdne"), Some((0, 1)));
        assert_eq!(size_range("velke"), Some((100 * MB, u64::MAX)));
        assert_eq!(size_range("hodne"), None);
        assert_eq!(size_range("10 mbit"), None);
    }

    #[test]
    fn wildcards() {
        for (p, n, want) in [
            ("img_*", "img_0001.jpg", true),
            ("img_*", "my img_1.jpg", false),
            ("report?.docx", "report1.docx", true),
            ("report?.docx", "report.docx", false),
            ("report?.docx", "report12.docx", false),
            ("*fakt*2026*", "stara faktura 2026.pdf", true),
            ("*fakt*2026*", "2026 faktura.pdf", false),
            ("*.tar.gz", "a.tar.gz", true),
            ("*", "", true),
            ("a*b*c", "aXbXbc", true),
            ("a*b*c", "aXbXb", false),
        ] {
            assert_eq!(wildcard(p, n), want, "{p} {n}");
        }
    }
}
