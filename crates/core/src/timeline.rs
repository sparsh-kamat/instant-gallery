//! Month grouping and row layout for the virtualised grid.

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

/// Group `items` (after `filter`) into months by `key`, newest month first.
/// Must handle 50k items in a few milliseconds.
pub fn group_by_month(items: &[MediaItem], key: SortKey, filter: Filter) -> Vec<Section> {
    let _ = (items, key, filter);
    todo!("reel-core: group_by_month")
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
pub fn layout_rows(sections: &[Section], columns: usize) -> Vec<Row> {
    let _ = (sections, columns);
    todo!("reel-core: layout_rows")
}
