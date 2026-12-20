//! The timeline scrubber's maths: where each month starts (in pixels from the
//! top of the grid), which row is at a given track position, and which year
//! labels fit on the track without touching.
//!
//! The grid's rows have only three heights (first header, other headers, tile
//! rows), so every offset is computed from the header positions alone. The
//! table is rebuilt once per layout change (content, column count, tile size);
//! dragging only does a binary search.
//!
//! Track position `f` (0..=1) means a scroll offset of `f * (total - view)`,
//! so the top of the track is the top of the grid and the bottom is the end.

use crate::grid::{GAP, HEADER, HEADER_FIRST};

/// A year label on the track: text and position (0..=1 of the track).
#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    pub label: String,
    pub frac: f32,
}

#[derive(Default)]
pub struct Scrub {
    /// Row index of each month header, ascending.
    hdr_rows: Vec<usize>,
    titles: Vec<String>,
    total_rows: usize,
    tile_px: f32,
    view: f32,
    /// y offset of each month header.
    offsets: Vec<f32>,
    total: f32,
}

/// Height of the `k` headers above header `k`.
fn header_stack(k: usize) -> f32 {
    if k == 0 {
        0.0
    } else {
        HEADER_FIRST + (k - 1) as f32 * HEADER
    }
}

/// The year in a section title ("March 2019", "2023 · 3 years ago").
pub fn year_of(title: &str) -> Option<i32> {
    title
        .split_whitespace()
        .find(|t| t.len() == 4 && t.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|t| t.parse().ok())
        .filter(|y| (1900..=2200).contains(y))
}

impl Scrub {
    /// `hdr_rows`/`titles`: the header rows of the grid and their titles.
    pub fn new(hdr_rows: Vec<usize>, titles: Vec<String>, total_rows: usize, tile_px: f32, view: f32) -> Scrub {
        let mut s = Scrub { hdr_rows, titles, total_rows, tile_px, view, offsets: Vec::new(), total: 0.0 };
        s.recompute();
        s
    }

    fn recompute(&mut self) {
        let tile_row = self.tile_px + GAP;
        self.offsets = self.hdr_rows.iter().enumerate().map(|(k, &r)| header_stack(k) + (r - k) as f32 * tile_row).collect();
        let k = self.hdr_rows.len();
        self.total = header_stack(k) + self.total_rows.saturating_sub(k) as f32 * tile_row;
    }

    /// The tile size or the window height changed (cheap: no allocation of rows).
    pub fn set_metrics(&mut self, tile_px: f32, view: f32) {
        if tile_px != self.tile_px || view != self.view {
            self.tile_px = tile_px;
            self.view = view;
            self.recompute();
        }
    }

    #[cfg(test)]
    pub fn total_height(&self) -> f32 {
        self.total
    }

    /// Worth showing: the content is taller than two screens.
    pub fn is_useful(&self) -> bool {
        self.view > 0.0 && !self.hdr_rows.is_empty() && self.total > 2.0 * self.view
    }

    /// Scrollable distance.
    fn range(&self) -> f32 {
        (self.total - self.view).max(1.0)
    }

    /// Month (header index) containing offset `y`.
    fn section_at(&self, y: f32) -> usize {
        self.offsets.partition_point(|&o| o <= y).saturating_sub(1).min(self.hdr_rows.len().saturating_sub(1))
    }

    /// The row at the top of the view for track position `frac`, and the
    /// title of its month.
    pub fn seek(&self, frac: f32) -> Option<(usize, &str)> {
        if self.hdr_rows.is_empty() {
            return None;
        }
        let y = frac.clamp(0.0, 1.0) * self.range();
        let k = self.section_at(y);
        let hdr = self.hdr_rows[k];
        let head_h = if hdr == 0 { HEADER_FIRST } else { HEADER };
        let rel = y - self.offsets[k];
        let row = if rel < head_h {
            hdr
        } else {
            let last = self.hdr_rows.get(k + 1).map_or(self.total_rows, |&n| n).saturating_sub(1);
            (hdr + 1 + ((rel - head_h) / (self.tile_px + GAP)) as usize).min(last)
        };
        Some((row, &self.titles[k]))
    }

    /// Title of the month at track position `frac`.
    pub fn title_at(&self, frac: f32) -> Option<&str> {
        self.seek(frac).map(|(_, t)| t)
    }

    /// Track position (0..=1) of the top of `row`.
    pub fn frac_of_row(&self, row: usize) -> f32 {
        let before = self.hdr_rows.partition_point(|&h| h < row);
        let y = header_stack(before) + (row - before.min(row)) as f32 * (self.tile_px + GAP);
        (y / self.range()).clamp(0.0, 1.0)
    }

    /// Year labels for a track `track_h` pixels tall: the first month of each
    /// year (newest first), skipping any label closer than `min_gap` to the
    /// previous one or too close to the bottom edge to be drawn.
    pub fn ticks(&self, track_h: f32, min_gap: f32) -> Vec<Tick> {
        let mut out: Vec<Tick> = Vec::new();
        let mut last_year = None;
        let mut last_px = f32::NEG_INFINITY;
        for (k, title) in self.titles.iter().enumerate() {
            let year = year_of(title);
            if year.is_none() || year == last_year {
                continue;
            }
            last_year = year;
            let frac = (self.offsets[k] / self.range()).clamp(0.0, 1.0);
            let px = frac * track_h;
            if px - last_px >= min_gap && track_h - px >= min_gap * 0.5 {
                out.push(Tick { label: year.map(|y| y.to_string()).unwrap_or_default(), frac });
                last_px = px;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three months: 10 tiles/6 per row = 2 tile rows, etc. Rows:
    /// 0 H(Dec 2020) 1-2 tiles | 3 H(Nov 2020) 4-5 tiles | 6 H(Mar 2019) 7-9 tiles
    fn sample(view: f32) -> Scrub {
        Scrub::new(
            vec![0, 3, 6],
            vec!["December 2020".into(), "November 2020".into(), "March 2019".into()],
            10,
            96.0,
            view,
        )
    }

    const T: f32 = 96.0 + GAP;

    #[test]
    fn offsets_follow_row_heights() {
        let s = sample(100.0);
        assert_eq!(s.offsets[0], 0.0);
        assert_eq!(s.offsets[1], HEADER_FIRST + 2.0 * T);
        assert_eq!(s.offsets[2], HEADER_FIRST + HEADER + 4.0 * T);
        assert_eq!(s.total_height(), HEADER_FIRST + 2.0 * HEADER + 7.0 * T);
    }

    #[test]
    fn seek_finds_row_and_month() {
        let s = sample(100.0);
        assert_eq!(s.seek(0.0), Some((0, "December 2020")));
        // Bottom of the track is the last scroll offset, inside March 2019.
        let (row, title) = s.seek(1.0).unwrap();
        assert_eq!(title, "March 2019");
        assert!((7..=9).contains(&row));
        // Just inside the second month's tiles.
        let y = s.offsets[1] + HEADER + 1.0;
        let (row, title) = s.seek(y / s.range()).unwrap();
        assert_eq!((row, title), (4, "November 2020"));
        // Exactly on a header start.
        let (row, _) = s.seek(s.offsets[1] / s.range()).unwrap();
        assert_eq!(row, 3);
        // Out-of-range fractions clamp.
        assert_eq!(s.seek(-3.0).unwrap().0, 0);
        assert!(s.seek(9.0).unwrap().0 <= 9);
    }

    #[test]
    fn seek_and_frac_agree() {
        let s = sample(100.0);
        for row in [0, 1, 3, 4, 6, 7] {
            let f = s.frac_of_row(row);
            let (back, _) = s.seek(f).unwrap();
            assert_eq!(back, row, "row {row} via frac {f}");
        }
        assert_eq!(s.frac_of_row(0), 0.0);
    }

    #[test]
    fn empty_has_nothing() {
        let s = Scrub::new(vec![], vec![], 0, 100.0, 500.0);
        assert!(s.seek(0.5).is_none());
        assert!(!s.is_useful());
        assert!(s.ticks(400.0, 20.0).is_empty());
    }

    #[test]
    fn useful_only_when_taller_than_two_screens() {
        let s = sample(100.0);
        assert!(s.total_height() > 200.0 && s.is_useful());
        assert!(!sample(500.0).is_useful());
    }

    #[test]
    fn metrics_change_rescales() {
        let mut s = sample(100.0);
        let before = s.total_height();
        s.set_metrics(200.0, 100.0);
        assert!(s.total_height() > before);
    }

    #[test]
    fn year_labels_once_per_year() {
        let s = sample(100.0);
        let t = s.ticks(1000.0, 10.0);
        let labels: Vec<_> = t.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["2020", "2019"]);
        assert_eq!(t[0].frac, 0.0);
        assert!(t[1].frac > 0.5 && t[1].frac <= 1.0);
    }

    #[test]
    fn colliding_year_labels_are_skipped() {
        // 30 years of 12 two-row months on a short track: labels never closer than min_gap.
        let mut hdr = Vec::new();
        let mut titles = Vec::new();
        for i in 0..360 {
            hdr.push(i * 3);
            titles.push(format!("January {}", 2020 - i / 12));
        }
        let s = Scrub::new(hdr, titles, 360 * 3, 100.0, 600.0);
        let t = s.ticks(300.0, 22.0);
        assert!(!t.is_empty() && t.len() < 30);
        for w in t.windows(2) {
            assert!((w[1].frac - w[0].frac) * 300.0 >= 22.0 - 0.01);
        }
        assert_eq!(t[0].label, "2020");
    }

    #[test]
    fn parses_years() {
        assert_eq!(year_of("March 2019"), Some(2019));
        assert_eq!(year_of("2023 \u{00B7} 3 years ago"), Some(2023));
        assert_eq!(year_of("Unknown date"), None);
        assert_eq!(year_of("Folder 12345"), None);
    }
}
