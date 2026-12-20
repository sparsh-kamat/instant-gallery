# Instant Gallery (working name): a fast, local, open-source gallery for Windows

## The problem
Windows 11 split Photos in two (late 2026): the old app is now a bare viewer, and the
gallery moved into a OneDrive-delivered web app. People without OneDrive have no gallery.
Pain points (r/Windows11 thread, 104 upvotes / 56 comments in 18 days):
- No gallery without OneDrive; feels like a cloud upsell
- New gallery is a web app and feels slow
- Phone / SD-card import is gone
- Slideshow and the sorting sidebar are gone; can't sort by date modified
- Existing alternatives are photo-only viewers (FastStone, XnView), split photos and videos
  (FlyGallery), or take forever to index (Tonfotos)

## The product, in one line
Open it, and every photo and video on your PC is there in one fast timeline:
no account, no cloud, no web view.

## Principles
1. Native and fast: launch to a full grid in under 1 second on second run; 60 fps scrolling with 50k items.
2. Local first: no account, no network calls, no telemetry by default.
3. Photos and videos together, always.
4. Looks at home on Windows 11 (Fluent style, Mica, dark/light).

## Stack
| Part | Choice | Why |
|---|---|---|
| Language | Rust | Speed, single small exe, no runtime |
| UI | Slint (Fluent style) | Native renderer (no web view), Windows 11 look built in, virtualised lists. Royalty-free license fits an open-source app |
| Thumbnails | Windows Shell thumbnail API (`IShellItemImageFactory`) via `windows` crate | Same cache as File Explorer: instant for photos, videos, HEIC, RAW (whatever codecs Windows has) |
| Metadata | Windows Property System (date taken, duration, dimensions) | Same coverage as Explorer, no extra codecs |
| Scan | `jwalk` (parallel walk) | Tens of thousands of files in about a second |
| Cache | SQLite (`rusqlite`, bundled) | Second launch reads the index instead of re-scanning |
| Video playback | In-app via Media Foundation (hardware decoding) | Plays whatever Windows can decode |
| Phone import | Windows Portable Devices API (M3) | Same API the old Photos import used |
| License | MITNC-1.0 (MIT + No Claude) | MIT terms for everyone except Anthropic (MIT up to 0.3.1) |

## Layout (Cargo workspace)
```
crates/
  core/   types, folder scan, SQLite index, date grouping   (no Windows APIs, unit-testable)
  win/    shell thumbnails, property metadata, open / reveal in Explorer
  app/    Slint UI: timeline grid, viewer, sidebar, wiring
```

## Milestones
**M1: MVP gallery** (done)
- Scan Pictures + Videos (+ user-added folders), mixed photos and videos
- Timeline grid grouped by month, virtualised, thumbnails load in as you scroll
- Video tiles show a play badge and duration
- Full-window viewer: arrow keys, zoom to fit, Esc back; videos open in the system player
- Open file location, delete to Recycle Bin
- SQLite cache so the second launch is instant; background rescan picks up changes
- Sort by date taken or date modified (asked for in the thread)

**M2: feels complete**
- [x] In-app video playback (Media Foundation), done
- Folder sidebar, filters (photos / videos / all), slideshow
- Rotate, copy, share; set as default app for images and videos
- File watching for live updates

**M3: the killer feature**
- Import from phone / SD card / camera, with duplicate detection
- Search by date, folder, file name

**Ship**
- Portable exe + MSIX, winget, Microsoft Store; GitHub releases
- Marketing later (r/Windows11, r/pcmasterrace, Store listing)

## Build process
1. Scaffold workspace and shared types (`core::MediaItem`, thumbnail request/response API).
2. In parallel (subagents): `core` indexer + cache, `win` thumbnails + metadata, `app` UI on mock data.
3. Integrate, run against a large real-world library, profile.
4. Polish: Mica, animations, empty states, keyboard shortcuts.
