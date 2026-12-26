# Instant Gallery

A fast, local, open-source photo and video gallery for Windows.

Open it, and every photo and video on your PC is in one timeline. No account, no cloud, no web view.

**[Get it from the Microsoft Store](https://apps.microsoft.com/detail/9P1SVT1P1V07)**, free, with automatic updates. Or download the portable exe from [Releases](https://github.com/sparsh-kamat/instant-gallery/releases).

Instant Gallery is an independent project. It is not affiliated with or endorsed by Microsoft.

![Instant Gallery gallery, dark theme](docs/screenshots/gallery-dark.png)

## Why

Windows 11 split the Photos app in two. The old app became a bare viewer, and the gallery moved into a web app delivered through OneDrive. Without OneDrive there is no gallery. Instant Gallery is a native, local gallery for photos and videos together, with no account and no sign-in.

| | |
|---|---|
| ![Video player](docs/screenshots/video-player.png) | ![Gallery, light theme](docs/screenshots/gallery-light.png) |

## Features

- **One timeline.** Photos and videos are grouped by month and mixed together. Filter by All, Photos or Videos.
- **Favorites.** Heart any photo or video; the Favorites view collects them in the same timeline.
- **On this day.** Photos from today's date in earlier years, grouped by year, with a banner on the All view that you can hide until tomorrow.
- **Timeline scrubber.** A strip of years down the right edge of the grid: click or drag it to jump to any month, with the month shown as you drag. It appears when the library is taller than a couple of screens.
- **Folder tree.** Scans your Pictures and Videos folders by default; add any other folder. Every subfolder shows up in the sidebar with its own count.
- **Sorting.** Sort by date taken, by date modified, or by file name (A to Z, grouped by the first letter). Adjustable tile size.
- **Two layouts.** Grid crops every photo into a square tile; Mosaic keeps each photo's shape and fills rows edge to edge. Switch in the gallery toolbar or in Settings.
- **Fast thumbnails.** Thumbnails come from the Windows shell thumbnail cache, the same one File Explorer uses. HEIC and RAW work when the matching Windows codecs are installed. iCloud and OneDrive online-only files show a cloud icon and are never downloaded in the background.
- **Viewer.** Photos and videos open in their own window, so closing the viewer never closes the gallery, and the gallery stays usable behind it. Keyboard navigation, zoom up to 800% at full resolution, drag to pan with a zoom navigator in the corner, open file location, delete to the Recycle Bin, and set a photo as the desktop background or the lock screen image.
- **In-app video playback.** Uses Media Foundation with hardware decoding. Seek bar, volume, playback speed, loop, shuffle, zoom and pan, full screen, and controls that hide automatically. Plays what Windows can play — and Settings > Viewer can hand videos to your system's default video player instead.
- **Configurable mouse wheel.** The wheel can either step through items (the default) or zoom the photo in and out — Settings > Viewer > Mouse wheel. Ctrl + wheel does the other action either way.
- **Looks like Windows 11.** Mica backdrop, dark and light themes.
- **Instant start.** A SQLite index means the gallery opens immediately on later launches; a background rescan picks up changes.

- **Open from File Explorer.** Double-click or right-click > Open with a photo or video and it opens straight in the viewer window (the gallery stays hidden), with the arrow keys stepping through the other files in that folder. The back arrow or Esc brings up the gallery on that folder; closing the viewer window quits.

### Open photos from File Explorer

- **Microsoft Store version:** choose Instant Gallery under Windows Settings > Apps > Default apps (the Settings page has a shortcut), or use Open with on any photo or video.
- **Portable exe:** open Instant Gallery > Settings > Default app > Add to Open with. This registers the exe for your user account only (under `HKCU\Software`); Remove from Open with undoes it. Windows does not let an app make itself the default, so then pick it in Settings > Default apps (the button opens that page) or choose "Always" in Open with. If you move the exe, press Add again.

### Keyboard shortcuts

| Where | Key | Action |
|---|---|---|
| Anywhere | Ctrl+1 / 2 / 3 | All, Photos, Videos |
| Anywhere | F5 | Rescan |
| Anywhere | + / - | Larger / smaller tiles |
| Gallery | Arrows, PgUp, PgDn, Home, End | Move selection |
| Gallery | Enter or Space | Open |
| Gallery | H | Add / remove favorite (selected tile) |
| Viewer | Left / Right (also PgUp, PgDn) | Previous / next item |
| Viewer | Home / End | First / last item |
| Viewer | H | Add / remove favorite (the heart button does the same) |
| Viewer | Mouse wheel | Previous / next item, or zoom in / out when set in Settings > Viewer; Ctrl + wheel does the other action, Shift + wheel pans while zoomed |
| Viewer | F5 | Start a slideshow from this item (the Slideshow button in the gallery header starts one from the first item of the view) |
| Viewer | Delete | Move to Recycle Bin |
| Viewer | Esc or Backspace | Leave zoom or full screen first, then close the viewer window (the gallery stays open) |
| Slideshow | Space | Pause / resume |
| Slideshow | Left / Right | Previous / next |
| Slideshow | S | Shuffle on / off |
| Slideshow | M | Mute videos |
| Slideshow | Esc | Exit (back to the viewer, or the gallery if it started there) |
| Video | Space, Enter or K | Play / pause |
| Video | J / L | Back / forward 10 s |
| Video | Shift+Left / Shift+Right | Back / forward 5 s |
| Video | Up / Down | Volume up / down |
| Video | M | Mute |
| Video | Shift+> / Shift+< | Faster / slower playback (0.25x to 2x) |
| Video | R | Repeat on / off |
| Video | S | Shuffle on / off (Next and the end of a video pick a random other video) |
| Video | + / - / 0 | Zoom in / out / back to fit (0 jumps to the start when not zoomed); arrows pan while zoomed |
| Video | F | Full screen (Esc leaves it) |
| Video | 0-9 | Jump to 0%-90% |

## Privacy

Instant Gallery has no account, makes no network requests, and sends no telemetry. The index is stored locally in `%LOCALAPPDATA%\Instant Gallery`. Your files are only read, except when you choose Delete, which sends them to the Recycle Bin. See the full [privacy policy](PRIVACY.md).

## Install

**Recommended: [Microsoft Store](https://apps.microsoft.com/detail/9P1SVT1P1V07).** It installs in one click, updates itself, and Windows shows no security warning.

**Installer:** download `InstantGallery-vX.Y.Z-setup.exe` from the [Releases page](https://github.com/sparsh-kamat/instant-gallery/releases) and run it. It installs for your account only (no admin prompt), adds Instant Gallery to the Start menu and to File Explorer's "Open with" list and Settings > Default apps, and can be removed from Settings > Apps. For a silent install use `/VERYSILENT`.

**Portable:** download `InstantGallery-vX.Y.Z-windows-x64.exe` (or the zip) from the [Releases page](https://github.com/sparsh-kamat/instant-gallery/releases) and run it. Nothing is installed.

Requires Windows 10 or 11, x64.

- HEVC (H.265) video needs Microsoft's HEVC Video Extension from the Microsoft Store. HEIC photos need the HEIF Image Extensions.
- The installer and the portable exe are not code-signed, so SmartScreen may show a warning the first time, until enough people have run a new version. Choose "More info", then "Run anyway". Every release exe is built from this repository by GitHub Actions; see the [code signing policy](CODE_SIGNING_POLICY.md).

### Uninstall

1. If you used Add to Open with, open Settings > Default app and press Remove from Open with.
2. Delete `instant-gallery.exe`.
3. To remove the index and settings too, delete the `%LOCALAPPDATA%\Instant Gallery` folder.

The Microsoft Store version uninstalls like any other app: right-click it in Start and choose Uninstall.

## Build from source

Requirements: stable Rust with the MSVC toolchain, and Visual Studio Build Tools with the "Desktop development with C++" workload.

```
cargo run --release -p instant-gallery
```

Tip: if the build fails with path-too-long errors, enable Windows long paths or move the checkout closer to the drive root, and set `CARGO_TARGET_DIR` to a short path such as `C:\t\ig`.

## Project layout

- `crates/core`: media model, folder scan, SQLite index, timeline layout. No Windows APIs; unit-tested.
- `crates/win`: shell thumbnails, WIC decoding, property metadata, Explorer actions, Media Foundation video player.
- `crates/app`: Slint UI and wiring (`crates/app/ui`).

See [PLAN.md](PLAN.md) for design notes and [CHANGELOG.md](CHANGELOG.md) for release history.

## Roadmap

- Import from phone, camera and SD card
- Slideshow
- Search
- Rotate and share
- Packaging: MSIX, winget, Microsoft Store

## Contributing

Issues and pull requests are welcome. Before opening a PR, run:

```
cargo test --workspace
cargo clippy --workspace --all-targets
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the full guide. To report a security problem, see [SECURITY.md](SECURITY.md).

## Code signing policy

Release builds are not code-signed yet. How they are built, and who will approve signed releases, is described in the [code signing policy](CODE_SIGNING_POLICY.md).

## License

Instant Gallery is released under the [MIT + No Claude License (MITNC-1.0)](LICENSE): the MIT terms for everyone, except that no rights are granted to Anthropic, PBC or its products and AI models (see [the-shop/mitnc](https://github.com/the-shop/mitnc)). Releases up to and including 0.3.1 were published under the MIT License and stay under it.

The UI is built with [Slint](https://slint.dev), used under the Slint Royalty-free License 2.0. That license requires one of two attributions: show the `AboutSlint` widget in an About screen reachable from the application, or show the Slint badge on a public web page (preferably where the binaries are downloaded). Instant Gallery does the first: Settings has an About section containing the `AboutSlint` widget.
