//! Background library: cache first, then scan, diff and update.
//!
//! Threading model: one dedicated thread (`ig-library`) owns the [`Index`]
//! and the in-memory item list. The [`LibraryHandle`] talks to it over a
//! channel. Folder listing and metadata reading run on a private rayon pool
//! (`ig-scan-N`, at most 8 threads) so the library thread stays free to
//! answer commands (settings, forget) and to report progress while a scan is
//! running.

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, select, unbounded, Receiver, Sender};
use rayon::prelude::*;

use crate::index::{is_corruption, Index};
use crate::scan::{scan_roots, FileEntry};
use crate::{MediaItem, Metadata, MetadataProvider};

/// Events sent from the library thread. The callback runs on the library
/// thread; the UI must marshal to its own thread (e.g. `slint::invoke_from_event_loop`).
#[derive(Debug, Clone)]
pub enum LibraryEvent {
    /// The complete current list of items (order unspecified; currently by
    /// id). Sent once as soon as the cache is loaded (possibly empty), then
    /// again after any scan that changed something, and after `forget`.
    /// During a long metadata pass (first run) it is also sent every ~2 s
    /// so the grid fills in progressively. Always replace, never append.
    Items(Arc<Vec<MediaItem>>),
    /// Metadata reading progress for new or changed files.
    /// Starts with `done == 0` and ends with `done == total` for every pass
    /// that has work to do (unless the pass is cancelled by `set_roots`).
    Progress { done: usize, total: usize },
    /// A scan pass is complete (sent even if nothing changed).
    ScanFinished,
    /// Non-fatal problem worth showing to the user.
    Error(String),
}

pub struct LibraryConfig {
    /// SQLite file, e.g. %LOCALAPPDATA%\Instant Gallery\library.db.
    pub db_path: PathBuf,
    /// Folders to scan. If the index has a saved `roots` setting, the app
    /// decides which to use; the library just scans what it is given.
    /// See [`load_saved_roots`].
    pub roots: Vec<PathBuf>,
    /// Scan the roots right after loading the cache (the normal case). When
    /// false the library sends the cached `Items` and then waits: a scan
    /// starts only on [`LibraryHandle::rescan`] or [`LibraryHandle::set_roots`].
    /// Used when the app was started to open a single file.
    pub scan_on_start: bool,
}

impl LibraryConfig {
    /// A config that scans on start.
    pub fn new(db_path: PathBuf, roots: Vec<PathBuf>) -> LibraryConfig {
        LibraryConfig { db_path, roots, scan_on_start: true }
    }
}

/// Settings key under which [`LibraryHandle::set_roots`] stores the roots
/// (encoded with [`encode_roots`]).
pub const ROOTS_SETTING: &str = "roots";

/// Encode a list of folders for the `roots` setting (one path per line).
pub fn encode_roots(roots: &[PathBuf]) -> String {
    roots
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Decode the `roots` setting written by [`encode_roots`]. Blank lines are ignored.
pub fn decode_roots(value: &str) -> Vec<PathBuf> {
    value
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Read the saved `roots` setting straight from the index file, before the
/// library is started (so the app can pass them in [`LibraryConfig::roots`]).
/// `None` if nothing was saved or the index cannot be opened.
pub fn load_saved_roots(db_path: &Path) -> Option<Vec<PathBuf>> {
    let index = Index::open(db_path)
        .map_err(|e| log::warn!("library: cannot read saved roots: {e:#}"))
        .ok()?;
    let value = index.get_setting(ROOTS_SETTING).ok().flatten()?;
    Some(decode_roots(&value))
}

/// Upsert this many files per transaction.
const BATCH: usize = 500;
/// At most this often for `Progress`.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// At most this often for intermediate `Items` during a metadata pass.
const PARTIAL_ITEMS_INTERVAL: Duration = Duration::from_secs(2);

enum Command {
    Rescan,
    SetRoots(Vec<PathBuf>),
    Forget(PathBuf),
    SetFavorite(PathBuf, bool),
    GetSetting(String, Sender<Option<String>>),
    SetSetting(String, String),
    Shutdown,
}

/// Handle to the running library thread. Dropping it stops the thread.
pub struct LibraryHandle {
    tx: Sender<Command>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    thread_id: ThreadId,
}

/// Start the library thread.
///
/// Pipeline: open index -> `Items(cached)` -> `scan_roots` -> diff by
/// (path, size, modified) -> read metadata for new/changed files in parallel
/// via `provider` (sending `Progress` at most ~10x per second) -> upsert ->
/// remove missing -> `Items(updated)` if anything changed -> `ScanFinished`.
///
/// Notes for callers:
/// * `on_event` always runs on the library thread, never concurrently with
///   itself, and never while the library holds a lock. It must not block for
///   long and must not call [`LibraryHandle::get_setting`] (that would
///   deadlock; it returns `None` instead).
/// * `provider.read` is called concurrently from the library's rayon pool
///   threads (not the global pool).
/// * Files under roots that are missing or unreadable during a scan are
///   removed from the index like deleted files.
pub fn start(
    config: LibraryConfig,
    provider: Arc<dyn MetadataProvider>,
    on_event: impl Fn(LibraryEvent) + Send + 'static,
) -> LibraryHandle {
    let (tx, rx) = unbounded();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let thread = thread::Builder::new()
        .name("ig-library".into())
        .spawn(move || {
            let worker = Worker::new(config, provider, Box::new(on_event), rx, stop2);
            worker.run();
        })
        .expect("failed to spawn the library thread");
    let thread_id = thread.thread().id();
    LibraryHandle { tx, stop, thread: Some(thread), thread_id }
}

impl LibraryHandle {
    /// Queue another scan pass (coalesced if one is already queued).
    pub fn rescan(&self) {
        self.send(Command::Rescan);
    }

    /// Replace the scanned folders, persist them as the `roots` setting, and rescan.
    /// A pass already running is cancelled (work done so far is kept).
    pub fn set_roots(&self, roots: Vec<PathBuf>) {
        self.send(Command::SetRoots(roots));
    }

    /// Forget a file the app just deleted, then send `Items`.
    pub fn forget(&self, path: PathBuf) {
        self.send(Command::Forget(path));
    }

    /// Mark or unmark a file as a favorite (fire and forget). No `Items` event
    /// follows: the caller already knows, and later `Items` carry the flag.
    pub fn set_favorite(&self, path: PathBuf, favorite: bool) {
        self.send(Command::SetFavorite(path, favorite));
    }

    /// Read a setting from the index (blocking round trip to the library thread).
    ///
    /// The library thread answers between other work, so this normally takes
    /// well under a millisecond even during a scan; the only longer waits are
    /// right after [`start`] (opening the index) and during an upsert batch.
    pub fn get_setting(&self, key: &str) -> Option<String> {
        if thread::current().id() == self.thread_id {
            log::error!("library: get_setting called from the library thread (inside on_event)");
            return None;
        }
        let (reply_tx, reply_rx) = bounded(1);
        if self.tx.send(Command::GetSetting(key.to_owned(), reply_tx)).is_err() {
            return None;
        }
        reply_rx.recv().ok().flatten()
    }

    /// Write a setting (fire and forget).
    pub fn set_setting(&self, key: &str, value: &str) {
        self.send(Command::SetSetting(key.to_owned(), value.to_owned()));
    }

    fn send(&self, cmd: Command) {
        if self.tx.send(cmd).is_err() {
            log::warn!("library: thread is not running");
        }
    }
}

impl Drop for LibraryHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            if thread::current().id() != self.thread_id {
                let _ = t.join();
            }
        }
    }
}

/// How a scan pass ended.
#[derive(Debug, PartialEq, Eq)]
enum PassEnd {
    Finished,
    /// Cancelled by `set_roots`; another pass follows.
    Cancelled,
    /// Shutting down.
    Stopped,
}

struct Worker {
    index: Index,
    roots: Vec<PathBuf>,
    provider: Arc<dyn MetadataProvider>,
    on_event: Box<dyn Fn(LibraryEvent) + Send>,
    rx: Receiver<Command>,
    stop: Arc<AtomicBool>,
    pool: Option<rayon::ThreadPool>,
    /// Current library, by path.
    items: HashMap<PathBuf, MediaItem>,
    /// `items` changed since the last `Items` event.
    dirty: bool,
    rescan_pending: bool,
    /// Abort flag of the running pass (fresh per pass).
    pass_abort: Arc<AtomicBool>,
    /// Paths forgotten during the running pass; never re-added by it.
    forgotten: HashSet<PathBuf>,
}

impl Worker {
    fn new(
        config: LibraryConfig,
        provider: Arc<dyn MetadataProvider>,
        on_event: Box<dyn Fn(LibraryEvent) + Send>,
        rx: Receiver<Command>,
        stop: Arc<AtomicBool>,
    ) -> Worker {
        let threads = thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("ig-scan-{i}"))
            .panic_handler(|_| log::error!("library: a scan worker panicked"))
            .build()
            .map_err(|e| log::warn!("library: using the global rayon pool: {e}"))
            .ok();
        let mut errors = Vec::new();
        let index = match Index::open(&config.db_path) {
            Ok(ix) => ix,
            Err(e) => {
                log::error!("library: {e:#}");
                errors.push(format!("Could not open the library cache, so it will not be saved: {e:#}"));
                Index::open_in_memory().expect("in-memory SQLite")
            }
        };
        let worker = Worker {
            index,
            roots: config.roots,
            provider,
            on_event,
            rx,
            stop,
            pool,
            items: HashMap::new(),
            dirty: false,
            rescan_pending: config.scan_on_start,
            pass_abort: Arc::new(AtomicBool::new(false)),
            forgotten: HashSet::new(),
        };
        for e in errors {
            worker.emit(LibraryEvent::Error(e));
        }
        worker
    }

    fn run(mut self) {
        let t = Instant::now();
        self.load_cache();
        log::info!("library: {} cached items loaded in {:?}", self.items.len(), t.elapsed());
        self.emit_items();
        loop {
            while let Ok(cmd) = self.rx.try_recv() {
                self.handle(cmd, false);
            }
            if self.stopped() {
                return;
            }
            if self.rescan_pending {
                self.rescan_pending = false;
                if self.run_pass() == PassEnd::Stopped {
                    return;
                }
                continue;
            }
            match self.rx.recv() {
                Ok(cmd) => self.handle(cmd, false),
                Err(_) => return,
            }
        }
    }

    fn load_cache(&mut self) {
        let loaded = match self.index.load_all() {
            Ok(v) => v,
            Err(e) if is_corruption(&*e) => {
                log::warn!("library: cache is corrupt ({e:#}); rebuilding");
                if let Err(e) = self.index.reset() {
                    self.emit(LibraryEvent::Error(format!("Could not rebuild the library cache: {e:#}")));
                }
                Vec::new()
            }
            Err(e) => {
                self.emit(LibraryEvent::Error(format!("Could not read the library cache: {e:#}")));
                Vec::new()
            }
        };
        self.items = loaded.into_iter().map(|it| (it.path.clone(), it)).collect();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn emit(&self, event: LibraryEvent) {
        if !self.stopped() {
            (self.on_event)(event);
        }
    }

    fn emit_items(&mut self) {
        let mut list: Vec<MediaItem> = self.items.values().cloned().collect();
        list.sort_unstable_by_key(|it| it.id);
        self.dirty = false;
        self.emit(LibraryEvent::Items(Arc::new(list)));
    }

    fn spawn(&self, job: impl FnOnce() + Send + 'static) {
        match &self.pool {
            Some(pool) => pool.spawn(job),
            None => rayon::spawn(job),
        }
    }

    fn handle(&mut self, cmd: Command, in_pass: bool) {
        match cmd {
            Command::Rescan => self.rescan_pending = true,
            Command::SetRoots(roots) => {
                if let Err(e) = self.index.set_setting(ROOTS_SETTING, &encode_roots(&roots)) {
                    self.emit(LibraryEvent::Error(format!("Could not save the folder list: {e:#}")));
                }
                self.roots = roots;
                self.rescan_pending = true;
                if in_pass {
                    self.pass_abort.store(true, Ordering::SeqCst);
                }
            }
            Command::Forget(path) => {
                if let Err(e) = self.index.remove_paths(std::slice::from_ref(&path)) {
                    log::warn!("library: forget {}: {e:#}", path.display());
                }
                self.items.remove(&path);
                if in_pass {
                    self.forgotten.insert(path);
                }
                self.emit_items();
            }
            Command::SetFavorite(path, favorite) => {
                match self.index.set_favorite(&path, favorite) {
                    Ok(()) => {
                        if let Some(it) = self.items.get_mut(&path) {
                            it.favorite = favorite;
                        }
                    }
                    Err(e) => self.emit(LibraryEvent::Error(format!("Could not save the favorite: {e:#}"))),
                }
            }
            Command::GetSetting(key, reply) => {
                let value = self.index.get_setting(&key).unwrap_or_else(|e| {
                    log::warn!("library: get_setting {key}: {e:#}");
                    None
                });
                let _ = reply.send(value);
            }
            Command::SetSetting(key, value) => {
                if let Err(e) = self.index.set_setting(&key, &value) {
                    self.emit(LibraryEvent::Error(format!("Could not save a setting: {e:#}")));
                }
            }
            Command::Shutdown => self.stop.store(true, Ordering::SeqCst),
        }
    }

    /// Handle one command during a pass. Returns how the pass must end, if it must.
    fn handle_in_pass(&mut self, cmd: Result<Command, crossbeam_channel::RecvError>) -> Option<PassEnd> {
        match cmd {
            Ok(cmd) => self.handle(cmd, true),
            // Every handle is gone without a Shutdown (cannot normally happen).
            Err(_) => self.stop.store(true, Ordering::SeqCst),
        }
        self.pass_end()
    }

    fn pass_end(&self) -> Option<PassEnd> {
        if self.stopped() {
            Some(PassEnd::Stopped)
        } else if self.pass_abort.load(Ordering::SeqCst) {
            Some(PassEnd::Cancelled)
        } else {
            None
        }
    }

    fn run_pass(&mut self) -> PassEnd {
        let abort = Arc::new(AtomicBool::new(false));
        self.pass_abort = abort.clone();
        self.forgotten.clear();
        let cmd_rx = self.rx.clone();
        let t0 = Instant::now();

        // 1. List files (on the pool, so commands are still served).
        let roots = self.roots.clone();
        let (list_tx, list_rx) = bounded(1);
        self.spawn(move || {
            let files = catch_unwind(AssertUnwindSafe(|| scan_roots(&roots)));
            if let Ok(files) = files {
                let _ = list_tx.send(files);
            }
        });
        let listing = loop {
            select! {
                recv(list_rx) -> r => match r {
                    Ok(files) => break files,
                    Err(_) => {
                        self.emit(LibraryEvent::Error("Scanning folders failed unexpectedly.".into()));
                        self.emit(LibraryEvent::ScanFinished);
                        return PassEnd::Finished;
                    }
                },
                recv(cmd_rx) -> cmd => {
                    if let Some(end) = self.handle_in_pass(cmd) {
                        return end;
                    }
                }
            }
        };
        let t_list = t0.elapsed();

        // 2. Diff against what we know.
        let mut todo: Vec<FileEntry> = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::with_capacity(listing.len());
        for entry in listing {
            if self.forgotten.contains(&entry.path) || seen.contains(&entry.path) {
                continue;
            }
            seen.insert(entry.path.clone());
            let unchanged = matches!(
                self.items.get(&entry.path),
                Some(it) if it.size == entry.size && it.modified == entry.modified && it.kind == entry.kind
            );
            if !unchanged {
                todo.push(entry);
            }
        }
        let removed: Vec<PathBuf> = self.items.keys().filter(|p| !seen.contains(*p)).cloned().collect();
        drop(seen);
        if !removed.is_empty() {
            match self.index.remove_paths(&removed) {
                Ok(()) => {
                    for p in &removed {
                        self.items.remove(p);
                    }
                    self.dirty = true;
                }
                Err(e) => self.emit(LibraryEvent::Error(format!("Could not update the library cache: {e:#}"))),
            }
        }

        // 3. Read metadata for new / changed files, upserting in batches.
        let total = todo.len();
        if total > 0 {
            if let Some(end) = self.read_metadata(todo, abort) {
                return end;
            }
        }

        log::info!(
            "library: pass done in {:?} (listing {:?}); {} files, {} new/changed, {} removed",
            t0.elapsed(),
            t_list,
            self.items.len(),
            total,
            removed.len()
        );
        if self.dirty {
            self.emit_items();
        }
        self.emit(LibraryEvent::ScanFinished);
        PassEnd::Finished
    }

    /// Returns `Some` if the pass was interrupted.
    fn read_metadata(&mut self, todo: Vec<FileEntry>, abort: Arc<AtomicBool>) -> Option<PassEnd> {
        let total = todo.len();
        let cmd_rx = self.rx.clone();
        let (res_tx, res_rx) = unbounded::<(FileEntry, Metadata)>();
        let provider = self.provider.clone();
        let stop = self.stop.clone();
        self.spawn(move || {
            todo.into_par_iter().for_each_with(res_tx, |tx, entry| {
                if abort.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                    return;
                }
                let meta = read_one(&*provider, &entry);
                let _ = tx.send((entry, meta));
            });
        });

        self.emit(LibraryEvent::Progress { done: 0, total });
        let mut buf: Vec<(FileEntry, Metadata)> = Vec::with_capacity(BATCH);
        let mut done = 0usize;
        let mut reported = 0usize;
        let mut last_progress = Instant::now();
        let mut last_items = Instant::now();
        loop {
            let mut finished = false;
            select! {
                recv(res_rx) -> r => match r {
                    Ok(pair) => {
                        done += 1;
                        buf.push(pair);
                        // Grab whatever else is ready without waking up again.
                        while buf.len() < BATCH {
                            match res_rx.try_recv() {
                                Ok(pair) => { done += 1; buf.push(pair); }
                                Err(_) => break,
                            }
                        }
                        if buf.len() >= BATCH {
                            self.flush(&mut buf);
                        }
                    }
                    Err(_) => finished = true,
                },
                recv(cmd_rx) -> cmd => {
                    if let Some(end) = self.handle_in_pass(cmd) {
                        // Keep what was already read.
                        buf.extend(res_rx.try_iter());
                        self.flush(&mut buf);
                        return Some(end);
                    }
                },
                default(PROGRESS_INTERVAL) => {}
            }
            if finished {
                break;
            }
            if done != reported && last_progress.elapsed() >= PROGRESS_INTERVAL {
                self.emit(LibraryEvent::Progress { done, total });
                reported = done;
                last_progress = Instant::now();
            }
            if last_items.elapsed() >= PARTIAL_ITEMS_INTERVAL {
                self.flush(&mut buf);
                if self.dirty {
                    self.emit_items();
                }
                last_items = Instant::now();
            }
        }
        self.flush(&mut buf);
        if done != reported {
            self.emit(LibraryEvent::Progress { done, total });
        }
        None
    }

    fn flush(&mut self, buf: &mut Vec<(FileEntry, Metadata)>) {
        if !self.forgotten.is_empty() {
            buf.retain(|(e, _)| !self.forgotten.contains(&e.path));
        }
        if buf.is_empty() {
            return;
        }
        match self.index.upsert(buf) {
            Ok(stored) => {
                for it in stored {
                    self.items.insert(it.path.clone(), it);
                }
                self.dirty = true;
            }
            Err(e) => self.emit(LibraryEvent::Error(format!("Could not update the library cache: {e:#}"))),
        }
        buf.clear();
    }
}

fn read_one(provider: &dyn MetadataProvider, entry: &FileEntry) -> Metadata {
    match catch_unwind(AssertUnwindSafe(|| provider.read(&entry.path, entry.kind))) {
        Ok(meta) => meta,
        Err(_) => {
            log::warn!("library: metadata provider panicked on {}", entry.path.display());
            Metadata::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MediaKind, NoMetadata};
    use std::fs;
    use std::sync::atomic::AtomicUsize;

    const WAIT: Duration = Duration::from_secs(20);

    struct Harness {
        handle: Option<LibraryHandle>,
        events: Receiver<LibraryEvent>,
    }

    impl Harness {
        fn start(db: &Path, roots: Vec<PathBuf>, provider: Arc<dyn MetadataProvider>) -> Harness {
            Self::start_with(LibraryConfig::new(db.to_path_buf(), roots), provider)
        }

        fn start_with(config: LibraryConfig, provider: Arc<dyn MetadataProvider>) -> Harness {
            let (tx, events) = unbounded();
            let handle = start(config, provider, move |ev| {
                let _ = tx.send(ev);
            });
            Harness { handle: Some(handle), events }
        }

        fn handle(&self) -> &LibraryHandle {
            self.handle.as_ref().unwrap()
        }

        fn next(&self) -> LibraryEvent {
            self.events.recv_timeout(WAIT).expect("timed out waiting for a library event")
        }

        fn expect_items(&self) -> Arc<Vec<MediaItem>> {
            match self.next() {
                LibraryEvent::Items(items) => items,
                other => panic!("expected Items, got {other:?}"),
            }
        }

        /// Collect events up to and including the next ScanFinished.
        fn until_finished(&self) -> Vec<LibraryEvent> {
            let mut out = Vec::new();
            loop {
                let ev = self.next();
                let done = matches!(ev, LibraryEvent::ScanFinished);
                out.push(ev);
                if done {
                    return out;
                }
            }
        }
    }

    fn last_items(events: &[LibraryEvent]) -> Option<Arc<Vec<MediaItem>>> {
        events.iter().rev().find_map(|e| match e {
            LibraryEvent::Items(i) => Some(i.clone()),
            _ => None,
        })
    }

    fn progress(events: &[LibraryEvent]) -> Vec<(usize, usize)> {
        events
            .iter()
            .filter_map(|e| match e {
                LibraryEvent::Progress { done, total } => Some((*done, *total)),
                _ => None,
            })
            .collect()
    }

    fn touch(p: &Path, bytes: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![1u8; bytes]).unwrap();
    }

    fn sorted_paths(items: &[MediaItem]) -> Vec<PathBuf> {
        let mut v: Vec<_> = items.iter().map(|i| i.path.clone()).collect();
        v.sort();
        v
    }

    #[test]
    fn roots_encoding() {
        let roots = vec![PathBuf::from(r"C:\Users\a\Pictures"), PathBuf::from(r"D:\Photos 2024")];
        assert_eq!(decode_roots(&encode_roots(&roots)), roots);
        assert!(decode_roots("").is_empty());
        assert_eq!(decode_roots("\r\nC:\\x\r\n\n"), vec![PathBuf::from(r"C:\x")]);
    }

    #[test]
    fn no_scan_until_asked_when_scan_on_start_is_false() {
        let media = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let root = media.path().to_path_buf();
        touch(&root.join("a.jpg"), 10);

        let config = LibraryConfig {
            db_path: data.path().join("library.db"),
            roots: vec![root],
            scan_on_start: false,
        };
        let h = Harness::start_with(config, Arc::new(NoMetadata));
        assert!(h.expect_items().is_empty());
        // No scan: nothing arrives, but the thread still answers commands.
        assert!(h.events.recv_timeout(Duration::from_millis(500)).is_err());
        h.handle().set_setting("k", "v");
        assert_eq!(h.handle().get_setting("k").as_deref(), Some("v"));
        // The first rescan runs the normal pass.
        h.handle().rescan();
        let events = h.until_finished();
        assert_eq!(last_items(&events).expect("items").len(), 1);
    }

    #[test]
    fn end_to_end() {
        let media = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let db = data.path().join("library.db");
        let root = media.path().to_path_buf();
        touch(&root.join("a.jpg"), 10);
        touch(&root.join("b.mp4"), 20);
        touch(&root.join("sub/c.png"), 30);
        touch(&root.join("readme.txt"), 30);

        let h = Harness::start(&db, vec![root.clone()], Arc::new(NoMetadata));
        // Cached items (empty) first.
        assert!(h.expect_items().is_empty());
        let events = h.until_finished();
        assert_eq!(progress(&events).first(), Some(&(0, 3)));
        assert_eq!(progress(&events).last(), Some(&(3, 3)));
        let items = last_items(&events).expect("updated Items");
        assert_eq!(items.len(), 3);
        assert!(matches!(events[events.len() - 2], LibraryEvent::Items(_)), "{events:?}");
        let ids: HashMap<PathBuf, i64> = items.iter().map(|i| (i.path.clone(), i.id)).collect();
        let b = items.iter().find(|i| i.path.ends_with("b.mp4")).unwrap();
        assert_eq!(b.kind, MediaKind::Video);

        // Settings round trip.
        assert_eq!(h.handle().get_setting("sort"), None);
        h.handle().set_setting("sort", "modified");
        assert_eq!(h.handle().get_setting("sort").as_deref(), Some("modified"));

        // Nothing changed: only ScanFinished.
        h.handle().rescan();
        let events = h.until_finished();
        assert_eq!(events.len(), 1, "{events:?}");

        // Add one, change one: two files to read, ids kept.
        touch(&root.join("sub/d.jpeg"), 5);
        touch(&root.join("a.jpg"), 99);
        h.handle().rescan();
        let events = h.until_finished();
        assert_eq!(progress(&events).first(), Some(&(0, 2)));
        let items = last_items(&events).unwrap();
        assert_eq!(items.len(), 4);
        for it in items.iter() {
            if let Some(id) = ids.get(&it.path) {
                assert_eq!(*id, it.id, "{}", it.path.display());
            }
        }
        assert_eq!(items.iter().find(|i| i.path.ends_with("a.jpg")).unwrap().size, 99);

        // Delete + forget.
        let c = root.join("sub").join("c.png");
        fs::remove_file(&c).unwrap();
        h.handle().forget(c.clone());
        let items = h.expect_items();
        assert_eq!(items.len(), 3);
        assert!(!items.iter().any(|i| i.path == c));

        // A file deleted behind our back disappears on rescan.
        fs::remove_file(root.join("b.mp4")).unwrap();
        h.handle().rescan();
        let items = last_items(&h.until_finished()).unwrap();
        assert_eq!(items.len(), 2);
        let before = sorted_paths(&items);
        drop(h);

        // Second launch: cached items come first and nothing changes.
        let h = Harness::start(&db, vec![root.clone()], Arc::new(NoMetadata));
        let cached = h.expect_items();
        assert_eq!(sorted_paths(&cached), before);
        let events = h.until_finished();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(h.handle().get_setting("sort").as_deref(), Some("modified"));
    }

    #[test]
    fn favorites_survive_a_rescan_and_a_restart() {
        let media = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let db = data.path().join("library.db");
        let root = media.path().join("pics");
        touch(&root.join("a.jpg"), 1);
        touch(&root.join("b.jpg"), 1);

        let h = Harness::start(&db, vec![root.clone()], Arc::new(NoMetadata));
        h.expect_items();
        h.until_finished();
        h.handle().set_favorite(root.join("a.jpg"), true);
        // The file changes on disk and is read again: the flag stays.
        touch(&root.join("a.jpg"), 50);
        h.handle().rescan();
        let items = last_items(&h.until_finished()).unwrap();
        let fav: Vec<(bool, u64)> = items.iter().filter(|i| i.path.ends_with("a.jpg")).map(|i| (i.favorite, i.size)).collect();
        assert_eq!(fav, vec![(true, 50)]);
        assert!(!items.iter().find(|i| i.path.ends_with("b.jpg")).unwrap().favorite);
        drop(h);

        let h = Harness::start(&db, vec![root.clone()], Arc::new(NoMetadata));
        let cached = h.expect_items();
        assert!(cached.iter().find(|i| i.path.ends_with("a.jpg")).unwrap().favorite);
    }

    #[test]
    fn set_roots_persists_and_rescans() {
        let media = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let db = data.path().join("library.db");
        let one = media.path().join("one");
        let two = media.path().join("two");
        touch(&one.join("a.jpg"), 1);
        touch(&two.join("b.jpg"), 1);
        touch(&two.join("c.jpg"), 1);

        let h = Harness::start(&db, vec![one.clone()], Arc::new(NoMetadata));
        h.expect_items();
        assert_eq!(last_items(&h.until_finished()).unwrap().len(), 1);
        h.handle().set_roots(vec![two.clone()]);
        let items = last_items(&h.until_finished()).unwrap();
        assert_eq!(sorted_paths(&items), vec![two.join("b.jpg"), two.join("c.jpg")]);
        assert_eq!(h.handle().get_setting(ROOTS_SETTING), Some(encode_roots(std::slice::from_ref(&two))));
        drop(h);
        assert_eq!(load_saved_roots(&db), Some(vec![two]));
    }

    /// Slow provider that records its use.
    struct Slow {
        delay: Duration,
        calls: AtomicUsize,
    }

    impl MetadataProvider for Slow {
        fn read(&self, _path: &Path, _kind: MediaKind) -> Metadata {
            self.calls.fetch_add(1, Ordering::SeqCst);
            thread::sleep(self.delay);
            Metadata { taken: Some(1_000_000_000), width: Some(10), height: Some(20), duration_ms: None }
        }
    }

    #[test]
    fn metadata_is_stored_and_progress_reported() {
        let media = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        for i in 0..1200 {
            touch(&media.path().join(format!("d{}/{i}.jpg", i % 7)), 1);
        }
        let slow = Arc::new(Slow { delay: Duration::from_micros(300), calls: AtomicUsize::new(0) });
        let h = Harness::start(&data.path().join("l.db"), vec![media.path().to_path_buf()], slow.clone());
        h.expect_items();
        let events = h.until_finished();
        let p = progress(&events);
        assert_eq!(p.first(), Some(&(0, 1200)));
        assert_eq!(p.last(), Some(&(1200, 1200)));
        assert!(p.windows(2).all(|w| w[0].0 <= w[1].0), "{p:?}");
        let items = last_items(&events).unwrap();
        assert_eq!(items.len(), 1200);
        assert!(items.iter().all(|i| i.meta.taken == Some(1_000_000_000) && i.meta.height == Some(20)));
        assert_eq!(slow.calls.load(Ordering::SeqCst), 1200);
        // Unchanged files are not read again.
        h.handle().rescan();
        h.until_finished();
        assert_eq!(slow.calls.load(Ordering::SeqCst), 1200);
    }

    #[test]
    fn set_roots_cancels_running_pass_and_drop_is_quick() {
        let media = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let big = media.path().join("big");
        let small = media.path().join("small");
        for i in 0..400 {
            touch(&big.join(format!("{i}.jpg")), 1);
        }
        touch(&small.join("only.jpg"), 1);
        let slow = Arc::new(Slow { delay: Duration::from_millis(40), calls: AtomicUsize::new(0) });
        let h = Harness::start(&data.path().join("l.db"), vec![big.clone()], slow.clone());
        h.expect_items();
        // Wait until metadata reading has started, then switch roots.
        assert!(matches!(h.next(), LibraryEvent::Progress { done: 0, total: 400 }));
        h.handle().set_roots(vec![small.clone()]);
        let events = h.until_finished();
        assert_eq!(events.iter().filter(|e| matches!(e, LibraryEvent::ScanFinished)).count(), 1);
        let items = last_items(&events).unwrap();
        assert_eq!(sorted_paths(&items), vec![small.join("only.jpg")]);
        assert!(slow.calls.load(Ordering::SeqCst) < 400);

        // Dropping mid-pass returns promptly.
        h.handle().set_roots(vec![big.clone()]);
        assert!(matches!(h.next(), LibraryEvent::Progress { done: 0, .. }));
        let mut h = h;
        let t = Instant::now();
        drop(h.handle.take());
        assert!(t.elapsed() < Duration::from_secs(2), "drop took {:?}", t.elapsed());
    }

    #[test]
    fn rescans_coalesce() {
        let media = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        touch(&media.path().join("a.jpg"), 1);
        let h = Harness::start(&data.path().join("l.db"), vec![media.path().to_path_buf()], Arc::new(NoMetadata));
        h.expect_items();
        h.until_finished();
        for _ in 0..10 {
            h.handle().rescan();
        }
        let mut finished = 0;
        while let Ok(ev) = h.events.recv_timeout(Duration::from_millis(500)) {
            if matches!(ev, LibraryEvent::ScanFinished) {
                finished += 1;
            }
        }
        assert!((1..=2).contains(&finished), "{finished} passes for 10 rescans");
    }

    #[test]
    fn unusable_db_path_falls_back_to_memory() {
        let media = tempfile::tempdir().unwrap();
        touch(&media.path().join("a.jpg"), 1);
        // A folder where the database file should be.
        let data = tempfile::tempdir().unwrap();
        let db = data.path().join("library.db");
        fs::create_dir_all(&db).unwrap();
        let h = Harness::start(&db, vec![media.path().to_path_buf()], Arc::new(NoMetadata));
        assert!(matches!(h.next(), LibraryEvent::Error(_)));
        h.expect_items();
        assert_eq!(last_items(&h.until_finished()).unwrap().len(), 1);
        assert!(db.is_dir(), "never deletes what it cannot open");
    }
}
