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
