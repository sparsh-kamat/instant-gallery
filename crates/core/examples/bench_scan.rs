//! Rough performance check against a real library. READ-ONLY on the scanned
//! folders: it only lists them. The index lives in a temporary folder.
//!
//! ```text
//! cargo run --release -p gallery-core --example bench_scan -- [FOLDER...]
//! ```
//! Without arguments it scans the current user's Pictures and Videos folders.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gallery_core::index::Index;
use gallery_core::library::{self, LibraryConfig, LibraryEvent};
use gallery_core::scan::scan_roots;
use gallery_core::timeline::{group_by_month, layout_rows};
use gallery_core::{Filter, MediaKind, Metadata, NoMetadata, SortKey};

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

fn main() -> anyhow::Result<()> {
    let mut roots: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if roots.is_empty() {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .expect("no home folder");
        roots = vec![home.join("Pictures"), home.join("Videos")];
    }
    println!("roots: {roots:?}");

    let t = Instant::now();
    let files = scan_roots(&roots);
    let scan1 = t.elapsed();
    let t = Instant::now();
    let files2 = scan_roots(&roots);
    let scan2 = t.elapsed();
    let photos = files.iter().filter(|f| f.kind == MediaKind::Photo).count();
    let bytes: u64 = files.iter().map(|f| f.size).sum();
    println!(
        "scan #1: {} ({} files: {} photos, {} videos, {:.1} GB)",
        ms(scan1),
        files.len(),
        photos,
        files.len() - photos,
        bytes as f64 / 1e9
    );
    println!("scan #2: {} ({} files)", ms(scan2), files2.len());

    let tmp = tempfile::tempdir()?;
    let db = tmp.path().join("library.db");
    let mut index = Index::open(&db)?;
    let entries: Vec<_> = files.iter().cloned().map(|f| (f, Metadata::default())).collect();
    let t = Instant::now();
    for chunk in entries.chunks(500) {
        index.upsert(chunk)?;
    }
    println!("upsert (batches of 500): {}", ms(t.elapsed()));
    let t = Instant::now();
    index.upsert(&entries)?;
    println!("upsert again (1 transaction, all existing): {}", ms(t.elapsed()));
    drop(index);

    let t = Instant::now();
    let index = Index::open(&db)?;
    let open = t.elapsed();
    let t = Instant::now();
    let items = index.load_all()?;
    println!("open index: {}, load_all: {} ({} rows)", ms(open), ms(t.elapsed()), items.len());
    drop(index);

    let t = Instant::now();
    let sections = group_by_month(&items, SortKey::Taken, Filter::All);
    let group = t.elapsed();
    let t = Instant::now();
    let rows = layout_rows(&sections, 6);
    println!(
        "group_by_month: {} ({} months), layout_rows(6): {} ({} rows)",
        ms(group),
        sections.len(),
        ms(t.elapsed()),
        rows.len()
    );
    let t = Instant::now();
    let _ = group_by_month(&items, SortKey::Modified, Filter::Photos);
    println!("group_by_month (modified, photos only): {}", ms(t.elapsed()));

    // Whole library pipeline, NoMetadata: first run (empty cache) and second run.
    for run in ["first run", "second run"] {
        let (tx, rx) = crossbeam_channel::unbounded();
        let t = Instant::now();
        let handle = library::start(
            LibraryConfig { db_path: tmp.path().join("pipeline.db"), roots: roots.clone() },
            Arc::new(NoMetadata),
            move |ev| {
                let _ = tx.send((Instant::now(), ev));
            },
        );
        let mut first_items = None;
        let mut last_count = 0;
        loop {
            let (at, ev) = rx.recv_timeout(Duration::from_secs(120))?;
            match ev {
                LibraryEvent::Items(items) => {
                    first_items.get_or_insert((at - t, items.len()));
                    last_count = items.len();
                }
                LibraryEvent::ScanFinished => {
                    let (fi, fc) = first_items.unwrap_or_default();
                    println!(
                        "library {run}: Items(cached, {fc}) after {}, ScanFinished after {} ({last_count} items)",
                        ms(fi),
                        ms(at - t)
                    );
                    break;
                }
                LibraryEvent::Error(e) => println!("library error: {e}"),
                LibraryEvent::Progress { .. } => {}
            }
        }
        drop(handle);
    }
    Ok(())
}
