# Reel

A fast, local, open-source photo and video gallery for Windows.

Open it, and every photo and video on your PC is there in one timeline.
No account, no cloud, no web view.

## Why
Windows 11 turned the Photos app into a bare viewer and moved the gallery into a
OneDrive-delivered web app. Reel brings back the gallery: native, instant, and yours.

## Features (M1)
- Photos and videos together, grouped by month
- Thumbnails from the same cache File Explorer uses, so they appear instantly
- Sort by date taken or date modified
- Full-window viewer with keyboard navigation
- In-app video playback (Media Foundation, hardware decoding): seek bar, volume,
  loop, full screen, auto-hiding controls; plays whatever Windows can (H.264, HEVC, MKV...)
- Opens in under a second after the first run (SQLite index)

## Build
Requires Rust (MSVC toolchain) and Visual Studio Build Tools with the C++ workload.

```
cargo run --release
```

## Layout
- `crates/core`: media model, folder scan, SQLite index, timeline layout (portable)
- `crates/win`: Windows shell thumbnails, WIC decoding, metadata, Explorer actions
- `crates/app`: Slint UI

## License
MIT. The UI uses [Slint](https://slint.dev) under its royalty-free license.
