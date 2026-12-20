//! The timeline grid: a lazily evaluated `slint::Model` of rows (month header
//! or a strip of tiles) plus a bounded LRU of decoded thumbnails.
//!
//! Only rows that the ListView instantiates (the visible ones) ever call
//! `row_data`, so that is where thumbnails are requested. When a thumbnail
//! arrives, only the one tile inside its row is updated, so its fade-in plays
//! and nothing else is re-created.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gallery_core::timeline::{Row, Section};
use gallery_core::{MediaItem, MediaKind};
use slint::{Image, Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use crate::util;
use crate::{RowData, TileData};

// ---------------------------------------------------------------------------
// Thumbnail cache

/// LRU of decoded thumbnails, bounded by count and by bytes.
pub struct ThumbCache {
    /// id -> (image, LRU stamp, bytes, the size it was *requested* at).
    map: HashMap<i64, (Image, u64, usize, u32)>,
    order: BTreeMap<u64, i64>,
    stamp: u64,
    bytes: usize,
    max_items: usize,
    max_bytes: usize,
    /// Requested and not yet answered, with the size asked for.
    pub pending: HashMap<i64, u32>,
    /// Size (longest edge) thumbnails should have; smaller cached ones are upgraded.
    pub want: u32,
    /// Failed to load; not retried until the next rescan.
    pub failed: HashSet<i64>,
}

impl ThumbCache {
    pub fn new(max_items: usize, max_bytes: usize) -> Self {
        ThumbCache {
            map: HashMap::new(),
            order: BTreeMap::new(),
            stamp: 0,
            bytes: 0,
            max_items,
            max_bytes,
            pending: HashMap::new(),
            want: 0,
            failed: HashSet::new(),
        }
    }

    /// Look up and mark as recently used.
    pub fn get(&mut self, id: i64) -> Option<Image> {
        self.stamp += 1;
        let stamp = self.stamp;
        let entry = self.map.get_mut(&id)?;
        self.order.remove(&entry.1);
        entry.1 = stamp;
        self.order.insert(stamp, id);
        Some(entry.0.clone())
    }

    /// Look up without touching the LRU order.
    pub fn peek(&self, id: i64) -> Option<Image> {
        self.map.get(&id).map(|e| e.0.clone())
    }

    /// Size the cached image for `id` was requested at.
    #[cfg(test)]
    pub fn size_of(&self, id: i64) -> Option<u32> {
        self.map.get(&id).map(|e| e.3)
    }

    /// Re-tag a cached image (a failed upgrade must not be retried forever).
    pub fn retag(&mut self, id: i64, size: u32) {
        if let Some(e) = self.map.get_mut(&id) {
            e.3 = size;
        }
    }

    /// Should a request go out for `id` now? (None cached or cached smaller
    /// than wanted; not pending; not failed without an image.)
    pub fn needs_request(&self, id: i64) -> bool {
        if self.pending.contains_key(&id) {
            return false;
        }
        match self.map.get(&id) {
            Some(e) => e.3 < self.want,
            None => !self.failed.contains(&id),
        }
    }

    pub fn insert(&mut self, id: i64, image: Image, bytes: usize, size: u32) {
        self.stamp += 1;
        if let Some(old) = self.map.insert(id, (image, self.stamp, bytes, size)) {
            self.order.remove(&old.1);
            self.bytes -= old.2;
        }
        self.order.insert(self.stamp, id);
        self.bytes += bytes;
        while self.map.len() > self.max_items || (self.bytes > self.max_bytes && self.map.len() > 1) {
            let Some((&oldest, &victim)) = self.order.iter().next() else { break };
            self.order.remove(&oldest);
            if let Some(e) = self.map.remove(&victim) {
                self.bytes -= e.2;
            }
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

// ---------------------------------------------------------------------------
// Grid model

/// Heights used by the Slint side (keep in sync with ui/components/grid.slint).
pub const GAP: f32 = 4.0;
pub const HEADER_FIRST: f32 = 52.0;
pub const HEADER: f32 = 64.0;

#[derive(Default)]
pub struct GridState {
    /// Items of the current view; `sections` index into this.
    pub items: Arc<Vec<MediaItem>>,
    pub sections: Vec<Section>,
    pub rows: Vec<Row>,
    pub columns: usize,
    /// flat position -> index into `items`.
    pub flat: Vec<usize>,
    /// section -> flat position of its first item.
    pub section_start: Vec<usize>,
    /// flat position -> row.
    pub flat_row: Vec<usize>,
    /// row -> section.
    pub row_section: Vec<usize>,
    pub id_to_flat: HashMap<i64, usize>,
    pub dark: bool,
    tile_models: HashMap<usize, Rc<VecModel<TileData>>>,
    tile_order: VecDeque<usize>,
}

const MAX_TILE_MODELS: usize = 384;

/// Asks the backend for a thumbnail (item id, path).
pub type ThumbRequest = Box<dyn Fn(i64, &Path)>;

pub struct GridModel {
    st: RefCell<GridState>,
    notify: ModelNotify,
    thumbs: Rc<RefCell<ThumbCache>>,
    request: ThumbRequest,
}

/// Height of row `i`; must match the row heights in grid.slint.
fn row_height(i: usize, row: &Row, tile_px: f32) -> f32 {
    match row {
        Row::Header { .. } if i == 0 => HEADER_FIRST,
        Row::Header { .. } => HEADER,
        Row::Tiles { .. } => tile_px + GAP,
    }
}

impl GridModel {
    pub fn new(thumbs: Rc<RefCell<ThumbCache>>, request: ThumbRequest) -> Self {
        GridModel { st: RefCell::new(GridState { columns: 1, ..Default::default() }), notify: ModelNotify::default(), thumbs, request }
    }

    pub fn set_dark(&self, dark: bool) {
        self.st.borrow_mut().dark = dark;
    }

    /// Replace the view's items and sections and lay them out.
    pub fn set_content(
        &self,
        items: Arc<Vec<MediaItem>>,
        sections: Vec<Section>,
        layout: &dyn Fn(&[Section], usize) -> Vec<Row>,
    ) {
        {
            let mut st = self.st.borrow_mut();
            let total: usize = sections.iter().map(|s| s.items.len()).sum();
            let mut flat = Vec::with_capacity(total);
            let mut section_start = Vec::with_capacity(sections.len());
            let mut id_to_flat = HashMap::with_capacity(total);
            for s in &sections {
                section_start.push(flat.len());
                for &i in &s.items {
                    if let Some(item) = items.get(i) {
                        id_to_flat.insert(item.id, flat.len());
                    }
                    flat.push(i);
                }
            }
            st.items = items;
            st.sections = sections;
            st.flat = flat;
            st.section_start = section_start;
            st.id_to_flat = id_to_flat;
        }
        let columns = self.st.borrow().columns;
        self.relayout(columns, layout);
    }

    /// Recompute rows for a new column count.
    pub fn relayout(&self, columns: usize, layout: &dyn Fn(&[Section], usize) -> Vec<Row>) {
        {
            let mut st = self.st.borrow_mut();
            let columns = columns.max(1);
            let rows = layout(&st.sections, columns);
            let mut flat_row = vec![0usize; st.flat.len()];
            let mut row_section = Vec::with_capacity(rows.len());
            // Headers come in section order.
            let mut headers_seen = 0usize;
            for (ri, row) in rows.iter().enumerate() {
                match row {
                    Row::Header { .. } => {
                        row_section.push(headers_seen);
                        headers_seen += 1;
                    }
                    Row::Tiles { section, start, len } => {
                        row_section.push(*section);
                        let base = st.section_start.get(*section).copied().unwrap_or(0) + start;
                        for f in base..(base + len).min(flat_row.len()) {
                            flat_row[f] = ri;
                        }
                    }
                }
            }
            st.rows = rows;
            st.columns = columns;
            st.flat_row = flat_row;
            st.row_section = row_section;
            st.tile_models.clear();
            st.tile_order.clear();
        }
        self.notify.reset();
    }

    pub fn len(&self) -> usize {
        self.st.borrow().flat.len()
    }

    pub fn item_at(&self, flat: usize) -> Option<MediaItem> {
        let st = self.st.borrow();
        st.flat.get(flat).and_then(|&i| st.items.get(i)).cloned()
    }

    pub fn is_video_at(&self, flat: usize) -> bool {
        let st = self.st.borrow();
        st.flat.get(flat).and_then(|&i| st.items.get(i)).is_some_and(|it| it.kind == MediaKind::Video)
    }

    pub fn flat_of_id(&self, id: i64) -> Option<usize> {
        self.st.borrow().id_to_flat.get(&id).copied()
    }

    pub fn row_of_flat(&self, flat: usize) -> Option<usize> {
        self.st.borrow().flat_row.get(flat).copied()
    }

    /// First flat position shown in `row` (for a header: its section's first item).
    pub fn first_flat_of_row(&self, row: usize) -> Option<usize> {
        let st = self.st.borrow();
        match st.rows.get(row)? {
            Row::Header { .. } => st.row_section.get(row).and_then(|s| st.section_start.get(*s)).copied(),
            Row::Tiles { section, start, .. } => st.section_start.get(*section).map(|b| b + start),
        }
    }

    fn tiles_of_row(&self, row: usize) -> Option<(usize, usize)> {
        let st = self.st.borrow();
        match st.rows.get(row)? {
            Row::Tiles { section, start, len } => Some((st.section_start.get(*section)? + start, *len)),
            Row::Header { .. } => None,
        }
    }

    /// Row index and title of every month header, and the row count (for the
    /// timeline scrubber).
    pub fn header_layout(&self) -> (Vec<usize>, Vec<String>, usize) {
        let st = self.st.borrow();
        let mut rows = Vec::new();
        let mut titles = Vec::new();
        for (i, r) in st.rows.iter().enumerate() {
            if let Row::Header { title, .. } = r {
                rows.push(i);
                titles.push(title.clone());
            }
        }
        (rows, titles, st.rows.len())
    }

    pub fn is_header(&self, row: usize) -> bool {
        matches!(self.st.borrow().rows.get(row), Some(Row::Header { .. }))
    }

    /// Title and item count of the section containing `row`.
    pub fn section_of_row(&self, row: usize) -> Option<(String, usize)> {
        let st = self.st.borrow();
        let s = st.sections.get(*st.row_section.get(row)?)?;
        Some((s.title.clone(), s.items.len()))
    }

    /// Exact y offset of `row` and the total content height for a tile size.
    pub fn row_offset(&self, row: usize, tile_px: f32) -> (f32, f32) {
        let st = self.st.borrow();
        let mut y = 0.0;
        let mut total = 0.0;
        for (i, r) in st.rows.iter().enumerate() {
            if i == row {
                y = total;
            }
            total += row_height(i, r, tile_px);
        }
        (y, total)
    }

    /// The last row of a page that starts at `row` and fills `height`
    /// (the last row may be cut off).
    pub fn last_row_covering(&self, row: usize, height: f32, tile_px: f32) -> usize {
        let st = self.st.borrow();
        let mut covered = 0.0;
        let mut last = row;
        for (i, r) in st.rows.iter().enumerate().skip(row) {
            last = i;
            covered += row_height(i, r, tile_px);
            if covered >= height {
                break;
            }
        }
        last
    }

    /// Keyboard navigation. Returns the new flat position.
    pub fn navigate(&self, from: usize, action: Nav, page_rows: usize) -> Option<usize> {
        let n = self.len();
        if n == 0 {
            return None;
        }
        let from = from.min(n - 1);
        let vertical = |from: usize, down: bool| -> usize {
            let Some(row) = self.row_of_flat(from) else { return from };
            let Some((first, _)) = self.tiles_of_row(row) else { return from };
            let col = from - first;
            let rows = self.st.borrow().rows.len();
            let mut r = row;
            loop {
                if down {
                    if r + 1 >= rows {
                        return from;
                    }
                    r += 1;
                } else {
                    if r == 0 {
                        return from;
                    }
                    r -= 1;
                }
                if let Some((f, len)) = self.tiles_of_row(r) {
                    return f + col.min(len.saturating_sub(1));
                }
            }
        };
        Some(match action {
            Nav::Left => from.saturating_sub(1),
            Nav::Right => (from + 1).min(n - 1),
            Nav::Up => vertical(from, false),
            Nav::Down => vertical(from, true),
            Nav::PageUp => (0..page_rows.max(1)).fold(from, |f, _| vertical(f, false)),
            Nav::PageDown => (0..page_rows.max(1)).fold(from, |f, _| vertical(f, true)),
            Nav::Home => 0,
            Nav::End => n - 1,
        })
    }

    fn make_tile(&self, flat: usize, item: &MediaItem, dark: bool) -> TileData {
        let mut thumbs = self.thumbs.borrow_mut();
        let cached = thumbs.get(item.id);
        let failed = cached.is_none() && thumbs.failed.contains(&item.id);
        if thumbs.needs_request(item.id) {
            let want = thumbs.want;
            thumbs.pending.insert(item.id, want);
            (self.request)(item.id, &item.path);
        }
        TileData {
            flat: flat as i32,
            has_thumb: cached.is_some(),
            thumb: cached.unwrap_or_default(),
            failed,
            cloud: failed && gallery_win::is_cloud_placeholder(&item.path),
            placeholder: util::placeholder_color(item.id, dark),
            is_video: item.kind == MediaKind::Video,
            favorite: item.favorite,
            duration: item.meta.duration_ms.map(util::duration).unwrap_or_default().into(),
        }
    }

    /// Mark an item as a favorite (or not) in place: the heart on its tile
    /// changes, nothing is re-laid out.
    pub fn set_favorite(&self, id: i64, favorite: bool) {
        let (model, col) = {
            let mut st = self.st.borrow_mut();
            let Some(&flat) = st.id_to_flat.get(&id) else { return };
            let Some(&index) = st.flat.get(flat) else { return };
            if let Some(item) = Arc::make_mut(&mut st.items).get_mut(index) {
                item.favorite = favorite;
            }
            let Some(&row) = st.flat_row.get(flat) else { return };
            let Some(model) = st.tile_models.get(&row).cloned() else { return };
            let first = match st.rows.get(row) {
                Some(Row::Tiles { section, start, .. }) => st.section_start.get(*section).copied().unwrap_or(0) + start,
                _ => return,
            };
            (model, flat - first)
        };
        if let Some(mut tile) = model.row_data(col) {
            tile.favorite = favorite;
            model.set_row_data(col, tile);
        }
    }

    /// A thumbnail finished (or failed). Updates only the affected tile.
    pub fn on_thumbnail(&self, id: i64, image: Option<(Image, usize)>) {
        {
            let mut thumbs = self.thumbs.borrow_mut();
            // 0 = unknown (queue was cleared while the job ran): upgrade later.
            let asked = thumbs.pending.remove(&id).unwrap_or(0);
            match &image {
                Some((img, bytes)) => thumbs.insert(id, img.clone(), *bytes, asked),
                None if thumbs.peek(id).is_some() => {
                    let tag = if asked == 0 { thumbs.want } else { asked };
                    thumbs.retag(id, tag);
                }
                None => {
                    thumbs.failed.insert(id);
                }
            }
        }
        if image.is_none() && self.thumbs.borrow().peek(id).is_some() {
            return; // a failed upgrade keeps showing the old image
        }
        let (model, col, cloud) = {
            let st = self.st.borrow();
            let Some(&flat) = st.id_to_flat.get(&id) else { return };
            let cloud = image.is_none()
                && st.flat.get(flat).and_then(|&i| st.items.get(i)).is_some_and(|it| gallery_win::is_cloud_placeholder(&it.path));
            let Some(&row) = st.flat_row.get(flat) else { return };
            let Some(model) = st.tile_models.get(&row).cloned() else { return };
            let first = match st.rows.get(row) {
                Some(Row::Tiles { section, start, .. }) => st.section_start.get(*section).copied().unwrap_or(0) + start,
                _ => return,
            };
            (model, flat - first, cloud)
        };
        if let Some(mut tile) = model.row_data(col) {
            match image {
                Some((img, _)) => {
                    tile.thumb = img;
                    tile.has_thumb = true;
                }
                None => {
                    tile.failed = true;
                    tile.cloud = cloud;
                }
            }
            model.set_row_data(col, tile);
        }
    }

    /// Ask for upgrades of the thumbnails in rows `first..=last` (already
    /// instantiated rows are not rebuilt, so `make_tile` would not run again).
    /// Bottom rows first, so the top row ends up served first (LIFO queue).
    pub fn request_upgrades(&self, first: usize, last: usize) {
        let todo: Vec<(i64, std::path::PathBuf)> = {
            let st = self.st.borrow();
            let thumbs = self.thumbs.borrow();
            let mut v = Vec::new();
            for row in (first..=last).rev() {
                let Some(Row::Tiles { section, start, len }) = st.rows.get(row) else { continue };
                let Some(base) = st.section_start.get(*section).map(|b| b + start) else { continue };
                for f in base..(base + len).min(st.flat.len()) {
                    if let Some(item) = st.items.get(st.flat[f]) {
                        if thumbs.needs_request(item.id) {
                            v.push((item.id, item.path.clone()));
                        }
                    }
                }
            }
            v
        };
        for (id, path) in todo {
            let want = self.thumbs.borrow().want;
            self.thumbs.borrow_mut().pending.insert(id, want);
            (self.request)(id, &path);
        }
    }

    /// Forget which thumbnails failed (e.g. after a rescan) and what is queued.
    pub fn reset_thumbnail_state(&self) {
        let mut t = self.thumbs.borrow_mut();
        t.pending.clear();
        t.failed.clear();
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Nav {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

impl Nav {
    pub fn from_code(code: i32) -> Option<Nav> {
        Some(match code {
            0 => Nav::Left,
            1 => Nav::Right,
            2 => Nav::Up,
            3 => Nav::Down,
            4 => Nav::PageUp,
            5 => Nav::PageDown,
            6 => Nav::Home,
            7 => Nav::End,
            _ => return None,
        })
    }
}

impl Model for GridModel {
    type Data = RowData;

    fn row_count(&self) -> usize {
        self.st.borrow().rows.len()
    }

    fn row_data(&self, row: usize) -> Option<RowData> {
        let r = self.st.borrow().rows.get(row)?.clone();
        match r {
            Row::Header { title, count } => Some(RowData {
                is_header: true,
                title: title.into(),
                subtitle: util::items_label(count).into(),
                tiles: ModelRc::default(),
            }),
            Row::Tiles { section, start, len } => {
                let (items, base, dark, indices) = {
                    let st = self.st.borrow();
                    let base = st.section_start.get(section).copied()? + start;
                    let end = (base + len).min(st.flat.len());
                    (st.items.clone(), base, st.dark, st.flat[base..end].to_vec())
                };
                let tiles: Vec<TileData> = indices
                    .iter()
                    .enumerate()
                    .filter_map(|(k, &i)| items.get(i).map(|item| self.make_tile(base + k, item, dark)))
                    .collect();
                let model = Rc::new(VecModel::from(tiles));
                {
                    let mut st = self.st.borrow_mut();
                    if st.tile_models.insert(row, model.clone()).is_none() {
                        st.tile_order.push_back(row);
                    }
                    while st.tile_order.len() > MAX_TILE_MODELS {
                        if let Some(old) = st.tile_order.pop_front() {
                            st.tile_models.remove(&old);
                        }
                    }
                }
                Some(RowData {
                    is_header: false,
                    title: SharedString::default(),
                    subtitle: SharedString::default(),
                    tiles: ModelRc::from(model),
                })
            }
        }
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_evicts_oldest() {
        let mut c = ThumbCache::new(2, usize::MAX);
        c.insert(1, Image::default(), 10, 256);
        c.insert(2, Image::default(), 10, 256);
        assert!(c.get(1).is_some()); // 1 is now newest
        c.insert(3, Image::default(), 10, 256);
        assert!(c.peek(2).is_none());
        assert!(c.peek(1).is_some());
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn lru_respects_bytes() {
        let mut c = ThumbCache::new(100, 25);
        for i in 0..5 {
            c.insert(i, Image::default(), 10, 256);
        }
        assert_eq!(c.len(), 2);
    }

    // --- upgrade logic, driven through GridModel with a fake backend ---

    use std::path::PathBuf;

    fn item(id: i64) -> MediaItem {
        MediaItem {
            id,
            path: PathBuf::from(format!("C:/demo/{id}.jpg")),
            kind: MediaKind::Photo,
            size: 0,
            modified: 0,
            created: 0,
            favorite: false,
            meta: Default::default(),
        }
    }

    struct Fixture {
        grid: GridModel,
        thumbs: Rc<RefCell<ThumbCache>>,
        requests: Rc<RefCell<Vec<i64>>>,
    }

    fn fixture() -> Fixture {
        let thumbs = Rc::new(RefCell::new(ThumbCache::new(100, usize::MAX)));
        thumbs.borrow_mut().want = 256;
        let requests = Rc::new(RefCell::new(Vec::new()));
        let r2 = requests.clone();
        let grid = GridModel::new(thumbs.clone(), Box::new(move |id, _| r2.borrow_mut().push(id)));
        Fixture { grid, thumbs, requests }
    }

    fn make(f: &Fixture, id: i64) -> TileData {
        f.grid.make_tile(0, &item(id), false)
    }

    #[test]
    fn upgrade_requested_once_and_image_kept() {
        let f = fixture();
        assert!(!make(&f, 1).has_thumb);
        assert_eq!(f.requests.borrow().len(), 1);
        f.grid.on_thumbnail(1, Some((Image::default(), 10)));
        assert_eq!(f.thumbs.borrow().size_of(1), Some(256));
        // Same size wanted: nothing.
        assert!(make(&f, 1).has_thumb);
        assert_eq!(f.requests.borrow().len(), 1);
        // Bigger wanted: one upgrade request, image still shown, no repeats.
        f.thumbs.borrow_mut().want = 512;
        assert!(make(&f, 1).has_thumb);
        assert!(make(&f, 1).has_thumb);
        assert_eq!(f.requests.borrow().len(), 2);
        assert_eq!(f.thumbs.borrow().pending.get(&1), Some(&512));
        f.grid.on_thumbnail(1, Some((Image::default(), 20)));
        assert_eq!(f.thumbs.borrow().size_of(1), Some(512));
        make(&f, 1);
        assert_eq!(f.requests.borrow().len(), 2);
    }

    #[test]
    fn failed_upgrade_keeps_image_and_does_not_retry() {
        let f = fixture();
        make(&f, 7);
        f.grid.on_thumbnail(7, Some((Image::default(), 10)));
        f.thumbs.borrow_mut().want = 512;
        make(&f, 7);
        assert_eq!(f.requests.borrow().len(), 2);
        f.grid.on_thumbnail(7, None);
        assert!(f.thumbs.borrow().failed.is_empty());
        let t = make(&f, 7);
        assert!(t.has_thumb && !t.failed);
        assert_eq!(f.requests.borrow().len(), 2);
    }

    #[test]
    fn small_source_images_do_not_loop() {
        // The image's pixel size is irrelevant; only the requested size counts.
        let f = fixture();
        for _ in 0..5 {
            make(&f, 3);
            if f.thumbs.borrow().pending.contains_key(&3) {
                f.grid.on_thumbnail(3, Some((Image::default(), 4))); // tiny image
            }
        }
        assert_eq!(f.requests.borrow().len(), 1);
    }

    #[test]
    fn failure_without_image_marks_failed_once() {
        let f = fixture();
        make(&f, 9);
        f.grid.on_thumbnail(9, None);
        assert!(make(&f, 9).failed);
        assert_eq!(f.requests.borrow().len(), 1);
    }
}
