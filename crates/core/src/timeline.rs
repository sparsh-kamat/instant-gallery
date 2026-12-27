//! Month grouping and row layout for the virtualised grid.

use chrono::{Datelike, LocalResult, NaiveDate, TimeZone};

use crate::{Filter, MediaItem, SortKey};

/// One month on the timeline, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// e.g. "December 2026" (local time zone).
    pub title: String,
    /// Indices into the `items` slice given to [`group_by_month`], newest first
    /// (ties broken by path so the order is stable).
    pub items: Vec<usize>,
}

const MONTH_NAMES: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September",
    "October", "November", "December",
];

/// Group `items` (after `filter`) into sections by the first letter of the
/// file name, A to Z, with everything that does not start with A to Z (digits,
/// symbols, other alphabets) in one leading "#" section. Ties inside a letter are broken by the full path, then by the
/// original index, so the order is stable.
pub fn group_by_name(items: &[MediaItem], filter: Filter) -> Vec<Section> {
    // One lowercase name per item, allocated up front, so the sort below
    // compares strings without re-lowercasing on every comparison.
    let names: Vec<(String, usize)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| filter.accepts(it.kind))
        .map(|(i, it)| (file_name_lower(&it.path), i))
        .collect();
    let mut order: Vec<(&str, usize)> = names.iter().map(|(n, i)| (n.as_str(), *i)).collect();
    // Section first: "~" and non-ASCII letters compare greater than "z", and
    // would otherwise start a second "#" section at the end.
    let section_of = |name: &str| name.chars().next().map_or(0, letter_of);
    order.sort_unstable_by(|a, b| {
        section_of(a.0)
            .cmp(&section_of(b.0))
            .then_with(|| a.0.cmp(b.0))
            .then_with(|| items[a.1].path.cmp(&items[b.1].path))
            .then_with(|| a.1.cmp(&b.1))
    });
    let mut sections: Vec<Section> = Vec::new();
    let mut current: Option<u8> = None;
    for (name, i) in order {
        let letter = section_of(name);
        if current != Some(letter) {
            current = Some(letter);
            sections.push(Section { title: letter_title(letter), items: Vec::new() });
        }
        sections.last_mut().expect("pushed above").items.push(i);
    }
    sections
}

/// Lowercase file name (no directory). Empty when there is none.
fn file_name_lower(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Section letter of a first character: 1..=26 for `a`..`z`, 0 for "#".
fn letter_of(c: char) -> u8 {
    if c.is_ascii_alphabetic() {
        (c.to_ascii_lowercase() as u8) - b'a' + 1
    } else {
        0
    }
}

/// Section title for a [`letter_of`] value.
fn letter_title(letter: u8) -> String {
    if letter == 0 {
        "#".to_string()
    } else {
        ((b'A' + letter - 1) as char).to_string()
    }
}

/// Group `items` (after `filter`) into months by `key`, newest month first.
/// Must handle 50k items in a few milliseconds.
///
/// Months are computed in the local time zone (`chrono::Local`).
pub fn group_by_month(items: &[MediaItem], key: SortKey, filter: Filter) -> Vec<Section> {
    group_by_month_in(items, key, filter, &chrono::Local)
}

/// [`group_by_month`] in an explicit time zone (used by tests).
pub fn group_by_month_in<Tz: TimeZone>(
    items: &[MediaItem],
    key: SortKey,
    filter: Filter,
    tz: &Tz,
) -> Vec<Section> {
    let mut order: Vec<(i64, usize)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| filter.accepts(it.kind))
        .map(|(i, it)| (it.sort_time(key), i))
        .collect();
    order.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| items[a.1].path.cmp(&items[b.1].path))
            .then_with(|| a.1.cmp(&b.1))
    });

    let mut sections: Vec<Section> = Vec::new();
    // The current month as a half-open UTC range, so the (slow on some
    // platforms) local time zone conversion runs about once per month instead
    // of once per item.
    let mut range: Option<MonthRange> = None;
    for (t, i) in order {
        let in_range = matches!(&range, Some(r) if t >= r.start && t < r.end);
        if !in_range {
            let r = MonthRange::containing(t, tz);
            let same_month = matches!(&range, Some(prev) if prev.year == r.year && prev.month == r.month);
            if !same_month {
                sections.push(Section { title: r.title(), items: Vec::new() });
            }
            range = Some(r);
        }
        sections.last_mut().expect("pushed above").items.push(i);
    }
    sections
}

struct MonthRange {
    year: i32,
    month: u32,
    /// Unix seconds, inclusive.
    start: i64,
    /// Unix seconds, exclusive.
    end: i64,
}

impl MonthRange {
    fn containing<Tz: TimeZone>(t: i64, tz: &Tz) -> MonthRange {
        let local = match tz.timestamp_opt(t, 0) {
            LocalResult::Single(d) | LocalResult::Ambiguous(d, _) => d.naive_local(),
            // Out of chrono's range: clamp into a sane, recognisable month.
            LocalResult::None => {
                return MonthRange { year: 1970, month: 1, start: t, end: t.saturating_add(1) };
            }
        };
        let (year, month) = (local.year(), local.month());
        let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
        match (month_start(year, month, tz), month_start(ny, nm, tz)) {
            (Some(start), Some(end)) if start <= t && t < end => MonthRange { year, month, start, end },
            // Unusual time zone transitions: fall back to a range of just this
            // second, so the next item gets converted on its own.
            _ => MonthRange { year, month, start: t, end: t.saturating_add(1) },
        }
    }

    fn title(&self) -> String {
        format!("{} {}", MONTH_NAMES[(self.month - 1) as usize], self.year)
    }
}

/// First instant of the local month, as Unix seconds.
fn month_start<Tz: TimeZone>(year: i32, month: u32, tz: &Tz) -> Option<i64> {
    let midnight = NaiveDate::from_ymd_opt(year, month, 1)?.and_hms_opt(0, 0, 0)?;
    match tz.from_local_datetime(&midnight) {
        LocalResult::Single(d) | LocalResult::Ambiguous(d, _) => Some(d.timestamp()),
        // Midnight skipped by a DST jump (a few zones do this): the month
        // starts at the first valid local time, an hour or so later.
        LocalResult::None => (1..=3).find_map(|h| {
            let later = midnight + chrono::Duration::hours(h);
            tz.from_local_datetime(&later).earliest().map(|d| d.timestamp())
        }),
    }
}

/// One row of the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// Month heading.
    Header { title: String, count: usize },
    /// Up to `columns` tiles: `sections[section].items[start..start + len]`.
    Tiles { section: usize, start: usize, len: usize },
}

/// Lay sections out as rows for a grid `columns` wide (`columns >= 1`):
/// a Header row, then that section's tiles in rows of `columns`.
///
/// `columns == 0` is treated as 1. Empty sections produce no rows at all.
pub fn layout_rows(sections: &[Section], columns: usize) -> Vec<Row> {
    let columns = columns.max(1);
    let rows: usize = sections
        .iter()
        .filter(|s| !s.items.is_empty())
        .map(|s| 1 + s.items.len().div_ceil(columns))
        .sum();
    let mut out = Vec::with_capacity(rows);
    for (si, section) in sections.iter().enumerate() {
        let n = section.items.len();
        if n == 0 {
            continue;
        }
        out.push(Row::Header { title: section.title.clone(), count: n });
        let mut start = 0;
        while start < n {
            let len = columns.min(n - start);
            out.push(Row::Tiles { section: si, start, len });
            start += len;
        }
    }
    out
}

/// Lay sections out as a "mosaic": justified rows that keep each item's aspect
/// ratio (`aspect[i]` is width / height of item `i`; missing or unusable
/// metadata reads as [`DEFAULT_ASPECT`]) instead of square-cropped tiles.
///
/// `target_units` is the row width measured in row heights (the same number
/// the grid view uses as its column count), so the two views stay comparable
/// when the tile size changes. Rows are filled greedily: an item starts a new
/// row when adding it would overflow. A section's last row is left as-is
/// (not stretched to the full width). Row heights are up to the caller; every
/// tile's *fraction* of its row's width can be read from the returned rows.
///
/// The returned [`Row::Tiles`] entries are the same shape the grid view
/// produces, so all navigation, scrubbing and the sticky header keep working.
pub fn layout_mosaic(sections: &[Section], aspects: &[f32], target_units: f32) -> Vec<Row> {
    let target = if target_units.is_finite() && target_units >= 1.0 { target_units } else { 1.0 };
    let aspect = |i: usize| aspects.get(i).copied().filter(|a| a.is_finite() && *a > 0.0).unwrap_or(DEFAULT_ASPECT);
    let mut out = Vec::new();
    for (si, section) in sections.iter().enumerate() {
        let n = section.items.len();
        if n == 0 {
            continue;
        }
        out.push(Row::Header { title: section.title.clone(), count: n });
        let mut start = 0usize;
        let mut sum = 0.0f32;
        for (k, &item) in section.items.iter().enumerate() {
            let a = aspect(item);
            // A row that is already full starts a new one for this item.
            if k > start && sum + a > target {
                out.push(Row::Tiles { section: si, start, len: k - start });
                start = k;
                sum = 0.0;
            }
            sum += a;
        }
        out.push(Row::Tiles { section: si, start, len: n - start });
    }
    out
}

/// Aspect ratio assumed when a file has no usable dimensions (a dehydrated
/// cloud file, a failed metadata read): a typical 4:3 photo.
pub const DEFAULT_ASPECT: f32 = 4.0 / 3.0;

// ---------------------------------------------------------------------------
// On this day

/// Does a photo taken on `date` belong to "On this day" for `today`?
/// Same month and day in an earlier year; never the current (or a later)
/// year. On 28 February of a year without a 29 February, 29 February
/// photos of earlier years are included too, so that day is not skipped.
pub fn is_on_this_day(date: NaiveDate, today: NaiveDate) -> bool {
    if date.year() >= today.year() {
        return false;
    }
    let same_day = date.month() == today.month() && date.day() == today.day();
    let leap_day_catch_up = today.month() == 2
        && today.day() == 28
        && !is_leap_year(today.year())
        && date.month() == 2
        && date.day() == 29;
    same_day || leap_day_catch_up
}

fn is_leap_year(year: i32) -> bool {
    NaiveDate::from_ymd_opt(year, 2, 29).is_some()
}

/// Items from `today`'s month and day in earlier years, one section per year
/// (newest year first), each newest first, titled like "2023 · 3 years ago".
/// Section items index into `items`. The date is the one the timeline uses
/// (`key`, in `tz`).
pub fn on_this_day<Tz: TimeZone>(items: &[MediaItem], key: SortKey, today: NaiveDate, tz: &Tz) -> Vec<Section> {
    // Local dates differ from UTC dates by at most a day, so only items whose
    // UTC month and day are near today's get the (slower) time zone conversion.
    let target = day_of_leap_year(today.month(), today.day());
    let mut hits: Vec<(i32, i64, usize)> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let t = it.sort_time(key);
        let Some(utc) = chrono::DateTime::from_timestamp(t, 0) else { continue };
        let u = utc.date_naive();
        let diff = (day_of_leap_year(u.month(), u.day()) - target).abs();
        if diff > 2 && diff < 364 {
            continue;
        }
        let local = match tz.timestamp_opt(t, 0) {
            LocalResult::Single(d) | LocalResult::Ambiguous(d, _) => d.date_naive(),
            LocalResult::None => continue,
        };
        if is_on_this_day(local, today) {
            hits.push((local.year(), t, i));
        }
    }
    hits.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| items[a.2].path.cmp(&items[b.2].path))
    });
    let mut sections: Vec<Section> = Vec::new();
    let mut current = None;
    for (year, _, i) in hits {
        if current != Some(year) {
            current = Some(year);
            sections.push(Section { title: year_title(year, today.year()), items: Vec::new() });
        }
        sections.last_mut().expect("pushed above").items.push(i);
    }
    sections
}

/// The banner sentence for [`on_this_day`] sections, e.g.
/// "4 photos from 2022 and 2019". Years are read from the section titles.
pub fn on_this_day_summary(sections: &[Section], items: &[MediaItem]) -> String {
    let count: usize = sections.iter().map(|s| s.items.len()).sum();
    let all_photos = sections.iter().flat_map(|s| &s.items).all(|&i| items.get(i).is_some_and(|it| it.kind == crate::MediaKind::Photo));
    let noun = match (all_photos, count) {
        (true, 1) => "photo",
        (true, _) => "photos",
        (false, 1) => "item",
        (false, _) => "items",
    };
    let years: Vec<&str> = sections.iter().filter_map(|s| s.title.split(' ').next()).collect();
    let from = match years.as_slice() {
        [] => String::new(),
        [a] => (*a).to_string(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more years", rest.len()),
    };
    format!("{count} {noun} from {from}")
}

/// "2023 · 3 years ago".
pub fn year_title(year: i32, this_year: i32) -> String {
    let ago = this_year - year;
    if ago == 1 {
        format!("{year} \u{00B7} 1 year ago")
    } else {
        format!("{year} \u{00B7} {ago} years ago")
    }
}

/// Zero-based day number inside a leap year, so 29 February has a place.
fn day_of_leap_year(month: u32, day: u32) -> i32 {
    NaiveDate::from_ymd_opt(2000, month, day).map_or(0, |d| d.ordinal0() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MediaKind, Metadata};
    use chrono::{FixedOffset, Utc};
    use std::path::PathBuf;

    fn item(id: i64, path: &str, kind: MediaKind, taken: Option<i64>, modified: i64) -> MediaItem {
        MediaItem {
            id,
            path: PathBuf::from(path),
            kind,
            size: 1,
            modified,
            created: modified,
            favorite: false,
            meta: Metadata { taken, ..Metadata::default() },
        }
    }

    fn ts(y: i32, m: u32, d: u32, h: u32) -> i64 {
        Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap().timestamp()
    }

    #[test]
    fn empty() {
        assert!(group_by_month(&[], SortKey::Taken, Filter::All).is_empty());
        assert!(layout_rows(&[], 4).is_empty());
    }

    #[test]
    fn groups_newest_first_with_stable_ties() {
        let items = vec![
            item(1, "b.jpg", MediaKind::Photo, Some(ts(2026, 12, 3, 12)), 0),
            item(2, "a.jpg", MediaKind::Photo, Some(ts(2026, 12, 3, 12)), 0),
            item(3, "c.mp4", MediaKind::Video, Some(ts(2026, 11, 30, 12)), 0),
            item(4, "d.jpg", MediaKind::Photo, Some(ts(2026, 12, 25, 12)), 0),
            item(5, "e.jpg", MediaKind::Photo, Some(ts(2025, 1, 1, 12)), 0),
        ];
        let s = group_by_month_in(&items, SortKey::Taken, Filter::All, &Utc);
        let titles: Vec<_> = s.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["December 2026", "November 2026", "January 2025"]);
        assert_eq!(s[0].items, vec![3, 1, 0]); // d, then a/b tie broken by path
        assert_eq!(s[1].items, vec![2]);
        assert_eq!(s[2].items, vec![4]);
    }

    #[test]
    fn filter_and_sort_key() {
        let items = vec![
            item(1, "a.jpg", MediaKind::Photo, Some(ts(2020, 5, 1, 12)), ts(2026, 1, 1, 12)),
            item(2, "b.mp4", MediaKind::Video, None, ts(2026, 2, 1, 12)),
        ];
        let photos = group_by_month_in(&items, SortKey::Taken, Filter::Photos, &Utc);
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].title, "May 2020");
        assert_eq!(photos[0].items, vec![0]);
        let videos = group_by_month_in(&items, SortKey::Taken, Filter::Videos, &Utc);
        assert_eq!(videos[0].title, "February 2026");
        assert_eq!(videos[0].items, vec![1]);
        let by_modified = group_by_month_in(&items, SortKey::Modified, Filter::All, &Utc);
        let titles: Vec<_> = by_modified.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["February 2026", "January 2026"]);
    }

    #[test]
    fn month_boundaries_follow_time_zone() {
        // 2026-12-01 02:00 UTC is still November in UTC-5.
        let items = vec![
            item(1, "a.jpg", MediaKind::Photo, Some(ts(2026, 12, 1, 2)), 0),
            item(2, "b.jpg", MediaKind::Photo, Some(ts(2026, 12, 1, 6)), 0),
        ];
        let utc = group_by_month_in(&items, SortKey::Taken, Filter::All, &Utc);
        assert_eq!(utc.len(), 1);
        let ny = FixedOffset::west_opt(5 * 3600).unwrap();
        let local = group_by_month_in(&items, SortKey::Taken, Filter::All, &ny);
        let titles: Vec<_> = local.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["December 2026", "November 2026"]);
        // Exactly at the boundary belongs to the new month.
        let edge = vec![item(1, "a.jpg", MediaKind::Photo, Some(ts(2026, 12, 1, 0)), 0)];
        assert_eq!(group_by_month_in(&edge, SortKey::Taken, Filter::All, &Utc)[0].title, "December 2026");
        let before = vec![item(1, "a.jpg", MediaKind::Photo, Some(ts(2026, 12, 1, 0) - 1), 0)];
        assert_eq!(group_by_month_in(&before, SortKey::Taken, Filter::All, &Utc)[0].title, "November 2026");
    }

    #[test]
    fn extreme_timestamps_do_not_panic() {
        let items = vec![
            item(1, "a.jpg", MediaKind::Photo, Some(i64::MAX), 0),
            item(2, "b.jpg", MediaKind::Photo, Some(i64::MIN), 0),
            item(3, "c.jpg", MediaKind::Photo, Some(0), 0),
            item(4, "d.jpg", MediaKind::Photo, Some(-1), 0),
        ];
        let s = group_by_month(&items, SortKey::Taken, Filter::All);
        let total: usize = s.iter().map(|s| s.items.len()).sum();
        assert_eq!(total, 4);
    }

    #[test]
    fn layout() {
        let sections = vec![
            Section { title: "A".into(), items: (0..8).collect() }, // exactly 2 rows of 4
            Section { title: "Empty".into(), items: vec![] },
            Section { title: "B".into(), items: (8..13).collect() }, // 4 + 1
        ];
        let rows = layout_rows(&sections, 4);
        assert_eq!(
            rows,
            vec![
                Row::Header { title: "A".into(), count: 8 },
                Row::Tiles { section: 0, start: 0, len: 4 },
                Row::Tiles { section: 0, start: 4, len: 4 },
                Row::Header { title: "B".into(), count: 5 },
                Row::Tiles { section: 2, start: 0, len: 4 },
                Row::Tiles { section: 2, start: 4, len: 1 },
            ]
        );
        let one = layout_rows(&sections[..1], 1);
        assert_eq!(one.len(), 9);
        assert_eq!(layout_rows(&sections[..1], 0), one);
        let wide = layout_rows(&sections[..1], 100);
        assert_eq!(wide[1], Row::Tiles { section: 0, start: 0, len: 8 });
    }

    #[test]
    fn sort_by_name_groups_by_letter() {
        let items = vec![
            item(1, "C:/p/Bravo.jpg", MediaKind::Photo, Some(ts(2026, 12, 3, 12)), 0),
            item(2, "C:/p/alpha.png", MediaKind::Photo, Some(ts(2026, 11, 3, 12)), 0),
            item(3, "C:/p/1.txt-ish.jpg", MediaKind::Photo, Some(ts(2026, 10, 3, 12)), 0),
            item(4, "C:/p/beta.GIF", MediaKind::Photo, Some(ts(2026, 9, 3, 12)), 0),
            item(5, "C:/p/Beta.jpg", MediaKind::Photo, Some(ts(2026, 8, 3, 12)), 0),
        ];
        let s = group_by_name(&items, Filter::All);
        // "#" (digits and symbols) first, then letters; ties by path.
        let got: Vec<(&str, Vec<usize>)> = s.iter().map(|s| (s.title.as_str(), s.items.clone())).collect();
        assert_eq!(got, vec![("#", vec![2]), ("A", vec![1]), ("B", vec![3, 4, 0])]);
        // Same letter, same name: stable by path ("Beta.jpg" < "beta.GIF"
        // lowercased equal, so the shorter/sorted path wins).
        assert_eq!(s[2].items, vec![3, 4, 0]);
        // The filter applies.
        let mut videos = items.clone();
        videos[0].kind = MediaKind::Video;
        let photos = group_by_name(&videos, Filter::Photos);
        assert_eq!(photos.iter().map(|s| s.items.len()).sum::<usize>(), 4);
        assert!(group_by_name(&items, Filter::Videos).is_empty());
    }

    #[test]
    fn sort_by_name_has_one_symbol_section() {
        let names = ["zebra.jpg", "~tmp.jpg", "\u{e9}lan.jpg", "1.jpg", "\u{41c}.jpg", "apple.jpg"];
        let items: Vec<MediaItem> = names
            .iter()
            .enumerate()
            .map(|(i, n)| item(i as i64 + 1, &format!("C:/p/{n}"), MediaKind::Photo, None, 0))
            .collect();
        let s = group_by_name(&items, Filter::All);
        let got: Vec<(&str, Vec<usize>)> = s.iter().map(|s| (s.title.as_str(), s.items.clone())).collect();
        assert_eq!(got, vec![("#", vec![3, 1, 2, 4]), ("A", vec![5]), ("Z", vec![0])]);
    }

    #[test]
    fn mosaic_rows_are_justified() {
        // Aspects: 1, 2, 1, 1.5 with target 4: 1+2+1 fits (4 <= 4), 1.5
        // would overflow, so it starts the next (and last) row.
        let aspects = vec![1.0, 2.0, 1.0, 1.5];
        let sections = vec![Section { title: "A".into(), items: vec![0, 1, 2, 3] }];
        let rows = layout_mosaic(&sections, &aspects, 4.0);
        assert_eq!(
            rows,
            vec![
                Row::Header { title: "A".into(), count: 4 },
                Row::Tiles { section: 0, start: 0, len: 3 },
                Row::Tiles { section: 0, start: 3, len: 1 },
            ]
        );
        // Empty sections produce no rows, like the grid layout.
        let empty = vec![Section { title: "E".into(), items: vec![] }];
        assert!(layout_mosaic(&empty, &aspects, 4.0).is_empty());
        // Two 1:2-tall tiles fit side by side in a one-unit row: a row is
        // closed only when adding one more would overflow.
        let tall = vec![0.5, 0.5, 0.5, 0.5];
        let rows = layout_mosaic(&sections, &tall, 1.0);
        assert_eq!(rows.len(), 3); // header + two rows of two tiles
        assert_eq!(rows[1], Row::Tiles { section: 0, start: 0, len: 2 });
        // Missing / negative / NaN aspects fall back to the default.
        let bad = vec![f32::NAN, -1.0];
        let sec2 = vec![Section { title: "B".into(), items: vec![0, 1] }];
        let rows = layout_mosaic(&sec2, &bad, 100.0);
        assert_eq!(rows[1], Row::Tiles { section: 0, start: 0, len: 2 });
        // A degenerate target is treated as 1.
        let rows = layout_mosaic(&sec2, &bad, 0.0);
        assert_eq!(rows[1], Row::Tiles { section: 0, start: 0, len: 1 });
        assert_eq!(rows[2], Row::Tiles { section: 0, start: 1, len: 1 });
    }

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn on_this_day_matches_earlier_years_only() {
        let today = date(2026, 3, 17);
        assert!(is_on_this_day(date(2025, 3, 17), today));
        assert!(is_on_this_day(date(2010, 3, 17), today));
        assert!(!is_on_this_day(date(2026, 3, 17), today), "never the current year");
        assert!(!is_on_this_day(date(2027, 3, 17), today), "never a later year");
        assert!(!is_on_this_day(date(2025, 3, 18), today));
        assert!(!is_on_this_day(date(2025, 4, 17), today));
    }

    #[test]
    fn on_this_day_leap_day() {
        // 28 Feb in a normal year also shows 29 Feb photos.
        let normal = date(2027, 2, 28);
        assert!(is_on_this_day(date(2024, 2, 28), normal));
        assert!(is_on_this_day(date(2024, 2, 29), normal));
        assert!(!is_on_this_day(date(2024, 3, 1), normal));
        // 28 Feb in a leap year does not: 29 Feb is tomorrow.
        let leap = date(2028, 2, 28);
        assert!(!is_on_this_day(date(2024, 2, 29), leap));
        assert!(is_on_this_day(date(2024, 2, 28), leap));
        // 29 Feb itself matches earlier 29 Febs only.
        assert!(is_on_this_day(date(2024, 2, 29), date(2028, 2, 29)));
        assert!(!is_on_this_day(date(2024, 2, 28), date(2028, 2, 29)));
    }

    #[test]
    fn on_this_day_groups_by_year_newest_first() {
        let mut items = vec![
            item(1, "C:\\p\\a.jpg", MediaKind::Photo, Some(ts(2023, 3, 17, 9)), 0),
            item(2, "C:\\p\\b.jpg", MediaKind::Photo, Some(ts(2019, 3, 17, 12)), 0),
            item(3, "C:\\p\\c.jpg", MediaKind::Video, Some(ts(2023, 3, 17, 15)), 0),
            item(4, "C:\\p\\d.jpg", MediaKind::Photo, Some(ts(2026, 3, 17, 12)), 0), // this year
            item(5, "C:\\p\\e.jpg", MediaKind::Photo, Some(ts(2023, 3, 18, 12)), 0),
            item(6, "C:\\p\\f.jpg", MediaKind::Photo, None, ts(2022, 3, 17, 12)), // falls back to created/modified
        ];
        items[5].created = ts(2022, 3, 17, 12);
        let sections = on_this_day(&items, SortKey::Taken, date(2026, 3, 17), &Utc);
        let got: Vec<(&str, Vec<usize>)> = sections.iter().map(|s| (s.title.as_str(), s.items.clone())).collect();
        assert_eq!(
            got,
            vec![
                ("2023 \u{00B7} 3 years ago", vec![2, 0]),
                ("2022 \u{00B7} 4 years ago", vec![5]),
                ("2019 \u{00B7} 7 years ago", vec![1]),
            ]
        );
        assert_eq!(year_title(2025, 2026), "2025 \u{00B7} 1 year ago");
    }

    #[test]
    fn on_this_day_uses_the_local_date() {
        // 23:30 UTC on 16 March is already 17 March at UTC+2.
        let items = vec![item(1, "a", MediaKind::Photo, Some(ts(2024, 3, 16, 23) + 1800), 0)];
        let east = FixedOffset::east_opt(2 * 3600).unwrap();
        assert_eq!(on_this_day(&items, SortKey::Taken, date(2026, 3, 17), &east).len(), 1);
        assert!(on_this_day(&items, SortKey::Taken, date(2026, 3, 17), &Utc).is_empty());
        assert!(on_this_day(&items, SortKey::Taken, date(2026, 3, 16), &east).is_empty());
    }

    #[test]
    fn on_this_day_wraps_around_new_year() {
        let items = vec![item(1, "a", MediaKind::Photo, Some(ts(2020, 12, 31, 12)), 0)];
        assert_eq!(on_this_day(&items, SortKey::Taken, date(2026, 12, 31), &Utc).len(), 1);
        let items = vec![item(1, "a", MediaKind::Photo, Some(ts(2020, 1, 1, 12)), 0)];
        assert_eq!(on_this_day(&items, SortKey::Taken, date(2026, 1, 1), &Utc).len(), 1);
    }

    #[test]
    fn summary_sentence() {
        let items: Vec<_> = (0..6).map(|i| item(i, &format!("p{i}"), MediaKind::Photo, Some(ts(2020, 3, 17, 12)), 0)).collect();
        let sec = |y: &str, v: Vec<usize>| Section { title: format!("{y} \u{00B7} x"), items: v };
        assert_eq!(on_this_day_summary(&[sec("2022", vec![0])], &items), "1 photo from 2022");
        assert_eq!(on_this_day_summary(&[sec("2022", vec![0, 1, 2]), sec("2019", vec![3])], &items), "4 photos from 2022 and 2019");
        assert_eq!(
            on_this_day_summary(&[sec("2022", vec![0]), sec("2021", vec![1]), sec("2019", vec![2]), sec("2015", vec![3])], &items),
            "4 photos from 2022, 2021 and 2 more years"
        );
        let mut mixed = items;
        mixed[1].kind = MediaKind::Video;
        assert_eq!(on_this_day_summary(&[sec("2022", vec![0, 1])], &mixed), "2 items from 2022");
    }

    #[test]
    fn fast_for_50k() {
        let base = ts(2026, 12, 17, 0);
        let items: Vec<_> = (0..50_000i64)
            .map(|i| item(i, &format!("C:\\p\\{i:06}.jpg"), MediaKind::Photo, Some(base - i * 4000), base))
            .collect();
        let t = std::time::Instant::now();
        let sections = group_by_month(&items, SortKey::Taken, Filter::All);
        let rows = layout_rows(&sections, 6);
        let elapsed = t.elapsed();
        let total: usize = sections.iter().map(|s| s.items.len()).sum();
        assert_eq!(total, 50_000);
        assert!(sections.len() >= 70 && sections.len() <= 80, "{}", sections.len());
        assert!(rows.len() > 50_000 / 6);
        // Debug build bound; release is a few ms.
        assert!(elapsed < std::time::Duration::from_millis(1000), "{elapsed:?}");
    }
}
